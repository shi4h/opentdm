use super::*;

/// 先经过真实写入和暂停屏障，取得对话框可以提交的任务代次。
async fn paused(client: &TaskClient, server: &Server, directory: &Path) -> TaskView {
    let id = client
        .add(request(server, directory, "renew"))
        .await
        .unwrap()
        .id;
    wait_task(client, &id, |task| task.written_bytes > 0).await;
    client.pause(id.clone()).await.unwrap();
    let task = client.details(id).await.unwrap().task;
    assert!(task.plain_http && task.saved_bytes > 0);
    task
}

/// 每次请求携带窗口打开时的旧代次，便于验证迟到的确认。
fn change(task: &TaskView, url: &str, restart: bool) -> RenewRequest {
    RenewRequest {
        id: task.id.clone(),
        generation: task.generation,
        url: url.into(),
        restart,
    }
}

#[tokio::test]
async fn signed_url_renewal_survives_restart_and_keeps_prefixes() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, dir) = setup(temp.path());
    let client = service.client();
    let task = paused(&client, &server, &dir).await;
    let next = server.url.replace("synthetic-secret", "next-secret");
    client
        .renew_source(change(&task, &next, false))
        .await
        .unwrap();
    wait_task(&client, &task.id, |view| {
        view.written_bytes > task.saved_bytes
    })
    .await;
    client.pause(task.id.clone()).await.unwrap();
    let row = store
        .client()
        .task_row(task.id.clone())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(row.source_locator, next);
    assert!(row.saved > task.saved_bytes);
    assert_eq!(
        client
            .renew_source(change(&task, &next, true))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidState
    );
    assert!(
        client
            .add(request(&server, &dir, "renew"))
            .await
            .unwrap()
            .duplicate
    );
    service.stop().await.unwrap();
    drop(service);
    store.close().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let mut service = TaskService::open(store.client()).unwrap();
    let client = service.client();
    let restored = &client.list().await.unwrap().tasks[0];
    assert!(restored.plain_http);
    assert_eq!(restored.saved_bytes, row.saved);
    assert!(!format!("{restored:?}").contains("next-secret"));
    server.control.body_gate.add_permits(1);
    client.resume(task.id.clone()).await.unwrap();
    wait_task(&client, &task.id, |view| view.state == "completed").await;
    assert_eq!(
        fs::read(dir.join(task.filename)).unwrap(),
        *server.control.data
    );
    service.stop().await.unwrap();
}

#[tokio::test]
async fn incompatible_replacements_keep_original_task_and_error() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, dir) = setup(temp.path());
    let client = service.client();
    let task = paused(&client, &server, &dir).await;
    for invalid in [
        "ftp://example.invalid/payload",
        "https://example.invalid/master.m3u8",
        "https://huggingface.co/owner/repo/resolve/main/file.bin",
    ] {
        let error = client
            .renew_source(change(&task, invalid, true))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidInput);
    }
    let short = server.url.replace("synthetic-secret", "shorter");
    for restart in [false, true] {
        let error = client
            .renew_source(change(&task, &short, restart))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::SourceSizeMismatch);
    }
    let other = format!("{}&object=other", server.url);
    let error = client
        .renew_source(change(&task, &other, false))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceChanged);
    assert_eq!(
        client.details(task.id.clone()).await.unwrap().task.error,
        task.error
    );
    let row = store
        .client()
        .task_row(task.id.clone())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(row.source_locator, server.url);
    assert_eq!(row.generation as u64, task.generation);
    assert_eq!(row.saved, task.saved_bytes);
    server.control.body_gate.add_permits(1);
    client.resume(task.id.clone()).await.unwrap();
    wait_task(&client, &task.id, |view| view.state == "completed").await;
    assert_eq!(
        fs::read(dir.join(task.filename)).unwrap(),
        *server.control.data
    );
    service.stop().await.unwrap();
}

#[tokio::test]
async fn changed_version_preserves_progress_until_explicit_restart() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, dir) = setup(temp.path());
    let client = service.client();
    let task = paused(&client, &server, &dir).await;
    let next = server.url.replace("synthetic-secret", "replacement");
    // 同路径换签名后，即使服务端复用了强 ETag，接续位置的字节不同也须拒绝。
    let reused_tag = client
        .renew_source(change(&task, &next, false))
        .await
        .unwrap_err();
    assert_eq!(reused_tag.code, ErrorCode::SourceChanged);
    server.control.version.store(2, Ordering::SeqCst);
    let error = client
        .renew_source(change(&task, &next, false))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceChanged);
    let row = store
        .client()
        .task_row(task.id.clone())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(row.source_locator, server.url);
    assert_eq!(row.generation as u64, task.generation);
    assert_eq!(row.saved, task.saved_bytes);
    server.control.body_gate.add_permits(1);
    client
        .renew_source(change(&task, &next, true))
        .await
        .unwrap();
    wait_task(&client, &task.id, |view| view.state == "completed").await;
    assert_eq!(
        fs::read(dir.join(task.filename)).unwrap(),
        vec![42; server.control.data.len()]
    );
    service.stop().await.unwrap();
}

#[tokio::test]
async fn pause_and_delete_cancel_pending_renewal() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, dir) = setup(temp.path());
    let client = service.client();
    let task = paused(&client, &server, &dir).await;
    server.control.hold_probe.store(true, Ordering::SeqCst);
    for remove in [false, true] {
        let before = server.control.requests.load(Ordering::SeqCst);
        let request = change(
            &task,
            &server.url.replace("synthetic-secret", "rotated"),
            false,
        );
        let other = client.clone();
        let pending = tokio::spawn(async move { other.renew_source(request).await });
        wait_task(&client, &task.id, |t| {
            t.operation == Some(Operation::Preparing)
                && server.control.requests.load(Ordering::SeqCst) > before
        })
        .await;
        if remove {
            let result = disposition::remove(&client, vec![task.id.clone()]).await;
            assert!(result.items[0].error.is_empty());
        } else {
            client.pause(task.id.clone()).await.unwrap();
            let row = store
                .client()
                .task_row(task.id.clone())
                .unwrap()
                .resolve()
                .await
                .unwrap();
            assert_eq!(row.source_locator, server.url);
            assert_eq!(row.saved, task.saved_bytes);
        }
        assert_eq!(
            pending.await.unwrap().unwrap_err().code,
            ErrorCode::Cancelled
        );
    }
    server.control.probe_gate.add_permits(1);
    assert!(client.list().await.unwrap().tasks.is_empty());
    assert_eq!(
        client
            .add(request(&server, &dir, "renew"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Deleted
    );
    service.stop().await.unwrap();
}
