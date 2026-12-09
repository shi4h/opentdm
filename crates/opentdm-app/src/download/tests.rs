use super::*;
use crate::{
    files::{CreateWork, DirectoryIdentity, ObjectIdentity, TargetDirectory, WorkFile, WorkRecord},
    metadata::{
        self, InvalidateRange, MetadataStore, RangeRecord, RunPlan, Submission, SyncedCheckpoint,
    },
};
use opentdm_engine::{
    http::{limit::RequestLimiter, ByteRange, CancellationToken, HttpEngine, Source},
    writer::{
        BufferBudget, IoFailure, RangeProgress, ResetRange, WriteRequest, WriteTarget, Writer,
        WriterPlan,
    },
};
use std::{
    fs,
    io::BufRead,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Semaphore,
    task::{JoinHandle, JoinSet},
};

struct Server {
    url: String,
    requests: Arc<AtomicUsize>,
    worker: JoinHandle<()>,
}
#[derive(Clone)]
struct Fixture {
    data: Arc<Vec<u8>>,
    versioned: bool,
    fail_full: bool,
    gate: Option<Arc<Semaphore>>,
    requests: Arc<AtomicUsize>,
    full_count: Arc<AtomicUsize>,
}
impl Drop for Server {
    /// 测试监听器拥有全部连接，结束时只回收本测试创建的资源。
    fn drop(&mut self) {
        self.worker.abort();
    }
}

/// 本地真实 HTTP 服务支持稳定范围、无版本断流和受控阻塞，不访问公网下载。
async fn server(
    data: Vec<u8>,
    versioned: bool,
    fail_full: bool,
    gate: Option<Arc<Semaphore>>,
) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/payload", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let fixture = Fixture {
        data: Arc::new(data),
        versioned,
        fail_full,
        gate,
        requests: requests.clone(),
        full_count: Arc::new(AtomicUsize::new(0)),
    };
    let worker = tokio::spawn(async move {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                accepted=listener.accept()=>{
                    let(socket,_)=accepted.unwrap();
                    clients.spawn(serve_connection(socket,fixture.clone()));
                }
                _=clients.join_next(),if !clients.is_empty()=>{}
            }
        }
    });
    Server {
        url,
        requests,
        worker,
    }
}

/// 单连接负责有界请求读取，范围构造和故障正文分开处理，让生产路径验证更容易核对。
async fn serve_connection(mut socket: tokio::net::TcpStream, fixture: Fixture) {
    let mut request = Vec::new();
    let mut part = [0; 1024];
    while !request.ends_with(b"\r\n\r\n") {
        let size = socket.read(&mut part).await.unwrap();
        if size == 0 {
            return;
        }
        request.extend_from_slice(&part[..size]);
        assert!(request.len() < 16384);
    }
    // 测试宿主只接受 GET，不能因使用低层套接字遗漏产品的方法限制。
    fixture.requests.fetch_add(1, Ordering::SeqCst);
    let text = String::from_utf8(request).unwrap();
    assert!(text.starts_with("GET "));
    let range = text.lines().find_map(|line| {
        line.to_ascii_lowercase()
            .strip_prefix("range: bytes=")
            .map(str::to_owned)
    });
    let (start, end, status) = if let Some(range) = range {
        let (start, end) = range.trim().split_once('-').unwrap();
        (
            start.parse::<usize>().unwrap(),
            end.parse::<usize>().unwrap() + 1,
            206,
        )
    } else {
        (0, fixture.data.len(), 200)
    };
    let mut head = format!(
        "HTTP/1.1 {status} OK\r\nConnection: close\r\nContent-Length: {}\r\n",
        end - start
    );
    // 受控来源保留正确声明长度，断流只改变实际发送量，确保客户端真实识别短响应。
    if status == 206 {
        head += &format!(
            "Content-Range: bytes {}-{}/{}\r\n",
            start,
            end - 1,
            fixture.data.len()
        );
    }
    if fixture.versioned {
        head += "ETag: \"source-v1\"\r\n";
    }
    head += "\r\n";
    if socket.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let attempt = if status == 200 {
        fixture.full_count.fetch_add(1, Ordering::SeqCst)
    } else {
        0
    };
    let replacement = vec![b'Z'; end - start];
    let body = if fixture.fail_full && status == 200 && attempt > 0 {
        replacement.as_slice()
    } else {
        &fixture.data[start..end]
    };
    // 无版本首次完整响应刻意截断，后续响应更换内容，以验证持久失效先于覆盖。
    if fixture.fail_full && status == 200 && attempt == 0 {
        let _ = socket.write_all(&body[..body.len() / 2]).await;
        return;
    }
    if let Some(gate) = fixture.gate.filter(|_| end - start != 1) {
        let prefix = body.len().min(128);
        if socket.write_all(&body[..prefix]).await.is_err() {
            return;
        }
        let _permit = gate.acquire().await.unwrap();
        let _ = socket.write_all(&body[prefix..]).await;
    } else {
        let _ = socket.write_all(body).await;
    }
}

