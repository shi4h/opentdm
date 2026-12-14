use super::*;
use sha2::{Digest, Sha256};

/// 在独立 NTFS 目录和当前 Windows 用户下执行整个 DPAPI 生命周期，移动空间后仍能读取。
#[tokio::test]
async fn hf_vault_replace_move_isolate_and_clear() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("data-v2");
    let mut app = Application::open(root.clone()).unwrap();
    assert!(!app.hf_token_status().await.unwrap());
    app.save_hf_token("hf_first_fixture".into()).await.unwrap();
    app.save_hf_token("hf_second_fixture".into()).await.unwrap();
    assert_eq!(
        app.save_hf_token("hf_bad\nheader".into())
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidInput
    );
    let cipher = fs::read(root.join("hf-token-v2.dpapi")).unwrap();
    assert!(!cipher.windows(8).any(|window| window == b"hf_secon"));
    assert!(app.hf_token_status().await.unwrap());
    app.shutdown(true, Duration::from_secs(3)).await.unwrap();
    // 移动整套测试空间验证熵的稳定性；只复制密文则必须拒绝跨空间读取。
    fs::create_dir(temp.path().join("moved")).unwrap();
    let moved = temp.path().join("moved/data-v2");
    fs::rename(root, &moved).unwrap();
    let store = MetadataStore::open(moved).unwrap();
    assert_eq!(
        store
            .client()
            .hf_token()
            .unwrap()
            .resolve()
            .await
            .unwrap()
            .as_deref(),
        Some("hf_second_fixture")
    );
    let other = temp.path().join("other/data-v2");
    let mut app = Application::open(other.clone()).unwrap();
    let path = other.join("hf-token-v2.dpapi");
    fs::write(&path, &cipher).unwrap();
    assert_eq!(
        app.hf_token_status().await.unwrap_err().code,
        ErrorCode::CredentialUnavailable
    );
    assert_eq!(fs::read(&path).unwrap(), cipher);
    fs::write(&path, b"broken").unwrap();
    assert_eq!(
        app.hf_token_status().await.unwrap_err().code,
        ErrorCode::CredentialUnavailable
    );
    app.clear_hf_token().await.unwrap();
    app.clear_hf_token().await.unwrap();
    assert!(!app.hf_token_status().await.unwrap());
    app.shutdown(true, Duration::from_secs(3)).await.unwrap();
}
/// 使用合成 Token 的 Hub 提供 API 与固定提交跳转；重用普通下载夹具作为真实 CDN。
async fn model_hub(cdn: String, size: usize, oid: String) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let worker = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0; 2048];
            while !req.ends_with(b"\r\n\r\n") {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let req = String::from_utf8(req).unwrap();
            let commit = "1".repeat(40);
            // 每次 Hub 请求都须读取 V2 凭据。只有模型 API 有权声明 LFS 内容摘要。
            let response = if !req
                .lines()
                .any(|line| line.eq_ignore_ascii_case("authorization: Bearer hf_local_fixture"))
            {
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            } else if req.starts_with("GET /api/models/owner/m/revision/") {
                let json=serde_json::json!({"sha":commit,"siblings":[{"rfilename":"file.bin","lfs":{"size":size,"sha256":oid}}]}).to_string();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                )
            } else {
                assert!(req.starts_with(&format!(
                    "GET /owner/m/resolve/{commit}/file.bin?download=true "
                )));
                format!("HTTP/1.1 302 Found\r\nLocation: {cdn}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            };
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (port, worker)
}
/// 同一批次接收普通和 HF 来源，验证共享活动额度、整组保存、重开和发布后删除。
#[tokio::test]
async fn hf_and_http_batch_release_acceptance() {
    let temp = tempfile::tempdir().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let cdn = server(true).await;
    let bytes = cdn.control.data.as_slice();
    let (port, hub) = model_hub(
        cdn.url.clone(),
        bytes.len(),
        format!("{:x}", Sha256::digest(bytes)),
    )
    .await;
    // 只有测试引擎把 Hub 指向回环；凭据仍经真实 V2 存储和读取。
    store
        .client()
        .save_hf_token("hf_local_fixture".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let open = || {
        let quota = RequestLimiter::default();
        let engine = HttpEngine::new(quota.clone())
            .unwrap()
            .with_loopback_hub(port);
        TaskService::open_with_engine(store.client(), quota, engine).unwrap()
    };
    let mut service = open();
    let client = service.client();
    let mut input = batches::batch(&cdn, temp.path(), "mixed", 2);
    input.items[1].url = "https://huggingface.co/owner/m/resolve/main/file.bin".into();
    let added = client.add_batch(input).await.unwrap();
    assert_eq!(added.accepted, 2, "{added:?}");
    // 两个单路任务均已写入且被正文门闩阻挡，此时可直接核对共享活动额度。
    for item in &added.items {
        wait_task(&client, &item.id, |t| t.written_bytes > 0).await;
    }
    assert_eq!(client.resources().await.unwrap().http.active, 2);
    let paused = client
        .control_batch(batches::selection(&added, ControlAction::Pause))
        .await
        .unwrap();
    assert!(paused.items.iter().all(|row| row.error.is_empty()));
    service.stop().await.unwrap();
    // 再次打开同一元数据空间，确认两项均有断点，手动继续后核对两个最终文件。
    let mut service = open();
    let client = service.client();
    for item in &added.items {
        wait_task(&client, &item.id, |t| {
            t.state == "paused" && t.saved_bytes > 0
        })
        .await;
    }
    assert_eq!(client.resources().await.unwrap().http.active, 0);
    cdn.control.body_gate.add_permits(64);
    let resumed = client
        .control_batch(batches::selection(&added, ControlAction::Resume))
        .await
        .unwrap();
    assert!(resumed.items.iter().all(|row| row.error.is_empty()));
    for item in &added.items {
        wait_task(&client, &item.id, |t| t.state == "completed").await;
    }
    // 已发布文件归用户所有，删除两条记录后逐字节复核，退出须能排空服务。
    let removed = client
        .control_batch(batches::selection(&added, ControlAction::Remove))
        .await
        .unwrap();
    assert!(removed.items.iter().all(|row| row.error.is_empty()));
    assert!(client.list().await.unwrap().tasks.is_empty());
    for name in ["mixed-0.bin", "mixed-1.bin"] {
        assert_eq!(fs::read(temp.path().join(name)).unwrap(), bytes);
    }
    service.stop().await.unwrap();
    hub.abort();
}

/// 从应用新增入口传输到真实 NTFS 发布；错误 LFS 摘要保留工作文件，重启后再次校验。
#[tokio::test]
async fn hf_task_publishes_only_verified_bytes() {
    for correct in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
        let cdn = payload_server(false, crate::media::wave(65536)).await;
        let bytes = &cdn.control.data;
        let oid = if correct {
            format!("{:x}", Sha256::digest(bytes.as_slice()))
        } else {
            "0".repeat(64)
        };
        let (port, worker) = model_hub(cdn.url.clone(), bytes.len(), oid).await;
        let open = || {
            let quota = RequestLimiter::default();
            let engine = HttpEngine::new(quota.clone())
                .unwrap()
                .with_loopback_hub(port);
            TaskService::open_with_engine(store.client(), quota, engine).unwrap()
        };
        let mut service = open();
        let client = service.client();
        let input = || AddRequest {
            submission: "hf-file".into(),
            url: "https://huggingface.co/owner/m/blob/main/file.bin".into(),
            directory: temp.path().to_owned(),
            filename: None,
            connections: Some(4),
        };
        assert_eq!(
            client.add(input()).await.unwrap_err().code,
            ErrorCode::TokenRequired
        );
        store
            .client()
            .save_hf_token("hf_local_fixture".into())
            .unwrap()
            .resolve()
            .await
            .unwrap();
        assert!(client.list().await.unwrap().tasks.is_empty());
        let id = client.add(input()).await.unwrap().id;
        let final_path = temp.path().join("file.bin");
        if correct {
            let done = wait_task(&client, &id, |v| v.state == "completed").await;
            media::verify(&store, &done, bytes).await;
            assert_eq!(fs::read(&final_path).unwrap(), bytes.as_slice());
        } else {
            wait_task(&client, &id, |v| v.error == Some(ErrorCode::HashMismatch)).await;
            assert!(!final_path.exists());
            let row = store
                .client()
                .task_row(id.clone())
                .unwrap()
                .resolve()
                .await
                .unwrap();
            assert_eq!(row.state, "finalizing");
            let retained = fs::read_dir(temp.path())
                .unwrap()
                .flatten()
                .find(|e| e.file_name().to_string_lossy().ends_with(".partial"))
                .unwrap();
            assert_eq!(fs::read(retained.path()).unwrap(), bytes.as_slice());
            // 即使重启后自动协调发布，也必须重新校验可信摘要，不能放行损坏内容。
            service.stop().await.unwrap();
            service = open();
            wait_task(&service.client(), &id, |v| {
                v.error == Some(ErrorCode::HashMismatch)
            })
            .await;
            assert!(!final_path.exists());
        }
        let row = store
            .client()
            .task_row(id)
            .unwrap()
            .resolve()
            .await
            .unwrap();
        assert!(row.source_locator.starts_with("hf-v1:"));
        for secret in ["signature", "synthetic-secret", "hf_local_fixture"] {
            assert!(!row.source_locator.contains(secret));
            assert!(!format!("{:?}", service.client().list().await.unwrap()).contains(secret));
        }
        service.stop().await.unwrap();
        worker.abort();
    }
}

/// 用户暂停或关闭应用须释放正在等待的 HF 正文；重启后继续固定任务并在替换凭据后手动恢复。
#[tokio::test]
async fn hf_pause_shutdown_and_resume_with_replaced_credential() {
    let temp = tempfile::tempdir().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let cdn = server(true).await;
    let data = &cdn.control.data;
    let (port, worker) = model_hub(
        cdn.url.clone(),
        data.len(),
        format!("{:x}", Sha256::digest(data.as_slice())),
    )
    .await;
    let open = || {
        let quota = RequestLimiter::default();
        let engine = HttpEngine::new(quota.clone())
            .unwrap()
            .with_loopback_hub(port);
        TaskService::open_with_engine(store.client(), quota, engine).unwrap()
    };
    let meta = store.client();
    meta.save_hf_token("hf_local_fixture".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let mut service = open();
    let client = service.client();
    let id = client
        .add(AddRequest {
            submission: "hf-resume".into(),
            url: "https://huggingface.co/owner/m/resolve/main/file.bin".into(),
            directory: temp.path().into(),
            filename: None,
            connections: Some(4),
        })
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |t| t.written_bytes > 0).await;
    client.pause(id.clone()).await.unwrap();
    let paused = wait_task(&client, &id, |t| t.state == "paused").await;
    assert!(paused.saved_bytes > 0);
    assert_eq!(client.resources().await.unwrap().http.active, 0);
    client.resume(id.clone()).await.unwrap();
    wait_task(&client, &id, |t| {
        t.state == "downloading" && t.written_bytes > paused.saved_bytes
    })
    .await;
    // 停止发生在真实下载活动中，确认后才允许新服务取得同一调度资格。
    tokio::time::timeout(Duration::from_secs(3), service.stop())
        .await
        .unwrap()
        .unwrap();
    let mut service = open();
    let client = service.client();
    let restored = wait_task(&client, &id, |t| t.state == "paused").await;
    assert!(restored.saved_bytes >= paused.saved_bytes);
    meta.save_hf_token("hf_rejected".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    // 手动继续会重新验证权限；替换凭据本身不能启动处于失败或暂停状态的任务。
    let outcome = client.resume(id.clone()).await;
    let state = wait_task(&client, &id, |t| t.error == Some(ErrorCode::InvalidToken)).await;
    if let Err(err) = outcome {
        assert_eq!(err.code, ErrorCode::InvalidToken);
    }
    meta.save_hf_token("hf_local_fixture".into())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(client.list().await.unwrap().tasks[0].state, state.state);
    cdn.control.body_gate.add_permits(64);
    if state.state == "failed" {
        client.retry(id.clone()).await.unwrap();
    } else {
        client.resume(id.clone()).await.unwrap();
    }
    wait_task(&client, &id, |t| t.state == "completed").await;
    assert_eq!(
        fs::read(temp.path().join("file.bin")).unwrap(),
        data.as_slice()
    );
    service.stop().await.unwrap();
    worker.abort();
}
