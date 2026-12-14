mod hf;
mod media;
use super::*;
use crate::{
    download::FileTarget,
    files::TargetDirectory,
    metadata::{MetadataStore, Submission},
};
use opentdm_engine::{
    http::{limit::RequestLimiter, CancellationToken, HttpEngine},
    writer::{BufferBudget, Writer},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::{JoinHandle, JoinSet},
};
mod batches;
mod cloud;
mod disposition;
mod ftp;
mod hls;
mod renewal;

#[derive(Clone)]
struct SourceControl {
    data: Arc<Vec<u8>>,
    version: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    body_requests: Arc<AtomicUsize>,
    held_hosts: Arc<[AtomicUsize; 2]>,
    fail_data: Arc<AtomicBool>,
    hold_probe: Arc<AtomicBool>,
    probe_gate: Arc<Semaphore>,
    hold_body: bool,
    body_gate: Arc<Semaphore>,
}
struct Server {
    url: String,
    control: SourceControl,
    worker: JoinHandle<()>,
}
impl Drop for Server {
    /// 夹具拥有其全部连接，不会留下服务端请求或占用固定端口。
    fn drop(&mut self) {
        self.worker.abort();
    }
}
/// 动态回环端口提供真实 HTTP，门闩分别控制探测和正文，便于观测四准备／三活动边界。
async fn server(hold_body: bool) -> Server {
    sized_server(hold_body, 65536).await
}
async fn sized_server(hold_body: bool, size: usize) -> Server {
    payload_server(hold_body, (0..size).map(|n| (n % 251) as u8).collect()).await
}
async fn payload_server(hold_body: bool, data: Vec<u8>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/payload?signature=synthetic-secret",
        listener.local_addr().unwrap()
    );
    let control = SourceControl {
        held_hosts: Default::default(),
        data: Arc::new(data),
        version: Arc::new(AtomicUsize::new(1)),
        requests: Arc::new(AtomicUsize::new(0)),
        body_requests: Arc::new(AtomicUsize::new(0)),
        fail_data: Arc::new(AtomicBool::new(false)),
        hold_probe: Arc::new(AtomicBool::new(false)),
        probe_gate: Arc::new(Semaphore::new(0)),
        hold_body,
        body_gate: Arc::new(Semaphore::new(0)),
    };
    let fixture = control.clone();
    let worker = tokio::spawn(async move {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                accepted=listener.accept()=>{let(socket,_)=accepted.unwrap();clients.spawn(serve(socket,fixture.clone()));}
                result=clients.join_next(),if !clients.is_empty()=>{if let Some(Err(error))=result{assert!(error.is_cancelled(),"测试来源失败：{error}");}}
            }
        }
    });
    Server {
        url,
        control,
        worker,
    }
}
/// 只接受 GET 并精确响应范围，探测不会受正文门闩影响；取消时也观察 TCP 关闭。
async fn serve(mut socket: TcpStream, control: SourceControl) {
    let mut bytes = Vec::new();
    let mut part = [0; 1024];
    while !bytes.ends_with(b"\r\n\r\n") {
        let size = socket.read(&mut part).await.unwrap();
        if size == 0 {
            return;
        }
        bytes.extend_from_slice(&part[..size]);
        assert!(bytes.len() < 16384);
    }
    control.requests.fetch_add(1, Ordering::SeqCst);
    let request = String::from_utf8(bytes).unwrap();
    assert!(request.starts_with("GET "));
    let range = request.lines().find_map(|line| {
        line.to_ascii_lowercase()
            .strip_prefix("range: bytes=")
            .map(str::to_owned)
    });
    let (start, end) = range
        .map(|range| {
            let (start, end) = range.trim().split_once('-').unwrap();
            (
                start.parse::<usize>().unwrap(),
                end.parse::<usize>().unwrap() + 1,
            )
        })
        .unwrap_or((0, control.data.len()));
    let probe = start == 0 && end == 1;
    let second = request.starts_with("GET /second ");
    if request.starts_with("GET /multi ") && !probe && (start / 65536) % 2 == 1 {
        let port = socket.local_addr().unwrap().port();
        let redirect=format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/second\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let _ = socket.write_all(redirect.as_bytes()).await;
        return;
    }
    if probe && control.hold_probe.load(Ordering::SeqCst) {
        let mut closed = [0; 1];
        tokio::select! {_=control.probe_gate.acquire()=>{},_=socket.read(&mut closed)=>{return;}}
    }
    if !probe {
        control.body_requests.fetch_add(1, Ordering::SeqCst);
    }
    if !probe && request.starts_with("GET /payload?signature=expired ") {
        let _ = socket
            .write_all(b"HTTP/1.1 403 Expired\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    }
    if !probe && control.fail_data.load(Ordering::SeqCst) {
        let _ = socket
            .write_all(b"HTTP/1.1 404 Missing\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    }
    let version = control.version.load(Ordering::SeqCst);
    let total = if request.starts_with("GET /payload?signature=shorter ") {
        control.data.len() - 1
    } else {
        control.data.len()
    };
    let head = format!(
        "HTTP/1.1 206 OK\r\nConnection: close\r\nContent-Length: {}\r\n\
         Content-Range: bytes {}-{}/{total}\r\nETag: \"v{version}\"\r\n\
         Content-Disposition: attachment; filename*=UTF-8''%E6%B5%8B%E8%AF%95.bin\r\n\r\n",
        end - start,
        start,
        end - 1
    );
    if socket.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let replacement;
    let body = if request.starts_with("GET /payload?signature=replacement ") {
        replacement = vec![42; end - start];
        replacement.as_slice()
    } else {
        &control.data[start..end]
    };
    if control.hold_body && body.len() > 64 {
        let prefix = body.len().min(64);
        if socket.write_all(&body[..prefix]).await.is_err() {
            return;
        }
        let mut closed = [0; 1];
        let held = &control.held_hosts[usize::from(second)];
        held.fetch_add(1, Ordering::SeqCst);
        let cancelled =
            tokio::select! {_=control.body_gate.acquire()=>false,_=socket.read(&mut closed)=>true};
        held.fetch_sub(1, Ordering::SeqCst);
        if cancelled {
            return;
        }
        let _ = socket.write_all(&body[prefix..]).await;
    } else {
        let _ = socket.write_all(body).await;
    }
}
/// 每项测试使用独立 data-v2 和下载目录，服务析构先于元数据关闭，最后才清理临时文件。
fn setup(root: &Path) -> (MetadataStore, TaskService, PathBuf) {
    let directory = root.join("downloads");
    fs::create_dir(&directory).unwrap();
    let store = MetadataStore::open(root.join("data-v2")).unwrap();
    let service = TaskService::open(store.client()).unwrap();
    (store, service, directory)
}
/// 相同提交 key 的输入保持完全一致，可模拟回执丢失后原请求重放。
fn request(server: &Server, directory: &Path, key: &str) -> AddRequest {
    AddRequest {
        submission: key.into(),
        url: server.url.clone(),
        directory: directory.to_owned(),
        filename: Some(format!("{key}.bin")),
        connections: None,
    }
}
/// 等待有界实际状态变化，不用长时间睡眠或伪造任务投影。
async fn wait_task(
    client: &TaskClient,
    id: &str,
    predicate: impl Fn(&TaskView) -> bool,
) -> TaskView {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let task = client
                .list()
                .await
                .unwrap()
                .tasks
                .into_iter()
                .find(|task| task.id == id)
                .unwrap();
            if predicate(&task) {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

/// 并发重复提交只接收一项；已保存暂停后重放不会再探测，指纹变化则拒绝。
#[tokio::test]
async fn concurrent_submission_and_replayed_receipt_keep_one_task() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    assert_eq!(
        TaskService::open(store.client()).err().unwrap().code,
        ErrorCode::Busy
    );
    let mut requests = JoinSet::new();
    for _ in 0..12 {
        let client = client.clone();
        let input = request(&server, &directory, "same");
        requests.spawn(async move { client.add(input).await.unwrap() });
    }
    let mut ids = Vec::new();
    while let Some(result) = requests.join_next().await {
        ids.push(result.unwrap().id);
    }
    assert!(ids.iter().all(|id| id == &ids[0]));
    assert_eq!(client.list().await.unwrap().tasks.len(), 1);
    wait_task(&client, &ids[0], |task| task.written_bytes > 0).await;
    client.pause(ids[0].clone()).await.unwrap();
    let before = server.control.requests.load(Ordering::SeqCst);
    assert!(
        client
            .add(request(&server, &directory, "same"))
            .await
            .unwrap()
            .duplicate
    );
    assert_eq!(server.control.requests.load(Ordering::SeqCst), before);
    let mut changed = request(&server, &directory, "same");
    changed.connections = Some(16);
    assert_eq!(
        client.add(changed).await.unwrap_err().code,
        ErrorCode::IdentityConflict
    );
    assert!(!format!("{:?}", client.list().await.unwrap()).contains("synthetic-secret"));
    service.stop().await.unwrap();
}

/// 调用者丢弃接收 future 不撤销已接受准备；重放同身份仍能确认原任务且不多占名额。
#[tokio::test]
async fn lost_add_reply_does_not_cancel_acceptance() {
    let server = server(true).await;
    server.control.hold_probe.store(true, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let caller = client.clone();
    let input = request(&server, &directory, "lost");
    let pending = tokio::spawn(async move { caller.add(input).await });
    tokio::time::timeout(Duration::from_secs(3), async {
        while server.control.requests.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    pending.abort();
    let _ = pending.await;
    server.control.hold_probe.store(false, Ordering::SeqCst);
    server.control.probe_gate.add_permits(1);
    let accepted = client
        .add(request(&server, &directory, "lost"))
        .await
        .unwrap();
    assert_eq!(client.list().await.unwrap().tasks.len(), 1);
    client.pause(accepted.id).await.unwrap();
    service.stop().await.unwrap();
}

#[tokio::test]
async fn scheduling_queued_priority_takes_next_slot_and_preserves_fifo_turn() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    client
        .scheduling(Some(Scheduling {
            tasks: 1,
            ..Default::default()
        }))
        .await
        .unwrap();
    let mut ids = Vec::new();
    for key in ["first", "normal", "high-a", "high-b", "high-c"] {
        ids.push(
            client
                .add(request(&server, &directory, key))
                .await
                .unwrap()
                .id,
        );
    }
    wait_task(&client, &ids[0], |task| task.written_bytes > 0).await;
    for id in &ids[2..] {
        assert_eq!(
            client.details(id.clone()).await.unwrap().task.operation,
            Some(Operation::Waiting)
        );
        client
            .set_preferences(id.clone(), 8, Some(2))
            .await
            .unwrap();
    }
    // 第四次分配让最早入队的普通任务取得进展。
    for (running, next) in [(0, 2), (2, 3), (3, 1), (1, 4)] {
        client.pause(ids[running].clone()).await.unwrap();
        wait_task(&client, &ids[next], |task| task.written_bytes > 0).await;
        assert_eq!(client.resources().await.unwrap().active, 1);
    }
    service.stop().await.unwrap();
}

/// 三个活动槽位和排队补位真实运行；配置只在下一轮生效，暂停保存后旧证明不可再提交。
#[tokio::test]
async fn three_task_scheduler_pause_resume_and_next_round_connections() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut ids = Vec::new();
    for key in ["a", "b", "c", "d"] {
        ids.push(
            client
                .add(request(&server, &directory, key))
                .await
                .unwrap()
                .id,
        );
    }
    for id in &ids[..3] {
        wait_task(&client, id, |task| task.written_bytes > 0).await;
    }
    let resources = client.resources().await.unwrap();
    assert_eq!(resources.active, 3);
    assert_eq!(resources.queued, 1);
    assert!(resources.preparing <= 4);
    let original = client.details(ids[0].clone()).await.unwrap();
    assert_eq!(original.task.running_connections, Some(8));
    client.set_connections(ids[0].clone(), 1).await.unwrap();
    assert_eq!(
        client
            .details(ids[0].clone())
            .await
            .unwrap()
            .task
            .running_connections,
        Some(8)
    );
    client.pause(ids[0].clone()).await.unwrap();
    let paused = client.details(ids[0].clone()).await.unwrap();
    assert_eq!(paused.task.state, "paused");
    assert!(paused.task.saved_bytes > 0);
    assert_eq!(
        paused
            .ranges
            .iter()
            .map(|r| (r.start, r.end))
            .collect::<Vec<_>>(),
        original
            .ranges
            .iter()
            .map(|r| (r.start, r.end))
            .collect::<Vec<_>>()
    );
    wait_task(&client, &ids[3], |task| task.written_bytes > 0).await;
    // 持有真实旧代次证明，下一轮开始后提交必须被数据库拒绝。
    let row = store
        .client()
        .task_row(ids[0].clone())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let runtime = row.runtime.unwrap();
    let work = TargetDirectory::open(Path::new(&runtime.directory))
        .unwrap()
        .reopen_work(runtime.work.unwrap())
        .unwrap();
    let plan = store
        .client()
        .read_writer_plan(ids[0].clone())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let mut writer = Writer::start(
        FileTarget::new(work),
        plan,
        BufferBudget::new(1, 4096).unwrap(),
    )
    .unwrap();
    let stale = writer.seal_and_sync().await.unwrap();
    drop(writer.finish_io().await.unwrap());
    client.resume(ids[0].clone()).await.unwrap();
    assert_eq!(
        client.details(ids[0].clone()).await.unwrap().task.state,
        "queued"
    );
    client.pause(ids[1].clone()).await.unwrap();
    let resumed = wait_task(&client, &ids[0], |task| {
        task.state == "downloading" && task.running_connections == Some(1)
    })
    .await;
    assert!(resumed.generation > paused.task.generation);
    assert_eq!(
        store
            .client()
            .commit_checkpoint(crate::metadata::SyncedCheckpoint::from_writer(stale))
            .unwrap()
            .resolve()
            .await
            .unwrap_err(),
        crate::metadata::Error::StaleGeneration
    );
    assert!(client.resources().await.unwrap().active <= 3);
    service.stop().await.unwrap();
}

/// 下载失败重试沿用身份；完成接收经过持久发布事务，最终文件与来源逐字节相同。
#[tokio::test]
async fn failed_transfer_retry_keeps_id_and_hands_off_finalization() {
    let server = server(false).await;
    server.control.fail_data.store(true, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(request(&server, &directory, "retry"))
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |task| task.state == "failed").await;
    server.control.fail_data.store(false, Ordering::SeqCst);
    client.retry(id.clone()).await.unwrap();
    let completed = wait_task(&client, &id, |task| task.state == "completed").await;
    assert_eq!(completed.saved_bytes, 65536);
    assert_eq!(
        fs::read(directory.join("retry.bin")).unwrap(),
        *server.control.data
    );
    assert_eq!(
        client.pause(id).await.unwrap_err().code,
        ErrorCode::InvalidState
    );
    service.stop().await.unwrap();
}

/// 源版本变化时保留已保存内容并拒绝继续，不能默默采用新版本或删除工作文件。
#[tokio::test]
async fn changed_source_refuses_resume_and_preserves_file() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(request(&server, &directory, "changed"))
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |task| task.written_bytes > 0).await;
    client.pause(id.clone()).await.unwrap();
    let row = store
        .client()
        .task_row(id.clone())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let record = row.runtime.unwrap().work.unwrap();
    let path = directory.join(&record.work_name);
    let before = fs::read(&path).unwrap();
    server.control.version.store(2, Ordering::SeqCst);
    assert_eq!(
        client.resume(id.clone()).await.unwrap_err().code,
        ErrorCode::SourceChanged
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(client.details(id).await.unwrap().task.state, "paused");
    service.stop().await.unwrap();
}

/// 暂停和停止遇到数据库保存失败均不能成功；保留运行器后解除故障，可原地保存而不重新联网。
#[tokio::test]
async fn pause_save_failure_keeps_service_and_retries_without_network() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(request(&server, &directory, "save"))
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |task| task.written_bytes > 0).await;
    store
        .client()
        .reject_test_writes(true)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(
        client.pause(id.clone()).await.unwrap_err().code,
        ErrorCode::SaveFailed
    );
    assert_eq!(client.resources().await.unwrap().pending_save, 1);
    assert_ne!(
        client.details(id.clone()).await.unwrap().task.state,
        "paused"
    );
    assert_eq!(
        service.stop().await.unwrap_err().code,
        ErrorCode::SaveFailed
    );
    let requests = server.control.requests.load(Ordering::SeqCst);
    store
        .client()
        .reject_test_writes(false)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    service.stop().await.unwrap();
    assert_eq!(server.control.requests.load(Ordering::SeqCst), requests);
    let row = store
        .client()
        .task_row(id)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(row.state, "paused");
    assert!(row.saved > 0);
}

/// 重新打开真实 V2 任务库和工作登记不会联网，手动继续才核验来源并从已保存前缀接收。
#[tokio::test]
async fn restart_is_offline_and_manual_resume_uses_durable_record() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(request(&server, &directory, "restart"))
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |task| task.written_bytes > 0).await;
    client.pause(id.clone()).await.unwrap();
    let saved = client.details(id.clone()).await.unwrap().task.saved_bytes;
    service.stop().await.unwrap();
    drop(service);
    store.close().unwrap();
    let before = server.control.requests.load(Ordering::SeqCst);
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let mut service = TaskService::open(store.client()).unwrap();
    let client = service.client();
    assert_eq!(
        client.details(id.clone()).await.unwrap().task.saved_bytes,
        saved
    );
    assert_eq!(server.control.requests.load(Ordering::SeqCst), before);
    client.resume(id.clone()).await.unwrap();
    wait_task(&client, &id, |task| task.written_bytes > saved).await;
    client.pause(id.clone()).await.unwrap();
    assert!(client.details(id).await.unwrap().task.saved_bytes > saved);
    service.stop().await.unwrap();
}

/// 四路准备共用上限，未获接收的操作也有界；文件名缺省从来源建议取得，仍经过目标检查。
#[tokio::test]
async fn preparation_limit_and_default_filename() {
    let server = server(false).await;
    server.control.hold_probe.store(true, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut calls = JoinSet::new();
    for index in 0..8 {
        let input = request(&server, &directory, &format!("prepare{index}"));
        let client = client.clone();
        calls.spawn(async move { client.add(input).await });
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while server.control.requests.load(Ordering::SeqCst) < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(client.resources().await.unwrap().preparing, 4);
    assert_eq!(server.control.requests.load(Ordering::SeqCst), 4);
    server.control.hold_probe.store(false, Ordering::SeqCst);
    server.control.probe_gate.add_permits(4);
    while let Some(result) = calls.join_next().await {
        result.unwrap().unwrap();
    }
    let mut input = request(&server, &directory, "filename");
    input.filename = None;
    let id = client.add(input).await.unwrap().id;
    assert_eq!(client.details(id).await.unwrap().task.filename, "测试.bin");
    service.stop().await.unwrap();
}

/// 最终文件已存在、同目标预约及字段错误均有明确拒绝，不能覆盖用户内容或多接收任务。
#[tokio::test]
async fn target_reservations_and_field_errors_are_explicit() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    fs::write(directory.join("occupied.bin"), b"user").unwrap();
    let error = client
        .add(request(&server, &directory, "occupied"))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::TargetConflict);
    assert_eq!(fs::read(directory.join("occupied.bin")).unwrap(), b"user");
    let mut invalid = request(&server, &directory, "invalid");
    invalid.filename = Some(
        if cfg!(windows) {
            "bad:stream"
        } else {
            "bad/name"
        }
        .into(),
    );
    assert_eq!(
        client.add(invalid).await.unwrap_err().field,
        Some("filename")
    );
    let first = client
        .add(request(&server, &directory, "reserved"))
        .await
        .unwrap();
    let mut conflict = request(&server, &directory, "another");
    conflict.filename = Some("RESERVED.BIN".into());
    assert_eq!(
        client.add(conflict).await.unwrap_err().code,
        ErrorCode::TargetConflict
    );
    assert_eq!(client.list().await.unwrap().tasks.len(), 1);
    client.pause(first.id).await.unwrap();
    service.stop().await.unwrap();
}

/// 容量测试直接生成小型元数据，再通过真实应用接收竞争最后名额，不进行大量下载。
#[tokio::test]
async fn application_capacity_competition_preserves_ten_thousand_limit() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("downloads");
    fs::create_dir(&directory).unwrap();
    MetadataStore::open(temp.path().join("data-v2"))
        .unwrap()
        .close()
        .unwrap();
    let db = rusqlite::Connection::open(temp.path().join("data-v2/metadata.sqlite3")).unwrap();
    db.execute_batch("BEGIN; WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<9999) INSERT INTO tasks(id,source_identity,source_locator,target_path,connections,state) SELECT printf('seed_%05d',x),zeroblob(32),'test','test',8,'completed' FROM n; INSERT INTO submissions SELECT id,zeroblob(32),id FROM tasks; COMMIT;").unwrap();
    drop(db);
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let mut service = TaskService::open(store.client()).unwrap();
    let client = service.client();
    let (a, b) = tokio::join!(
        client.add(request(&server, &directory, "last_a")),
        client.add(request(&server, &directory, "last_b"))
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert_eq!(
        a.as_ref().err().or(b.as_ref().err()).unwrap().code,
        ErrorCode::Capacity
    );
    assert_eq!(client.list().await.unwrap().tasks.len(), 10000);
    service.stop().await.unwrap();
}

/// 已有任务和各类终态离线归类，旧版本缺失恢复信息明确保留；不借启动扫描自动下载。
#[tokio::test]
async fn startup_preserves_failed_completed_and_removal_facts() {
    let server = server(false).await;
    let temp = tempfile::tempdir().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    for state in [
        "queued",
        "downloading",
        "paused",
        "failed",
        "completed",
        "removing",
        "finalizing",
    ] {
        store
            .client()
            .accept(Submission {
                key: state.into(),
                fingerprint: [1; 32],
                task_id: state.into(),
                source_identity: [2; 32],
                source_locator: server.url.clone(),
                target_path: "test".into(),
                connections: 8,
            })
            .unwrap()
            .resolve()
            .await
            .unwrap();
    }
    store.close().unwrap();
    let db = rusqlite::Connection::open(temp.path().join("data-v2/metadata.sqlite3")).unwrap();
    db.execute("UPDATE tasks SET state=id", []).unwrap();
    drop(db);
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let mut service = TaskService::open(store.client()).unwrap();
    let client = service.client();
    for task in client.list().await.unwrap().tasks {
        assert_eq!(
            task.state,
            if matches!(task.id.as_str(), "queued" | "downloading") {
                "paused"
            } else {
                task.id.as_str()
            }
        );
    }
    assert_eq!(
        client.resume("paused".into()).await.unwrap_err().code,
        ErrorCode::RecoveryUnavailable
    );
    assert_eq!(server.control.requests.load(Ordering::SeqCst), 0);
    service.stop().await.unwrap();
}

/// 四档本轮偏好都通过真实任务启动，实际下载和准备仍受同一全局额度约束。
#[tokio::test]
async fn application_connections_support_one_eight_sixteen_thirty_two() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    for count in [1, 8, 16, 32] {
        let mut input = request(&server, &directory, &format!("connections{count}"));
        input.connections = Some(count);
        let id = client.add(input).await.unwrap().id;
        let task = wait_task(&client, &id, |task| {
            task.state == "downloading" && task.written_bytes > 0
        })
        .await;
        assert_eq!(task.running_connections, Some(count));
        assert!(client.resources().await.unwrap().http.active <= 36);
        client.pause(id).await.unwrap();
    }
    service.stop().await.unwrap();
}