/// 使用独立 data-v2 和下载目录登记固定布局，既有 V1 数据与真实凭据不参与测试。
async fn registered(
    root: &Path,
    source: [u8; 32],
    size: u64,
    ranges: Vec<ByteRange>,
) -> (MetadataStore, WorkFile) {
    let store = MetadataStore::open(root.join("data-v2")).unwrap();
    let directory = root.join("downloads");
    fs::create_dir_all(&directory).unwrap();
    let target = TargetDirectory::open(&directory).unwrap();
    let mut work = target
        .create_work(CreateWork {
            task_id: "task".into(),
            generation: 1,
            final_name: "result.bin".into(),
            expected_size: size,
        })
        .unwrap();
    work.prepare_length().unwrap();
    let client = store.client();
    client
        .accept(Submission {
            key: "submission".into(),
            fingerprint: [1; 32],
            task_id: "task".into(),
            source_identity: source,
            source_locator: "https://example.invalid/test".into(),
            target_path: "test-only".into(),
            connections: 8,
        })
        .unwrap()
        .resolve()
        .await
        .unwrap();
    client
        .begin_run(RunPlan {
            task_id: "task".into(),
            expected_generation: 0,
            total_bytes: size as i64,
            work_identity: work.identity_key(),
            ranges: ranges
                .into_iter()
                .map(|range| RangeRecord {
                    start: range.start as i64,
                    end: range.end as i64,
                    saved: 0,
                })
                .collect(),
        })
        .unwrap()
        .resolve()
        .await
        .unwrap();
    (store, work)
}

/// 用生产 HTTP 源信息建立已准备运行，测试仅跳过还未实现的新增表单和任务调度。
async fn attach(
    work: WorkFile,
    store: &MetadataStore,
    source: Source,
    http: HttpEngine,
    budget: BufferBudget,
) -> PreparedDownload {
    PreparedDownload::attach(
        work,
        PreparedRequest {
            task_id: "task".into(),
            plan: std::sync::Arc::new(http.plan(source, 8).unwrap()),
            metadata: store.client(),
            budget,
        },
    )
    .await
    .unwrap()
}

/// 真实 HTTP 多区间接收、NTFS 写入、文件同步和 SQLite 提交形成闭环，重开只读取耐久记录。
#[tokio::test]
async fn real_http_file_sqlite_pipeline_and_reopen() {
    let data: Vec<u8> = (0..262144).map(|n| (n % 251) as u8).collect();
    let server = server(data.clone(), true, false, None).await;
    let http = HttpEngine::new(RequestLimiter::default()).unwrap();
    let token = CancellationToken::new();
    let source = http.probe(&server.url, &token).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        source.identity_digest(),
        source.size(),
        source.ranges(),
    )
    .await;
    let record = work.record().clone();
    let budget = BufferBudget::new(4, 16384).unwrap();
    let mut run = attach(work, &store, source, http, budget.clone()).await;
    let report = run.run(&token).await;
    assert!(report.transfer.is_ok(), "{:?}", report.transfer);
    assert_eq!(report.saved.unwrap().saved_bytes, data.len() as u64);
    let mut work = run.finish_io().await.unwrap();
    let mut actual = vec![0; data.len()];
    assert_eq!(work.read_at(0, &mut actual).unwrap(), data.len());
    assert_eq!(actual, data);
    drop(work);
    drop(run);
    store.close().unwrap();
    let reopened = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let plan = reopened
        .client()
        .read_writer_plan("task".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(
        plan.ranges.iter().map(|r| r.written).sum::<u64>(),
        data.len() as u64
    );
    assert!(TargetDirectory::open(&temp.path().join("downloads"))
        .unwrap()
        .reopen_work(record)
        .is_ok());
    assert_eq!(budget.snapshot().in_use_bytes, 0);
    assert!(budget.snapshot().peak_in_use_bytes <= 65536);
    assert!(server.requests.load(Ordering::SeqCst) > 1);
}

