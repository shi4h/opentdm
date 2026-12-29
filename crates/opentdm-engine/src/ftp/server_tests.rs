//! 本机 libunftp 服务上的端到端测试：探测、多区间并行下载与前缀续传。
use super::{
    parse,
    plan::{initial_layout, FtpPlan},
    redacted_locator, session,
};
use crate::http::{CancellationToken, StreamEvent, BUFFER_SIZE};
use crate::transfer::RangedPlan;
use libunftp::ServerBuilder;
use std::{path::PathBuf, sync::Arc};
use unftp_sbe_fs::Filesystem;

const SIZE: usize = 3 * 1024 * 1024 + 123;

fn content() -> Vec<u8> {
    (0..SIZE).map(|index| (index * 31 % 251) as u8).collect()
}

/// 启动只读根目录的本机服务；每个测试使用独立被动端口段，避免并行抢端口。
async fn serve(tag: &str, passive: std::ops::RangeInclusive<u16>) -> (u16, String) {
    let root: PathBuf =
        std::env::temp_dir().join(format!("opentdm-ftp-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("data.bin"), content()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = ServerBuilder::new(Box::new(move || Filesystem::new(root.clone()).unwrap()))
        .passive_ports(passive)
        .build()
        .unwrap();
    tokio::spawn(async move {
        let _ = server.listen_with_listener(listener).await;
    });
    (port, format!("ftp://127.0.0.1:{port}/data.bin"))
}

async fn plan_for(raw: &str, connections: u8) -> FtpPlan {
    let location = parse(raw).unwrap();
    let facts = session::probe(&Default::default(), &location, &CancellationToken::new())
        .await
        .unwrap();
    let layout = initial_layout(&facts);
    FtpPlan::new(
        location,
        redacted_locator(raw).unwrap(),
        facts,
        connections,
        layout,
        crate::http::limit::RequestLimiter::default(),
    )
    .unwrap()
}

async fn drain(plan: &FtpPlan, index: usize, prefix: u64) -> Vec<(u64, Vec<u8>)> {
    let mut stream = plan
        .open_range(index, prefix, CancellationToken::new())
        .await
        .unwrap();
    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut chunks = Vec::new();
    loop {
        match stream.next(&mut buffer).await.unwrap() {
            StreamEvent::Data { offset, length } => {
                chunks.push((offset, buffer[..length].to_vec()))
            }
            StreamEvent::Complete => return chunks,
            StreamEvent::Restart { .. } => panic!("可续传来源不应要求重置"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_reports_size_and_resume_capability() {
    let (_, raw) = serve("probe", 50000..=50099).await;
    let location = parse(&raw).unwrap();
    let facts = session::probe(&Default::default(), &location, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(facts.size, SIZE as u64);
    assert!(facts.resumable, "服务端支持 REST 与 MDTM");
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_ranges_reassemble_the_exact_file() {
    let (_, raw) = serve("parallel", 50100..=50199).await;
    let plan = Arc::new(plan_for(&raw, 4).await);
    let mut tasks = Vec::new();
    for index in 0..plan.ranges().len() {
        let plan = plan.clone();
        tasks.push(tokio::spawn(async move { drain(&plan, index, 0).await }));
    }
    let mut assembled = vec![0u8; SIZE];
    let mut received = 0;
    for task in tasks {
        for (offset, bytes) in task.await.unwrap() {
            assembled[offset as usize..offset as usize + bytes.len()].copy_from_slice(&bytes);
            received += bytes.len();
        }
    }
    assert_eq!(received, SIZE);
    assert!(assembled == content());
}

#[tokio::test(flavor = "multi_thread")]
async fn open_range_resumes_after_the_confirmed_prefix() {
    let (_, raw) = serve("resume", 50200..=50299).await;
    let plan = plan_for(&raw, 2).await;
    let range = plan.ranges()[1];
    let chunks = drain(&plan, 1, 1000).await;
    assert_eq!(chunks[0].0, range.start + 1000);
    let total: usize = chunks.iter().map(|(_, bytes)| bytes.len()).sum();
    assert_eq!(total as u64, range.end - range.start - 1000);
    let expected = content();
    for (offset, bytes) in chunks {
        assert_eq!(
            bytes,
            expected[offset as usize..offset as usize + bytes.len()]
        );
    }
}

#[tokio::test]
async fn same_host_sessions_share_ftp_quota_and_leave_http_independent() {
    use crate::http::limit::{RequestClass, RequestLimiter, CONTROL_RESERVE, HOST_LIMIT};
    use crate::http::Failure;
    use std::time::Duration;
    let (_, raw) = serve("quota", 50300..=50399).await;
    let ftp = RequestLimiter::default();
    let http = RequestLimiter::default();
    let host = "127.0.0.1";
    let cancel = CancellationToken::new();
    let mut http_busy = Vec::new();
    for _ in 0..HOST_LIMIT {
        http_busy.push(
            http.acquire(host.into(), RequestClass::Control, &cancel)
                .await
                .unwrap(),
        );
    }
    let mut active = Vec::new();
    for _ in 0..HOST_LIMIT - CONTROL_RESERVE {
        let source = super::Source::probe(&ftp, &raw, &cancel).await.unwrap();
        let plan = source.plan(1, source.ranges()).unwrap();
        let mut stream = plan.open_range(0, 0, cancel.clone()).await.unwrap();
        assert!(matches!(
            stream.next(&mut [0; 1]).await.unwrap(),
            StreamEvent::Data { .. }
        ));
        active.push(stream);
    }
    assert_eq!(ftp.snapshot().data, HOST_LIMIT - CONTROL_RESERVE);
    let mut controls = Vec::new();
    for _ in 0..CONTROL_RESERVE {
        controls.push(
            ftp.acquire(host.into(), RequestClass::Control, &cancel)
                .await
                .unwrap(),
        );
    }
    let waiting = CancellationToken::new();
    let probe = super::Source::probe_registered(&ftp, &raw, None, &waiting);
    tokio::pin!(probe);
    assert!(tokio::time::timeout(Duration::from_millis(25), &mut probe)
        .await
        .is_err());
    assert_eq!(ftp.snapshot().waiting, 1);
    drop(http_busy);
    let _http_request = http
        .acquire(host.into(), RequestClass::Data, &cancel)
        .await
        .unwrap();
    waiting.cancel();
    assert_eq!(probe.await.unwrap_err().failure, Failure::Cancelled);
    assert_eq!(ftp.snapshot().waiting, 0);
    drop(controls);
    drop(active);
    assert_eq!(ftp.snapshot().active, 0);
}

/// 使用完整的 FTP 登录拒绝响应验证错误分类和探测名额的归还。
#[tokio::test]
async fn refused_login_releases_probe_quota() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ftp://{}/file", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        conn.write_all(b"220 ready\r\n").await.unwrap();
        // Windows 在关闭带未读数据的套接字时可能复位连接，须先接收完整 USER 命令。
        let mut command = String::new();
        BufReader::new(&mut conn)
            .read_line(&mut command)
            .await
            .unwrap();
        assert_eq!(command, "USER anonymous\r\n");
        conn.write_all(b"530 denied\r\n").await.unwrap();
    });
    let pool = Default::default();
    let result = super::Source::probe(&pool, &url, &CancellationToken::new()).await;
    assert_eq!(result.unwrap_err().failure, crate::http::Failure::FtpLogin);
    assert_eq!(pool.snapshot().active, 0);
}

/// FTP 区间在排队等待协议池额度与失败退避期间，必须通过 `range_activity` 如实反馈给自动调度。
#[tokio::test]
async fn ftp_range_activity_reports_waiting_resource_and_retrying() {
    use crate::http::limit::{RequestClass, RequestLimiter, CONTROL_RESERVE, HOST_LIMIT};
    use crate::http::{ByteRange, Failure};
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let raw = format!("ftp://{}/data.bin", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut conn, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                // 421 属于可重试 FTP 临时拒绝，会触发区间退避等待。
                let _ = conn.write_all(b"421 service busy\r\n").await;
            });
        }
    });

    let location = parse(&raw).unwrap();
    let facts = session::Facts {
        size: 8192,
        resumable: true,
        modified: Some("20260101000000".into()),
    };
    let layout = vec![
        ByteRange {
            start: 0,
            end: 4096,
        },
        ByteRange {
            start: 4096,
            end: 8192,
        },
    ];
    let pool = RequestLimiter::default();
    let plan = Arc::new(
        FtpPlan::new(
            location,
            redacted_locator(&raw).unwrap(),
            facts,
            2,
            layout,
            pool.clone(),
        )
        .unwrap(),
    );

    // 1. 占满同主机数据额度，验证区间等待额度期间上报 waitingResource。
    let hold_cancel = CancellationToken::new();
    let mut held = Vec::new();
    for _ in 0..HOST_LIMIT - CONTROL_RESERVE {
        held.push(
            pool.acquire("127.0.0.1".into(), RequestClass::Data, &hold_cancel)
                .await
                .unwrap(),
        );
    }
    let cancel = CancellationToken::new();
    let mut stream = plan.open_range(0, 0, cancel.clone()).await.unwrap();
    let reader = tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        let _ = stream.next(&mut buf).await;
    });
    let mut saw_waiting = false;
    for _ in 0..40 {
        if plan.range_activity()[0] == ("waitingResource", None) {
            saw_waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        saw_waiting,
        "FTP 区间等待主机额度期间必须上报 waitingResource"
    );

    // 2. 释放主机额度后连接收到 421 进入退避，必须上报 retrying 与 RetrySnapshot。
    drop(held);
    let mut observed = None;
    for _ in 0..60 {
        if let ("retrying", Some(snapshot)) = plan.range_activity()[0] {
            observed = Some(snapshot);
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let snapshot = observed.expect("FTP 区间进入退避等待期间必须上报 retrying 与 RetrySnapshot");
    assert!(snapshot.attempts >= 1);
    assert_eq!(snapshot.last_failure, Some(Failure::FtpStatus(421)));
    assert!(!snapshot.next_wait.is_zero());

    cancel.cancel();
    let _ = reader.await;
    server.abort();
}