/// 创建后登记前中断留下未知同名文件时，恢复只报归属不明，不覆盖、认领或清理该文件。
#[tokio::test]
async fn interrupted_creation_keeps_unknown_work_file() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("downloads");
    fs::create_dir(&directory).unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let http = HttpEngine::new(RequestLimiter::default()).unwrap();
    let source = http
        .probe(&server.url, &CancellationToken::new())
        .await
        .unwrap();
    let target = TargetDirectory::open(&directory).unwrap();
    store
        .client()
        .register_task(crate::metadata::Registration {
            cloud: None,
            hls_segments: None,
            submission: Submission {
                key: "crash".into(),
                fingerprint: [1; 32],
                task_id: "creation-task".into(),
                source_identity: source.identity_digest(),
                source_locator: server.url.clone(),
                target_path: directory.join("final.bin").to_string_lossy().into_owned(),
                connections: 8,
            },
            directory: directory.to_string_lossy().into_owned(),
            filename: "final.bin".into(),
            target_key: "a".repeat(64),
            directory_identity: target.identity().clone(),
            total: source.size(),
        })
        .unwrap()
        .resolve()
        .await
        .unwrap();
    store
        .client()
        .begin_execution("creation-task".into(), 0, 8, None)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let unknown = directory.join(".opentdm-creation-task-1.partial");
    fs::write(&unknown, b"unregistered-content").unwrap();
    drop(target);
    let before = server.control.requests.load(Ordering::SeqCst);
    let mut service = TaskService::open(store.client()).unwrap();
    assert_eq!(server.control.requests.load(Ordering::SeqCst), before);
    let client = service.client();
    client.resume("creation-task".into()).await.unwrap();
    let task = wait_task(&client, "creation-task", |task| task.state == "failed").await;
    assert_eq!(task.error, Some(ErrorCode::RecoveryUnavailable));
    assert_eq!(fs::read(&unknown).unwrap(), b"unregistered-content");
    service.stop().await.unwrap();
}