/// 区间数少于连接数时，空闲 worker 拆分最大的剩余区间；拆分先于带新布局的检查点入库，内容逐字节一致。
#[tokio::test]
async fn idle_workers_split_ranges_and_commit_layout() {
    let data: Vec<u8> = (0..8 * 1024 * 1024).map(|n| (n % 251) as u8).collect();
    let server = server(data.clone(), true, false, None).await;
    let http = HttpEngine::new(RequestLimiter::default()).unwrap();
    let token = CancellationToken::new();
    let source = http.probe(&server.url, &token).await.unwrap();
    let half = data.len() as u64 / 2;
    let layout = vec![
        ByteRange {
            start: 0,
            end: half,
        },
        ByteRange {
            start: half,
            end: data.len() as u64,
        },
    ];
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        source.identity_digest(),
        source.size(),
        layout.clone(),
    )
    .await;
    let budget = BufferBudget::new(8, 65536).unwrap();
    let plan = http.plan_with_layout(source, 8, layout).unwrap();
    let mut run = PreparedDownload::attach(
        work,
        PreparedRequest {
            task_id: "task".into(),
            plan: std::sync::Arc::new(plan),
            metadata: store.client(),
            budget,
        },
    )
    .await
    .unwrap();
    let report = run.run(&token).await;
    assert!(report.transfer.is_ok(), "{:?}", report.transfer);
    assert_eq!(report.saved.unwrap().saved_bytes, data.len() as u64);
    let mut work = run.finish_io().await.unwrap();
    let mut actual = vec![0; data.len()];
    assert_eq!(work.read_at(0, &mut actual).unwrap(), data.len());
    assert!(actual == data);
    drop(work);
    drop(run);
    store.close().unwrap();
    let reopened = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let plan = reopened
        .client()
        .read_writer_plan("task".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert!(plan.ranges.len() > 2 && plan.ranges.len() <= 32);
    assert_eq!(
        plan.ranges.iter().map(|r| r.written).sum::<u64>(),
        data.len() as u64
    );
    assert!(plan
        .ranges
        .iter()
        .all(|r| r.written == r.range.end - r.range.start));
    let mut bounds: Vec<_> = plan
        .ranges
        .iter()
        .map(|r| (r.range.start, r.range.end))
        .collect();
    bounds.sort();
    assert_eq!(bounds[0].0, 0);
    assert_eq!(bounds.last().unwrap().1, data.len() as u64);
    assert!(bounds.windows(2).all(|pair| pair[0].1 == pair[1].0));
}

/// 吞吐基准入口，由 scripts/bench/run.sh 调用：真实 HTTP、写入协调者、同步与 SQLite 检查点全链路，
/// 对 OPENTDM_BENCH_URL 下载并按 scripts/bench/server.py 的确定内容抽样核对，打印耗时与 MB/s。
#[tokio::test]
#[ignore = "由吞吐基准脚本调用"]
async fn benchmark_throughput() {
    let url = std::env::var("OPENTDM_BENCH_URL").expect("OPENTDM_BENCH_URL");
    let connections: u8 =
        std::env::var("OPENTDM_BENCH_CONNECTIONS").map_or(16, |value| value.parse().unwrap());
    let http = HttpEngine::new(RequestLimiter::default()).unwrap();
    let token = CancellationToken::new();
    let source = http.probe(&url, &token).await.unwrap();
    let size = source.size();
    let temp = tempfile::tempdir().unwrap();
    let (store, work) =
        registered(temp.path(), source.identity_digest(), size, source.ranges()).await;
    let budget = BufferBudget::new(64, 65536).unwrap();
    let plan = http.plan(source, connections).unwrap();
    let mut run = PreparedDownload::attach(
        work,
        PreparedRequest {
            task_id: "task".into(),
            plan: std::sync::Arc::new(plan),
            metadata: store.client(),
            budget,
        },
    )
    .await
    .unwrap();
    let started = std::time::Instant::now();
    let report = run.run(&token).await;
    let elapsed = started.elapsed().as_secs_f64();
    assert!(report.transfer.is_ok(), "{:?}", report.transfer);
    assert_eq!(report.saved.unwrap().saved_bytes, size);
    let mut work = run.finish_io().await.unwrap();
    let pattern: Vec<u8> = (0..65536usize).map(|n| ((n * 7) % 251) as u8).collect();
    for offset in [0, size / 3, size / 2 + 12345, size - 4096] {
        let mut actual = vec![0; 4096];
        assert_eq!(work.read_at(offset, &mut actual).unwrap(), 4096);
        let expected: Vec<u8> = (0..4096)
            .map(|n| pattern[(offset as usize + n) % 65536])
            .collect();
        assert!(actual == expected, "偏移 {offset} 内容不符");
    }
    println!(
        "BENCH opentdm connections={connections} size={size} seconds={elapsed:.2} MBps={:.2}",
        size as f64 / 1048576.0 / elapsed
    );
}

