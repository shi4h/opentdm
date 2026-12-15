use super::*;
use crate::metadata::cloud::*;
use opentdm_engine::http::CloudLink;

struct Fixture {
    provider: Provider,
    expired: AtomicBool,
    denied: AtomicBool,
    creates: AtomicUsize,
    url: String,
    size: u64,
    links: AtomicUsize,
    cleanup: AtomicUsize,
}
impl Drive for Fixture {
    fn provider(&self) -> Provider {
        self.provider
    }
    fn login(&self) -> Remote<'_, Login> {
        Box::pin(async {
            Ok(Login {
                uid: "1".into(),
                name: "测试账号".into(),
                credential: vec![1],
            })
        })
    }
    fn renew<'a>(&'a self, _: &'a [u8]) -> Remote<'a, Login> {
        Box::pin(async { Err(CloudError::LoginRequired) })
    }
    fn list<'a>(&'a self, _: &'a [u8], folder: &'a str) -> Remote<'a, Vec<CloudItem>> {
        Box::pin(async move {
            let entry = |name: String, folder: bool, bytes: u64| CloudItem {
                id: String::new(),
                locator: format!("cloud-v1:{}:fixture-private-{name}", self.provider.name()),
                path: vec![name],
                folder,
                bytes,
                version: Some([7; 32]),
            };
            if folder.contains("mixed-test") {
                return Ok(vec![
                    entry("direct.bin".into(), false, 65536),
                    entry("copy.bin".into(), false, 65536),
                ]);
            }
            if folder.ends_with("目录") {
                return Ok((0..101)
                    .map(|i| entry(format!("{i:03}.bin"), false, 65536))
                    .collect());
            }
            if folder.contains("share-test") {
                return Ok(vec![entry("目录".into(), true, 0)]);
            }
            let mut personal = entry("个人.bin".into(), false, self.size);
            personal.version = None;
            Ok(vec![
                personal,
                entry("..".into(), false, 1),
                entry("空间.bin".into(), false, opentdm_engine::http::MAX_BYTES),
            ])
        })
    }
    fn free_space<'a>(&'a self, _: &'a [u8]) -> Remote<'a, u64> {
        Box::pin(async move { Ok(1_000_000) })
    }
    fn access<'a>(&'a self, _: &'a [u8], locator: &'a str) -> Remote<'a, Access> {
        Box::pin(async move {
            if self.denied.load(Ordering::SeqCst) {
                return Err(CloudError::Permission);
            }
            if self.expired.load(Ordering::SeqCst) {
                return Err(CloudError::LoginRequired);
            }
            Ok(Access {
                version: [7; 32],
                bytes: self.size,
                direct: !locator.ends_with("copy.bin"),
            })
        })
    }
    fn link<'a>(&'a self, _: &'a [u8], _: &'a str, _: &'a Route) -> Remote<'a, CloudLink> {
        Box::pin(async move {
            let url = if self.links.fetch_add(1, Ordering::SeqCst) == 0 {
                self.url.replace("synthetic-secret", "expired")
            } else {
                self.url.clone()
            };
            Ok(CloudLink {
                url,
                referer: "https://pan.quark.cn/",
                user_agent: None,
                cookie: None,
                version: [7; 32],
                size: self.size,
            })
        })
    }
    fn create<'a>(
        &'a self,
        _: &'a [u8],
        _: &'a str,
        intent: &'a CopyIntent,
    ) -> Remote<'a, CopyReceipt> {
        self.creates.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(receipt(intent)) })
    }
    fn lookup<'a>(
        &'a self,
        _: &'a [u8],
        intent: &'a CopyIntent,
        _: Option<&'a str>,
    ) -> Remote<'a, Lookup> {
        Box::pin(async move { Ok(Lookup::Found(receipt(intent))) })
    }
    fn remove_if_owned<'a>(&'a self, _: &'a [u8], _: &'a CopyReceipt) -> Remote<'a, ()> {
        Box::pin(async move {
            self.cleanup.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}
fn receipt(intent: &CopyIntent) -> CopyReceipt {
    CopyReceipt {
        intent: intent.clone(),
        object_id: intent.id.clone(),
        created: true,
    }
}
fn open(store: &MetadataStore, drive: &Arc<Fixture>) -> TaskService {
    let limiter = RequestLimiter::default();
    let http = HttpEngine::new(limiter.clone()).unwrap();
    let cloud = CloudService::new(store.client(), vec![drive.clone()]);
    TaskService::open_with_cloud(store.client(), limiter, http, cloud).unwrap()
}
async fn browse(client: &TaskClient, provider: Provider, share: Option<&str>) -> Listing {
    let account = client.cloud.login(provider).await.unwrap();
    client
        .cloud
        .browse(BrowseRequest {
            account,
            folder: None,
            text: share
                .map(|host| format!("分享 https://{host}/s/share-test 提取码：AB12"))
                .unwrap_or_default(),
            code: String::new(),
            recursive: true,
        })
        .await
        .unwrap()
}
fn select(files: &Listing, dir: &Path, strategy: Strategy) -> Selection {
    Selection {
        ids: files
            .items
            .iter()
            .filter(|i| !i.folder)
            .map(|i| i.id.clone())
            .collect(),
        group: files.group.clone(),
        directory: dir.into(),
        strategy,
    }
}
fn fixture(server: &Server) -> Arc<Fixture> {
    provider_fixture(server, Provider::Quark)
}
fn provider_fixture(server: &Server, provider: Provider) -> Arc<Fixture> {
    Arc::new(Fixture {
        provider,
        expired: AtomicBool::new(false),
        denied: AtomicBool::new(false),
        creates: AtomicUsize::new(0),
        url: server.url.clone(),
        size: server.control.data.len() as u64,
        links: AtomicUsize::new(0),
        cleanup: AtomicUsize::new(0),
    })
}

#[tokio::test]
async fn cloud_personal_refresh_and_protect_paths() {
    let temp = tempfile::tempdir().unwrap();
    let server = server(false).await;
    let drive = fixture(&server);
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let mut service = open(&store, &drive);
    let client = service.client();
    let listing = browse(&client, Provider::Quark, None).await;
    let results = client
        .submit_cloud(select(&listing, temp.path(), Strategy::DirectOnly))
        .await
        .unwrap();
    assert_eq!(results[1].error, Some(ErrorCode::InvalidInput));
    assert_eq!(results[2].error, Some(ErrorCode::DiskSpace));
    let id = results[0].task.as_ref().unwrap();
    let row = wait_task(&client, id, |t| {
        matches!(t.state.as_str(), "completed" | "failed")
    })
    .await;
    assert_eq!(row.state, "completed", "{row:?}");
    assert_eq!(drive.links.load(Ordering::SeqCst), 2);
    let replay = client
        .submit_cloud(select(&listing, temp.path(), Strategy::DirectOnly))
        .await
        .unwrap();
    assert!(replay[0].duplicate);
    assert_eq!(replay[0].task.as_ref(), Some(id));
    assert_eq!(
        fs::read(temp.path().join("个人.bin")).unwrap(),
        *server.control.data
    );
    let task = store
        .client()
        .task_row(id.clone())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert!(!task.source_locator.contains("fixture-private"));
    assert!(!task.source_locator.contains("signature"));
    service.stop().await.unwrap();
}

#[tokio::test]
async fn cloud_group_101_replay_pause_restart_and_cleanup() {
    group_101(Provider::Quark, "pan.quark.cn").await;
}

#[tokio::test]
async fn cloud_group_101_uc() {
    group_101(Provider::Uc, "drive.uc.cn").await;
}

#[tokio::test]
async fn cloud_group_101_aliyun() {
    group_101(Provider::Aliyun, "www.alipan.com").await;
}

#[tokio::test]
async fn cloud_group_101_xunlei() {
    group_101(Provider::Xunlei, "pan.xunlei.com").await;
}

async fn group_101(provider: Provider, host: &str) {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let server = server(true).await;
    let drive = provider_fixture(&server, provider);
    let store = MetadataStore::open(dir.join("data-v2")).unwrap();
    let mut service = open(&store, &drive);
    let client = service.client();
    let listing = browse(&client, provider, Some(host)).await;
    let account = client
        .cloud
        .default_account(provider)
        .await
        .unwrap()
        .unwrap();
    fs::create_dir(dir.join("目录")).unwrap();
    let existing = dir.join("目录/100.bin");
    fs::write(&existing, b"existing").unwrap();
    let submit = || client.submit_cloud(select(&listing, dir, Strategy::Temporary));
    // 先用完整选择登记并触发首次授权。随后复用同一组重试待处理文件。
    let first = submit().await.unwrap();
    assert_eq!(first.len(), 101);
    assert_eq!(first[100].error, Some(ErrorCode::TargetConflict));
    assert_eq!(fs::read(&existing).unwrap(), b"existing");
    let first_id = first[0].task.as_ref().unwrap();
    let blocked = wait_task(&client, first_id, |t| t.state == "failed").await;
    assert_eq!(blocked.error, Some(ErrorCode::CloudConsent));
    client
        .cloud
        .authorize(account, Grant::Submission(listing.group.clone()))
        .await
        .unwrap();
    fs::rename(existing, dir.join("saved.bin")).unwrap();
    let replay = submit().await.unwrap();
    assert_eq!(replay.iter().filter(|r| r.duplicate).count(), 100);
    assert!(replay[100].task.is_some());
    let ids: Vec<String> = replay.iter().map(|r| r.task.clone().unwrap()).collect();
    // 等待首次未授权的队列停稳，给两个批次各留一个可运行的任务。
    client
        .control_batch(BatchControlRequest {
            action: ControlAction::Pause,
            ids: ids.clone(),
        })
        .await
        .unwrap();
    let snapshot = client.list().await.unwrap();
    for id in [&ids[0], &ids[100]] {
        let task = snapshot.tasks.iter().find(|t| &t.id == id).unwrap();
        if task.state == "failed" {
            client.retry(id.clone()).await.unwrap();
        } else {
            client.resume(id.clone()).await.unwrap();
        }
        wait_task(&client, id, |t| t.written_bytes > 0).await;
    }
    client
        .control_batch(BatchControlRequest {
            action: ControlAction::Pause,
            ids: ids.clone(),
        })
        .await
        .unwrap();
    service.stop().await.unwrap();
    store.close().unwrap();
    let store = MetadataStore::open(dir.join("data-v2")).unwrap();
    let mut service = open(&store, &drive);
    let client = service.client();
    let tasks = client.list().await.unwrap().tasks;
    assert_eq!(tasks.len(), 101);
    assert!(tasks
        .iter()
        .all(|row| row.group.as_ref() == Some(&listing.group)
            && matches!(row.state.as_str(), "paused" | "failed")));
    assert!(tasks.iter().any(|row| row.written_bytes > 0));
    server.control.body_gate.add_permits(100);
    client.resume(ids[0].clone()).await.unwrap();
    wait_task(&client, &ids[0], |t| t.state == "completed").await;
    assert_eq!(
        fs::read(dir.join("目录/000.bin")).unwrap(),
        *server.control.data
    );
    client.cloud.maintain().await.unwrap();
    assert_eq!(drive.cleanup.load(Ordering::SeqCst), 1);
    client
        .control_batch(BatchControlRequest {
            action: ControlAction::Remove,
            ids,
        })
        .await
        .unwrap();
    assert!(client.list().await.unwrap().tasks.is_empty());
    assert!(dir.join("目录/000.bin").exists());
    service.stop().await.unwrap();
}

#[tokio::test]
async fn cloud_uc_mixed() {
    mixed(Provider::Uc, "drive.uc.cn").await;
}
#[tokio::test]
async fn cloud_aliyun_mixed() {
    mixed(Provider::Aliyun, "www.alipan.com").await;
}
#[tokio::test]
async fn cloud_xunlei_mixed() {
    mixed(Provider::Xunlei, "pan.xunlei.com").await;
}

async fn mixed(provider: Provider, host: &str) {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let server = server(true).await;
    let drive = provider_fixture(&server, provider);
    let store = MetadataStore::open(dir.join("data-v2")).unwrap();
    let mut service = open(&store, &drive);
    let client = service.client();
    let account = client.cloud.login(provider).await.unwrap();
    let browse = |share: bool| {
        client.cloud.browse(BrowseRequest {
            account: account.clone(),
            folder: None,
            code: String::new(),
            recursive: true,
            text: if share {
                format!("分享 https://{host}/s/mixed-test 提取码：abc1")
            } else {
                String::new()
            },
        })
    };
    let personal = browse(false).await.unwrap();
    assert_eq!(personal.items[0].path, ["个人.bin"]);
    let direct_dir = dir.join("direct");
    fs::create_dir(&direct_dir).unwrap();
    let listing = browse(true).await.unwrap();
    let results = client
        .submit_cloud(select(&listing, &direct_dir, Strategy::DirectOnly))
        .await
        .unwrap();
    assert_eq!(results[1].error, Some(ErrorCode::CloudDirect));
    assert!(results[1].task.is_none());
    let id = results[0].task.as_ref().unwrap();
    wait_task(&client, id, |task| task.written_bytes > 0).await;
    assert_eq!(drive.links.load(Ordering::SeqCst), 2);
    assert_eq!(client.list().await.unwrap().tasks.len(), 1);
    client.pause(id.clone()).await.unwrap();
    let paused = wait_task(&client, id, |task| task.state == "paused").await;
    assert!(paused.written_bytes > 0);
    assert_eq!(paused.provider, Some(provider));
    client
        .cloud
        .authorize(account.clone(), Grant::Direct)
        .await
        .unwrap();
    let limited = browse(true).await.unwrap();
    let mut request = select(&limited, dir, Strategy::Smart);
    request.ids.remove(0);
    assert_eq!(
        client.submit_cloud(request).await.unwrap()[0].error,
        Some(ErrorCode::CloudDirect)
    );
    client
        .cloud
        .authorize(account.clone(), Grant::Revoke)
        .await
        .unwrap();
    let smart = browse(true).await.unwrap();
    let results = client
        .submit_cloud(select(&smart, dir, Strategy::Smart))
        .await
        .unwrap();
    let direct = results[0].task.as_ref().unwrap();
    let copy = results[1].task.as_ref().unwrap();
    wait_task(&client, direct, |task| task.written_bytes > 0).await;
    client.pause(direct.clone()).await.unwrap();
    let blocked = wait_task(&client, copy, |task| task.state == "failed").await;
    assert_eq!(blocked.error, Some(ErrorCode::CloudConsent));
    assert_eq!(drive.creates.load(Ordering::SeqCst), 0);
    client
        .cloud
        .authorize(account.clone(), Grant::Submission(smart.group.clone()))
        .await
        .unwrap();
    client.retry(copy.clone()).await.unwrap();
    wait_task(&client, copy, |task| task.written_bytes > 0).await;
    client.pause(copy.clone()).await.unwrap();
    service.stop().await.unwrap();
    store.close().unwrap();
    assert_eq!(drive.creates.load(Ordering::SeqCst), 1);
    assert_eq!(drive.cleanup.load(Ordering::SeqCst), 0);

    let store = MetadataStore::open(dir.join("data-v2")).unwrap();
    let mut service = open(&store, &drive);
    let client = service.client();
    drive.denied.store(true, Ordering::SeqCst);
    assert_eq!(
        client.resume(id.clone()).await.unwrap_err().code,
        ErrorCode::Forbidden
    );
    let denied = wait_task(&client, id, |task| task.state == "paused").await;
    assert_eq!(denied.error, Some(ErrorCode::Forbidden));
    assert_eq!(denied.written_bytes, paused.written_bytes);
    drive.denied.store(false, Ordering::SeqCst);
    drive.expired.store(true, Ordering::SeqCst);
    assert_eq!(
        client.resume(id.clone()).await.unwrap_err().code,
        ErrorCode::CloudLogin
    );
    let expired = wait_task(&client, id, |task| task.state == "paused").await;
    assert_eq!(expired.error, Some(ErrorCode::CloudLogin));
    assert_eq!(expired.written_bytes, paused.written_bytes);
    drive.expired.store(false, Ordering::SeqCst);
    assert_eq!(client.cloud.login(provider).await.unwrap(), account);
    server.control.body_gate.add_permits(100);
    client.resume(id.clone()).await.unwrap();
    client.resume(direct.clone()).await.unwrap();
    wait_task(&client, id, |task| task.state == "completed").await;
    wait_task(&client, direct, |task| task.state == "completed").await;
    drive.denied.store(true, Ordering::SeqCst);
    client.resume(copy.clone()).await.unwrap();
    wait_task(&client, copy, |task| task.state == "completed").await;
    drive.denied.store(false, Ordering::SeqCst);
    for (task, file) in [
        (id, "direct/direct.bin"),
        (direct, "direct.bin"),
        (copy, "copy.bin"),
    ] {
        wait_task(&client, task, |task| task.state == "completed").await;
        assert_eq!(fs::read(dir.join(file)).unwrap(), *server.control.data);
    }
    let files = client
        .cloud
        .browse(BrowseRequest {
            account,
            folder: None,
            code: String::new(),
            text: String::new(),
            recursive: false,
        })
        .await
        .unwrap();
    let mut request = select(&files, dir, Strategy::Smart);
    request.ids.truncate(1);
    let accepted = client.submit_cloud(request).await.unwrap();
    wait_task(&client, accepted[0].task.as_ref().unwrap(), |task| {
        task.state == "completed"
    })
    .await;
    assert_eq!(
        fs::read(dir.join("个人.bin")).unwrap(),
        *server.control.data
    );
    client.cloud.maintain().await.unwrap();
    assert_eq!(drive.creates.load(Ordering::SeqCst), 1);
    assert_eq!(drive.cleanup.load(Ordering::SeqCst), 1);
    service.stop().await.unwrap();
}

#[tokio::test]
async fn scheduling_cloud_48_live_ranges_across_two_hosts_resume_and_verify() {
    let temp = tempfile::tempdir().unwrap();
    let mut server = payload_server(true, crate::media::wave(48 * 65536)).await;
    server.url = server
        .url
        .replace("payload?signature=synthetic-secret", "multi");
    let drive = fixture(&server);
    let root = temp.path().join("data-v2");
    let store = MetadataStore::open(root.clone()).unwrap();
    let mut service = open(&store, &drive);
    let client = service.client();
    assert!(client.scheduling(None).await.unwrap().automatic);
    let config = Scheduling {
        automatic: false,
        host: 32,
        ..Default::default()
    };
    client.scheduling(Some(config)).await.unwrap();
    let listing = browse(&client, Provider::Quark, None).await;
    let mut request = select(&listing, temp.path(), Strategy::DirectOnly);
    request.ids.truncate(1);
    let id = client.submit_cloud(request).await.unwrap()[0]
        .task
        .clone()
        .unwrap();
    let row = wait_task(&client, &id, |t| t.working == 48 || t.state == "failed").await;
    assert_eq!(row.working, 48, "{row:?}");
    let held = server
        .control
        .held_hosts
        .each_ref()
        .map(|n| n.load(Ordering::SeqCst));
    assert_eq!(held, [24, 24]);
    let usage = client.resources().await.unwrap().http;
    assert_eq!((usage.hosts, usage.data), (2, 48));
    client
        .set_preferences(id.clone(), 40, Some(2))
        .await
        .unwrap();
    let row = client.details(id.clone()).await.unwrap();
    assert_eq!(row.task.running_connections, Some(48));
    assert_eq!(row.task.connections, 40);
    assert_eq!(row.ranges.len(), 48);
    let bookmark = store
        .client()
        .bookmark(id.clone(), row.task.generation as i64, None)
        .await
        .unwrap();
    bookmark.save(1).await.unwrap();
    client.pause(id.clone()).await.unwrap();
    assert_eq!(client.resources().await.unwrap().http.data, 0);
    let saved = client.details(id.clone()).await.unwrap();
    assert_eq!(saved.task.saved_bytes, 48 * 64);
    service.stop().await.unwrap();
    store.close().unwrap();
    let store = MetadataStore::open(root).unwrap();
    let mut service = open(&store, &drive);
    let client = service.client();
    assert_eq!(client.scheduling(None).await.unwrap(), config);
    let row = client.details(id.clone()).await.unwrap();
    assert_eq!(row.task.priority, 2);
    assert_eq!(row.task.saved_bytes, saved.task.saved_bytes);
    let history = store.client().playback_history().await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, id);
    assert_eq!(history[0].generation, row.task.generation as i64);
    client.resume(id.clone()).await.unwrap();
    let resumed = wait_task(&client, &id, |t| t.working == 40 || t.state == "failed").await;
    assert_eq!(resumed.running_connections, Some(40));
    server.control.body_gate.add_permits(100);
    let done = wait_task(&client, &id, |t| t.state == "completed").await;
    media::verify(&store, &done, &server.control.data).await;
    let published = store
        .client()
        .bookmark(id.clone(), done.generation as i64, None)
        .await
        .unwrap();
    assert!(published.same_file(&bookmark));
    assert_eq!(published.position, 1);
    assert_eq!(
        fs::read(temp.path().join("个人.bin")).unwrap(),
        *server.control.data
    );
    service.stop().await.unwrap();
}