/// 普通请求占满 64 个回执位置时，停止仍有独立入口；取消全部准备后没有任务被暗中接收。
#[tokio::test]
async fn stop_has_reserved_capacity_when_preparation_requests_fill_queue() {
    let server = server(true).await;
    server.control.hold_probe.store(true, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut pending = JoinSet::new();
    for index in 0..64 {
        let input = request(&server, &directory, &format!("waiting{index}"));
        let client = client.clone();
        pending.spawn(async move { client.add(input).await });
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if matches!(
                client.list().await,
                Err(ServiceError {
                    code: ErrorCode::Busy,
                    ..
                })
            ) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), service.stop())
        .await
        .unwrap()
        .unwrap();
    while let Some(result) = pending.join_next().await {
        assert!(result.unwrap().is_err());
    }
    assert!(store
        .client()
        .list_tasks(String::new())
        .unwrap()
        .resolve()
        .await
        .unwrap()
        .is_empty());
}

/// 排队状态和活动终态任一提交失败都不能回报停止成功；故障解除后同一服务可重新完成停止。
#[tokio::test]
async fn stop_preserves_failed_state_commits_until_retry() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut ids = Vec::new();
    for index in 0..4 {
        ids.push(
            client
                .add(request(&server, &directory, &format!("state{index}")))
                .await
                .unwrap()
                .id,
        );
    }
    for id in &ids[..3] {
        wait_task(&client, id, |task| task.written_bytes > 0).await;
    }
    store
        .client()
        .reject_test_states(true)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(
        service.stop().await.unwrap_err().code,
        ErrorCode::SaveFailed
    );
    assert!(client.resources().await.unwrap().pending_save > 0);
    store
        .client()
        .reject_test_states(false)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    service.stop().await.unwrap();
    for id in ids {
        assert_eq!(
            store
                .client()
                .task_row(id)
                .unwrap()
                .resolve()
                .await
                .unwrap()
                .state,
            "paused"
        );
    }
}