/// 一个区间连续失败耗尽重试预算、而另一区间仍在传输时，重新领取一次新预算后任务继续完成；
/// 再次耗尽仍使任务失败，只给一次。
#[tokio::test]
async fn exhausted_range_gets_one_new_budget_while_peers_transfer() {
    for (fail_count, expect_ok) in [(3, true), (1000, false)] {
        let data: Vec<u8> = (0..2 * 1024 * 1024).map(|n| (n % 251) as u8).collect();
        let half = data.len() / 2;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/payload", listener.local_addr().unwrap());
        let failures = Arc::new(AtomicUsize::new(0));
        let served = Arc::new(data.clone());
        let worker = {
            let failures = failures.clone();
            tokio::spawn(async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let failures = failures.clone();
                    let data = served.clone();
                    tokio::spawn(async move {
                        let mut request = Vec::new();
                        let mut part = [0; 1024];
                        while !request.ends_with(b"\r\n\r\n") {
                            let size = socket.read(&mut part).await.unwrap();
                            if size == 0 {
                                return;
                            }
                            request.extend_from_slice(&part[..size]);
                        }
                        let text = String::from_utf8(request).unwrap();
                        let range = text
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("range: bytes=")
                                    .map(str::to_owned)
                            })
                            .unwrap();
                        let (start, end) = range.trim().split_once('-').unwrap();
                        let (start, end) = (
                            start.parse::<usize>().unwrap(),
                            end.parse::<usize>().unwrap() + 1,
                        );
                        if start >= half
                            && end - start > 1
                            && failures.fetch_add(1, Ordering::SeqCst) < fail_count
                        {
                            let _ = socket
                                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                                .await;
                            return;
                        }
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nETag: \"v\"\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\n\r\n",
                            end - start,
                            start,
                            end - 1,
                            data.len()
                        );
                        if socket.write_all(head.as_bytes()).await.is_err() {
                            return;
                        }
                        let slow = start < half && end - start > 1;
                        for chunk in data[start..end].chunks(16384) {
                            if socket.write_all(chunk).await.is_err() {
                                return;
                            }
                            if slow {
                                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                            }
                        }
                    });
                }
            })
        };
        let http = HttpEngine::new(RequestLimiter::default())
            .unwrap()
            .with_retry_base(std::time::Duration::from_millis(1));
        let token = CancellationToken::new();
        let source = http.probe(&url, &token).await.unwrap();
        let layout = vec![
            ByteRange {
                start: 0,
                end: half as u64,
            },
            ByteRange {
                start: half as u64,
                end: data.len() as u64,
            },
        ];
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = registered(
            temp.path(),
            source.identity_digest(),
            source.size(),
            layout.clone(),
        )
        .await;
        let plan = http.plan_with_layout(source, 2, layout).unwrap();
        let mut run = PreparedDownload::attach(
            work,
            PreparedRequest {
                task_id: "task".into(),
                plan: std::sync::Arc::new(plan),
                metadata: store.client(),
                budget: BufferBudget::new(4, 65536).unwrap(),
            },
        )
        .await
        .unwrap();
        let report = run.run(&token).await;
        assert_eq!(report.transfer.is_ok(), expect_ok, "{:?}", report.transfer);
        if expect_ok {
            let mut work = run.finish_io().await.unwrap();
            let mut actual = vec![0; data.len()];
            assert_eq!(work.read_at(0, &mut actual).unwrap(), data.len());
            assert!(actual == data);
        }
        worker.abort();
    }
}

/// 无版本来源断流后先作持久失效再覆盖，最终工作文件只能包含第二完整响应的新内容。
#[tokio::test]
async fn unversioned_restart_invalidates_before_overwrite() {
    let server = server(vec![b'A'; 32768], false, true, None).await;
    let http = HttpEngine::new(RequestLimiter::default()).unwrap();
    let token = CancellationToken::new();
    let source = http.probe(&server.url, &token).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        source.identity_digest(),
        source.size(),
        source.ranges(),
    )
    .await;
    let mut run = attach(
        work,
        &store,
        source,
        http,
        BufferBudget::new(2, 8192).unwrap(),
    )
    .await;
    let report = tokio::time::timeout(Duration::from_secs(5), run.run(&token))
        .await
        .unwrap();
    assert!(report.transfer.is_ok(), "{:?}", report.transfer);
    let saved = report.saved.unwrap();
    assert_eq!(saved.generation, 3);
    assert_eq!(saved.saved_bytes, 32768);
    let mut work = run.finish_io().await.unwrap();
    let mut bytes = vec![0; 32768];
    work.read_at(0, &mut bytes).unwrap();
    assert!(bytes.iter().all(|byte| *byte == b'Z'));
}

