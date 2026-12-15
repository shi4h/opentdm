use super::*;
use crate::media::{Media, Session};

fn local() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .no_proxy()
        .build()
        .unwrap()
}
pub(super) async fn verify(store: &MetadataStore, task: &TaskView, data: &[u8]) {
    let media = Media::standard(store.client(), task.id.clone(), task.generation as i64)
        .await
        .unwrap();
    let session = Session::open(media).await.unwrap();
    let bytes = local()
        .get(session.address())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), data);
    session.close().await;
}

#[tokio::test]
async fn media_seek_with_one_slot_waits_for_ack_then_survives_publish() {
    let server = sized_server(true, 2 * 1024 * 1024).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut add = request(&server, &directory, "movie");
    add.connections = Some(1);
    let id = client.add(add).await.unwrap().id;
    let task = wait_task(&client, &id, |t| t.written_bytes == 64).await;
    client
        .set_preferences(id.clone(), 1, Some(0))
        .await
        .unwrap();
    let db = store.client();
    let live = db.media.get(&id).unwrap();
    let session = Session::open(
        Media::standard(db, id.clone(), task.generation as i64)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    let http = local();
    let url = session.address();
    let info = http.head(&url).send().await.unwrap();
    assert_eq!(info.headers()["content-length"], "2097152");
    assert_eq!(
        http.get(format!("{url}/x")).send().await.unwrap().status(),
        404
    );
    assert_eq!(
        http.get(&url)
            .header("Host", "other")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    for invalid in ["bytes=2097152-", "bytes=2-1", "bytes=1-3,7-9", "bytes=-0"] {
        assert_eq!(
            http.get(&url)
                .header("Range", invalid)
                .send()
                .await
                .unwrap()
                .status(),
            416
        );
    }
    let first = http
        .get(&url)
        .header("Range", "bytes=0-63")
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 206);
    assert_eq!(
        first.bytes().await.unwrap().as_ref(),
        &server.control.data[..64]
    );
    // 最后一个区间尚未调度。首 64 字节之后的空洞必须等待写入者。
    let start = task.total_bytes - 1024;
    let pending = http.get(&url).header("Range", "bytes=-1024").send();
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(Duration::from_millis(350), &mut pending)
            .await
            .is_err()
    );
    assert_eq!(live.wanted(), Some(15));
    assert_eq!(live.writer.watch_written().borrow().written, 128);
    server.control.body_gate.add_permits(1);
    let tail = pending.await.unwrap();
    assert_eq!(tail.status(), 206);
    assert_eq!(
        tail.bytes().await.unwrap().as_ref(),
        &server.control.data[start as usize..]
    );
    wait_task(&client, &id, |t| t.state == "completed").await;
    let full = http.get(&url).send().await.unwrap().bytes().await.unwrap();
    assert_eq!(full.as_ref(), server.control.data.as_slice());
    session.close().await;
    assert!(http.get(&url).send().await.is_err());
    assert_eq!(live.wanted(), None);
    assert_eq!(client.details(id).await.unwrap().task.priority, 0);
    service.stop().await.unwrap();
}

#[tokio::test]
async fn media_pause_hole_and_stale_generation() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(request(&server, &directory, "clip"))
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |t| t.written_bytes >= 8 * 64).await;
    client.pause(id.clone()).await.unwrap();
    let task = client.details(id.clone()).await.unwrap().task;
    let session = Session::open(
        Media::standard(store.client(), id.clone(), task.generation as i64)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    let http = local();
    let url = session.address();
    let data = http
        .get(&url)
        .header("Range", "bytes=0-63")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(data.as_ref(), &server.control.data[..64]);
    assert_eq!(
        http.get(&url)
            .header("Range", "bytes=64-80")
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    let embedded = Session::embedded(
        Media::standard(store.client(), id.clone(), task.generation as i64)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    let waiting = http
        .get(embedded.address())
        .header("Range", "bytes=64-80")
        .send();
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut waiting)
            .await
            .is_err()
    );
    embedded.close().await;
    assert!(waiting.await.is_err());
    // 模拟已取消的 Range 仍在阻塞线程中读取。恢复必须等最后一个读句柄释放。
    let reading = store.client().media.files(&id).read_owned().await;
    let resume = client.resume(id.clone());
    tokio::pin!(resume);
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut resume)
        .await
        .is_err());
    drop(reading);
    tokio::time::timeout(Duration::from_secs(4), resume)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(http.get(&url).send().await.unwrap().status(), 410);
    session.close().await;
    service.stop().await.unwrap();
}

#[tokio::test]
async fn media_close_releases_waiter_and_preserves_low_priority() {
    let source = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(request(&source, &directory, "clip"))
        .await
        .unwrap()
        .id;
    let task = wait_task(&client, &id, |t| t.written_bytes >= 512).await;
    let db = store.client();
    let live = db.media.get(&id).unwrap();
    let session = Session::open(
        Media::standard(db, id.clone(), task.generation as i64)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    let http = local();
    let url = session.address();
    let waiting = tokio::spawn(http.get(&url).header("Range", "bytes=70-99").send());
    tokio::time::timeout(Duration::from_secs(2), async {
        while live.wanted() != Some(0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    client
        .set_preferences(id.clone(), 8, Some(0))
        .await
        .unwrap();
    session.close().await;
    assert_eq!(live.wanted(), None);
    assert!(waiting.await.unwrap().is_err());
    assert!(http.get(&url).send().await.is_err());
    source.control.body_gate.add_permits(16);
    let done = wait_task(&client, &id, |t| t.state == "completed").await;
    assert_eq!(done.priority, 0);
    service.stop().await.unwrap();
}

#[tokio::test]
async fn media_history_survives_restart_and_rejects_deleted_file() {
    let server = server(false).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(request(&server, &directory, "clip"))
        .await
        .unwrap()
        .id;
    let task = wait_task(&client, &id, |t| t.state == "completed").await;
    let generation = task.generation as i64;
    let mark = store
        .client()
        .bookmark(id.clone(), generation, None)
        .await
        .unwrap();
    mark.save(3250).await.unwrap();
    assert!(mark.save(u64::MAX).await.is_err());
    service.stop().await.unwrap();
    store.close().unwrap();

    let reopened = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let db = reopened.client();
    let mut service = TaskService::open(db.clone()).unwrap();
    let history = db.playback_history().await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].name, "clip.bin");
    let mark = db
        .bookmark(id.clone(), history[0].generation, None)
        .await
        .unwrap();
    assert_eq!(mark.position, 3250);
    #[cfg(target_os = "linux")]
    {
        // 只接收 URL、无位置回传的进程退出后保留已有记录。
        let media = Media::standard(db.clone(), id.clone(), history[0].generation)
            .await
            .unwrap();
        let player = Session::launch(media, Path::new("/usr/bin/true"), mark.clone(), true)
            .await
            .unwrap();
        player.close().await;
        assert_eq!(db.playback_history().await.unwrap()[0].position, 3250);
    }
    super::disposition::remove(&service.client(), vec![id]).await;
    assert!(mark.save(4400).await.is_err());
    assert!(db.playback_history().await.unwrap().is_empty());
    assert_eq!(
        fs::read(directory.join("clip.bin")).unwrap(),
        server.control.data.as_slice()
    );
    service.stop().await.unwrap();
}