/// 取消先结束网络生产，再等待写入屏障和保存；返回以后实际写入量不再变化。
#[tokio::test]
async fn cancellation_waits_for_real_write_and_final_save() {
    let gate = Arc::new(Semaphore::new(0));
    let server = server(vec![b'A'; 65536], true, false, Some(gate)).await;
    let http = HttpEngine::new(RequestLimiter::default()).unwrap();
    let token = CancellationToken::new();
    let source = http.probe(&server.url, &token).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        source.identity_digest(),
        source.size(),
        source.ranges(),
    )
    .await;
    let budget = BufferBudget::new(4, 8192).unwrap();
    let mut run = attach(work, &store, source, http, budget.clone()).await;
    let mut observed = run.watch_written();
    let cancel = token.clone();
    let observer = tokio::spawn(async move {
        loop {
            if observed.borrow().written > 0 {
                cancel.cancel();
                break;
            }
            observed.changed().await.unwrap();
        }
    });
    let report = tokio::time::timeout(Duration::from_secs(5), run.run(&token))
        .await
        .unwrap();
    observer.await.unwrap();
    assert!(report.transfer.is_err());
    let saved = report.saved.unwrap();
    assert!(saved.saved_bytes > 0 && saved.saved_bytes < 65536);
    let stable = run.watch_written().borrow().written;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(run.watch_written().borrow().written, stable);
    assert_eq!(saved.saved_bytes, stable);
    assert_eq!(budget.snapshot().in_use_bytes, 0);
    run.finish_io().await.unwrap();
}

/// 生成真实写入消息，预算从消费端读取前就持有，到写入 ACK 才归还。
async fn write(
    client: &opentdm_engine::writer::WriterClient,
    generation: u64,
    range: usize,
    offset: u64,
    bytes: &[u8],
) {
    let mut buffer = client
        .budget()
        .acquire(&CancellationToken::new())
        .await
        .unwrap();
    buffer.bytes_mut()[..bytes.len()].copy_from_slice(bytes);
    buffer.set_length(bytes.len()).unwrap();
    client
        .write(
            WriteRequest {
                generation,
                range,
                offset,
                buffer,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
}

/// 事务提交失败保留旧保存量；先失效再回退一个区间，其他区间不被物理截断，旧证明被拒绝。
#[tokio::test]
async fn commit_failure_and_range_invalidation_preserve_other_ranges() {
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        [7; 32],
        8,
        vec![
            ByteRange { start: 0, end: 4 },
            ByteRange { start: 4, end: 8 },
        ],
    )
    .await;
    let meta = store.client();
    let plan = meta
        .read_writer_plan("task".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let key = plan.file_identity.clone();
    let mut writer = Writer::start(
        FileTarget::new(work),
        plan,
        BufferBudget::new(2, 4).unwrap(),
    )
    .unwrap();
    let client = writer.client();
    write(&client, 1, 1, 4, b"WXYZ").await;
    write(&client, 1, 0, 0, b"abcd").await;
    let old = client.checkpoint().await.unwrap();
    meta.reject_test_writes(true)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert!(meta
        .commit_checkpoint(SyncedCheckpoint::from_writer(old.clone()))
        .unwrap()
        .resolve()
        .await
        .is_err());
    assert_eq!(
        meta.read_writer_plan("task".into())
            .unwrap()
            .resolve()
            .await
            .unwrap()
            .ranges[0]
            .written,
        0
    );
    meta.reject_test_writes(false)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    meta.commit_checkpoint(SyncedCheckpoint::from_writer(old.clone()))
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let next = meta
        .invalidate_range(InvalidateRange {
            task_id: "task".into(),
            generation: 1,
            work_identity: key,
            range: 0,
        })
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(next, 2);
    assert_eq!(
        meta.commit_checkpoint(SyncedCheckpoint::from_writer(old))
            .unwrap()
            .resolve()
            .await
            .unwrap_err(),
        metadata::Error::StaleGeneration
    );
    let plan = meta
        .read_writer_plan("task".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(
        plan.ranges.iter().map(|r| r.written).collect::<Vec<_>>(),
        vec![0, 4]
    );
    client
        .reset_after_invalidation(ResetRange {
            expected_generation: 1,
            new_generation: 2,
            range: 0,
        })
        .await
        .unwrap();
    write(&client, 2, 0, 0, b"new!").await;
    let proof = client.checkpoint().await.unwrap();
    meta.commit_checkpoint(SyncedCheckpoint::from_writer(proof))
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let mut work = writer.finish_io().await.unwrap().into_work();
    let mut actual = [0; 8];
    work.read_at(0, &mut actual).unwrap();
    assert_eq!(&actual, b"new!WXYZ");
    assert_eq!(work.actual_length().unwrap(), 8);
}

/// 测试适配器在真实文件同步之前注入失败，用于证明没有 Flush 成功就不能提交新检查点。
struct SyncFault {
    target: FileTarget,
    fail: Arc<AtomicBool>,
}
impl WriteTarget for SyncFault {
    /// 真实身份不因故障注入而改变。
    fn identity(&self) -> &str {
        self.target.identity()
    }
    /// 实际长度仍由真实 NTFS 句柄查询。
    fn actual_length(&mut self) -> Result<u64, IoFailure> {
        self.target.actual_length()
    }
    /// 字节仍写入真实文件，故障只发生在下一步同步边界。
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), IoFailure> {
        self.target.write_at(offset, bytes)
    }
    /// 无法同步时明确失败，解除故障后才真正调用文件同步。
    fn sync_all(&mut self) -> Result<(), IoFailure> {
        if self.fail.load(Ordering::SeqCst) {
            Err(IoFailure {
                kind: std::io::ErrorKind::PermissionDenied,
                code: None,
            })
        } else {
            self.target.sync_all()
        }
    }
}

/// 同步失败与数据库失败分开，无法生成证明时数据库仍只保留前态；允许保留锁后重试。
#[tokio::test]
async fn sync_failure_keeps_previous_durable_progress() {
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        [7; 32],
        4,
        vec![ByteRange { start: 0, end: 4 }],
    )
    .await;
    let meta = store.client();
    let plan = meta
        .read_writer_plan("task".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let fail = Arc::new(AtomicBool::new(true));
    let mut writer = Writer::start(
        SyncFault {
            target: FileTarget::new(work),
            fail: fail.clone(),
        },
        plan,
        BufferBudget::new(1, 4).unwrap(),
    )
    .unwrap();
    write(&writer.client(), 1, 0, 0, b"data").await;
    assert!(matches!(
        writer.seal_and_sync().await,
        Err(opentdm_engine::writer::Error::Sync(_))
    ));
    assert_eq!(
        meta.read_writer_plan("task".into())
            .unwrap()
            .resolve()
            .await
            .unwrap()
            .ranges[0]
            .written,
        0
    );
    fail.store(false, Ordering::SeqCst);
    let proof = writer.seal_and_sync().await.unwrap();
    meta.commit_checkpoint(SyncedCheckpoint::from_writer(proof))
        .unwrap()
        .resolve()
        .await
        .unwrap();
    writer.finish_io().await.unwrap();
    assert_eq!(
        meta.read_writer_plan("task".into())
            .unwrap()
            .resolve()
            .await
            .unwrap()
            .ranges[0]
            .written,
        4
    );
}

/// 应用最终提交失败时不反馈已保存，文件仍由运行器持有；解除故障后不重新联网也可重试保存。
#[tokio::test]
async fn application_save_failure_is_visible_and_retryable() {
    let server = server(vec![b'A'; 8192], true, false, None).await;
    let http = HttpEngine::new(RequestLimiter::default()).unwrap();
    let token = CancellationToken::new();
    let source = http.probe(&server.url, &token).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        source.identity_digest(),
        source.size(),
        source.ranges(),
    )
    .await;
    let mut run = attach(
        work,
        &store,
        source,
        http,
        BufferBudget::new(2, 4096).unwrap(),
    )
    .await;
    store
        .client()
        .reject_test_writes(true)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let report = run.run(&token).await;
    assert!(report.transfer.is_ok());
    assert!(matches!(report.saved, Err(RunError::Metadata(_))));
    assert_eq!(
        store
            .client()
            .read_writer_plan("task".into())
            .unwrap()
            .resolve()
            .await
            .unwrap()
            .ranges
            .iter()
            .map(|r| r.written)
            .sum::<u64>(),
        0
    );
    let requests = server.requests.load(Ordering::SeqCst);
    store
        .client()
        .reject_test_writes(false)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(run.retry_save().await.unwrap().saved_bytes, 8192);
    assert_eq!(server.requests.load(Ordering::SeqCst), requests);
    run.finish_io().await.unwrap();
}

/// 暂停时钟推动两秒周期检查点，网络正文仍被门闩阻塞时也能同步并提交实际已写前缀。
#[tokio::test]
async fn periodic_checkpoint_runs_while_network_is_waiting() {
    let gate = Arc::new(Semaphore::new(0));
    let server = server(vec![b'A'; 65536], true, false, Some(gate)).await;
    let http = HttpEngine::new(RequestLimiter::default()).unwrap();
    let token = CancellationToken::new();
    let source = http.probe(&server.url, &token).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        source.identity_digest(),
        source.size(),
        source.ranges(),
    )
    .await;
    let mut run = attach(
        work,
        &store,
        source,
        http,
        BufferBudget::new(4, 8192).unwrap(),
    )
    .await;
    let mut progress = run.watch_written();
    let cancel = token.clone();
    let worker = tokio::spawn(async move {
        let report = run.run(&cancel).await;
        (run, report)
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while progress.borrow().written == 0 {
            progress.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let saved = store
                .client()
                .read_writer_plan("task".into())
                .unwrap()
                .resolve()
                .await
                .unwrap()
                .ranges
                .iter()
                .map(|r| r.written)
                .sum::<u64>();
            if saved > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!worker.is_finished());
    token.cancel();
    let (mut run, report) = worker.await.unwrap();
    assert!(report.saved.is_ok());
    run.finish_io().await.unwrap();
}

/// 同步证明里的来源与区间布局均须和数据库匹配，不能因前缀数目相同就接受另一计划。
#[tokio::test]
async fn source_and_layout_mismatch_proofs_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let (store, work) = registered(
        temp.path(),
        [7; 32],
        8,
        vec![
            ByteRange { start: 0, end: 4 },
            ByteRange { start: 4, end: 8 },
        ],
    )
    .await;
    let meta = store.client();
    let original = meta
        .read_writer_plan("task".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let mut wrong = original.clone();
    wrong.source_identity = [8; 32];
    let mut writer = Writer::start(
        FileTarget::new(work),
        wrong,
        BufferBudget::new(1, 4).unwrap(),
    )
    .unwrap();
    let proof = writer.seal_and_sync().await.unwrap();
    assert_eq!(
        meta.commit_checkpoint(SyncedCheckpoint::from_writer(proof))
            .unwrap()
            .resolve()
            .await
            .unwrap_err(),
        metadata::Error::IdentityConflict
    );
    let target = writer.finish_io().await.unwrap();
    let mut wrong = original;
    wrong.ranges = vec![
        RangeProgress {
            range: ByteRange { start: 0, end: 2 },
            written: 0,
        },
        RangeProgress {
            range: ByteRange { start: 2, end: 8 },
            written: 0,
        },
    ];
    let mut writer = Writer::start(target, wrong, BufferBudget::new(1, 4).unwrap()).unwrap();
    assert_eq!(
        meta.commit_checkpoint(SyncedCheckpoint::from_writer(
            writer.seal_and_sync().await.unwrap()
        ))
        .unwrap()
        .resolve()
        .await
        .unwrap_err(),
        metadata::Error::IdentityConflict
    );
    writer.finish_io().await.unwrap();
}

/// 临时 JSON 只用于父子测试传递已创建文件身份，产品持久化格式不在此新增或迁移。
fn save_record(path: &Path, record: &WorkRecord) {
    let object = |id: &ObjectIdentity| serde_json::json!({"volume":id.volume_serial,"file":id.file_id,"created":id.created_at});
    let value = serde_json::json!({"task":record.task_id,"generation":record.generation,"directory_guid":record.directory.volume_guid,"directory":object(&record.directory.object),"file":object(&record.file),"work":record.work_name,"final":record.final_name,"size":record.expected_size});
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}
/// 重建的仍是原登记记录；随后必须通过生产 TargetDirectory::reopen_work 的真实身份核验。
fn load_record(path: &Path) -> WorkRecord {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let object = |value: &serde_json::Value| ObjectIdentity {
        volume_serial: value["volume"].as_u64().unwrap(),
        file_id: value["file"]
            .as_array()
            .unwrap()
            .iter()
            .map(|byte| byte.as_u64().unwrap() as u8)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap(),
        created_at: value["created"].as_i64().unwrap(),
    };
    WorkRecord {
        task_id: value["task"].as_str().unwrap().into(),
        generation: value["generation"].as_u64().unwrap(),
        directory: DirectoryIdentity {
            volume_guid: value["directory_guid"].as_str().unwrap().into(),
            object: object(&value["directory"]),
        },
        file: object(&value["file"]),
        work_name: value["work"].as_str().unwrap().into(),
        final_name: value["final"].as_str().unwrap().into(),
        expected_size: value["size"].as_u64().unwrap(),
    }
}
struct TestChild(Child);
impl Drop for TestChild {
    /// 只回收本测试启动的子进程，断言失败也不遗留后台写入者。
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 进程中断入口由父测试指定写入／同步／提交边界，普通测试不会独立挂起。
#[test]
#[ignore = "由真实中断恢复父测试调用"]
fn crash_child() {
    let root = PathBuf::from(std::env::var_os("OPENTDM_WRITER_TEST_ROOT").unwrap());
    let stage = std::env::var("OPENTDM_WRITER_TEST_STAGE").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (store, work) =
            registered(&root, [7; 32], 8, vec![ByteRange { start: 0, end: 8 }]).await;
        save_record(&root.join("record.json"), work.record());
        let meta = store.client();
        let plan = meta
            .read_writer_plan("task".into())
            .unwrap()
            .resolve()
            .await
            .unwrap();
        let mut writer = Writer::start(
            FileTarget::new(work),
            plan,
            BufferBudget::new(1, 4).unwrap(),
        )
        .unwrap();
        let client = writer.client();
        write(&client, 1, 0, 0, b"ab").await;
        meta.commit_checkpoint(SyncedCheckpoint::from_writer(
            client.checkpoint().await.unwrap(),
        ))
        .unwrap()
        .resolve()
        .await
        .unwrap();
        write(&client, 1, 0, 2, b"cd").await;
        if stage != "write" {
            let proof = client.checkpoint().await.unwrap();
            if stage == "commit" {
                meta.commit_checkpoint(SyncedCheckpoint::from_writer(proof))
                    .unwrap()
                    .resolve()
                    .await
                    .unwrap();
            }
        }
        // marker 只在指定真实 I/O 或事务完成后出现；父进程终止后系统关闭句柄与实例锁。
        fs::write(root.join("ready"), stage.as_bytes()).unwrap();
        let _ = std::io::stdin().lock().lines().next();
        writer.finish_io().await.unwrap();
    });
}

/// 写后未同步、同步后未提交及提交后三个中断点均重开真实文件和 SQLite，只承认已保存前缀。
#[test]
fn real_process_interruptions_restore_only_committed_prefixes() {
    for stage in ["write", "sync", "commit"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut child = TestChild(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "download::tests::crash_child",
                    "--ignored",
                    "--nocapture",
                ])
                .env("OPENTDM_WRITER_TEST_ROOT", root)
                .env("OPENTDM_WRITER_TEST_STAGE", stage)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        while !root.join("ready").exists() {
            assert!(child.0.try_wait().unwrap().is_none());
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let store = MetadataStore::open(root.join("data-v2")).unwrap();
                let meta = store.client();
                let plan = meta
                    .read_writer_plan("task".into())
                    .unwrap()
                    .resolve()
                    .await
                    .unwrap();
                let saved = if stage == "commit" { 4 } else { 2 };
                assert_eq!(plan.ranges[0].written, saved);
                let record = load_record(&root.join("record.json"));
                let work = TargetDirectory::open(&root.join("downloads"))
                    .unwrap()
                    .reopen_work(record)
                    .unwrap();
                assert_eq!(work.actual_length().unwrap(), 8);
                let mut writer = Writer::start(
                    FileTarget::new(work),
                    plan,
                    BufferBudget::new(1, 4).unwrap(),
                )
                .unwrap();
                write(&writer.client(), 1, 0, saved, b"XY").await;
                let proof = writer.seal_and_sync().await.unwrap();
                meta.commit_checkpoint(SyncedCheckpoint::from_writer(proof))
                    .unwrap()
                    .resolve()
                    .await
                    .unwrap();
                let mut work = writer.finish_io().await.unwrap().into_work();
                let mut bytes = [0; 8];
                work.read_at(0, &mut bytes).unwrap();
                assert_eq!(
                    &bytes[..saved as usize],
                    if saved == 4 {
                        b"abcd".as_slice()
                    } else {
                        b"ab"
                    }
                );
                assert_eq!(&bytes[saved as usize..saved as usize + 2], b"XY");
            });
    }
}

/// 仅一 MiB 真实文件的短基准比较缓冲粒度和同步延迟，作为初始参数依据而非大文件性能承诺。
#[tokio::test]
async fn small_file_buffer_and_checkpoint_measurement() {
    let mut measurements = Vec::new();
    for block in [8192usize, 65536] {
        let temp = tempfile::tempdir().unwrap();
        let (store, work) = registered(
            temp.path(),
            [7; 32],
            1048576,
            vec![ByteRange {
                start: 0,
                end: 1048576,
            }],
        )
        .await;
        let meta = store.client();
        let plan: WriterPlan = meta
            .read_writer_plan("task".into())
            .unwrap()
            .resolve()
            .await
            .unwrap();
        let budget = BufferBudget::new(4, block).unwrap();
        let mut writer = Writer::start(FileTarget::new(work), plan, budget.clone()).unwrap();
        let client = writer.client();
        let bytes = vec![0x5a; block];
        let started = Instant::now();
        for offset in (0..1048576u64).step_by(block) {
            write(&client, 1, 0, offset, &bytes).await;
        }
        let write_us = started.elapsed().as_micros();
        let saved_at = Instant::now();
        let proof = writer.seal_and_sync().await.unwrap();
        meta.commit_checkpoint(SyncedCheckpoint::from_writer(proof))
            .unwrap()
            .resolve()
            .await
            .unwrap();
        let save_us = saved_at.elapsed().as_micros();
        writer.finish_io().await.unwrap();
        measurements.push(serde_json::json!({"block_bytes":block,"written_bytes":1048576,"write_calls":1048576/block,"write_us":write_us,"sync_and_commit_us":save_us,"allocated_buffer_bytes":budget.snapshot().allocated_bytes,"peak_in_use_bytes":budget.snapshot().peak_in_use_bytes}));
    }
    // 只有显式指定测试产物路径时才保存记录，日常 cargo test 不改动仓库文件。
    if let Some(path) = std::env::var_os("OPENTDM_WRITER_MEASUREMENT") {
        fs::write(path, serde_json::to_vec_pretty(&measurements).unwrap()).unwrap();
    }
    println!(
        "小文件写入测量：{}",
        serde_json::to_string(&measurements).unwrap()
    );
}
