use super::*;

/// 经真实批量接口删除一个固定集合，保留逐项结果以测试部分失败和重复确认。
pub(super) async fn remove(client: &TaskClient, ids: Vec<String>) -> BatchControlResult {
    client
        .control_batch(BatchControlRequest {
            action: ControlAction::Remove,
            ids,
        })
        .await
        .unwrap()
}

/// 子进程独立完成 HTTP 下载，测试钩子在指定事务边界退出，操作系统负责释放锁。
#[tokio::test]
#[ignore = "由发布恢复父测试在临时目录运行"]
async fn publish_child() {
    let path = PathBuf::from(std::env::var_os("OPENTDM_TEST_PUBLISH_ROOT").unwrap());
    let server = server(false).await;
    let (_store, service, dir) = setup(&path);
    let client = service.client();
    let id = client
        .add(request(&server, &dir, "crash"))
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |t| t.state == "completed").await;
    panic!("未触发发布边界");
}

/// 用真实进程退出分别验证意图、改名、完成提交，并验证同大小替换与同对象改写均被拒绝。
#[tokio::test]
async fn publication_process_boundaries_and_tamper() {
    for (stage, tamper) in [
        ("intent", 0),
        ("rename", 0),
        ("completed", 0),
        ("rename", 1),
        ("rename", 2),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tasks::tests::disposition::publish_child",
                "--ignored",
            ])
            .env("OPENTDM_TEST_PUBLISH_ROOT", temp.path())
            .env("OPENTDM_TEST_PUBLICATION_BOUNDARY", stage)
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(81));
        let path = temp.path().join("downloads/crash.bin");
        assert_eq!(path.exists(), stage != "intent");
        if tamper == 1 {
            fs::rename(&path, path.with_extension("original")).unwrap();
        }
        if tamper != 0 {
            fs::write(&path, vec![11u8; 65536]).unwrap();
        }
        // 子进程 HTTP 来源已退出，恢复只允许依赖原数据根和真实文件事实。
        let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
        let mut service = TaskService::open(store.client()).unwrap();
        let client = service.client();
        let id = client.list().await.unwrap().tasks[0].id.clone();
        let task = wait_task(&client, &id, |t| {
            t.state == "completed" || t.error.is_some()
        })
        .await;
        if tamper == 0 {
            assert_eq!(task.state, "completed");
            assert_eq!(
                fs::read(&path).unwrap(),
                (0..65536).map(|n| (n % 251) as u8).collect::<Vec<_>>()
            );
            // 即使用户把最终文件改回原工作名，已发布任务的删除也只能释放元数据。
            let runtime = store
                .client()
                .task_row(id.clone())
                .unwrap()
                .resolve()
                .await
                .unwrap()
                .runtime
                .unwrap();
            let moved = path.with_file_name(runtime.work.unwrap().work_name);
            fs::rename(&path, &moved).unwrap();
            assert!(remove(&client, vec![id]).await.items[0].error.is_empty());
            assert_eq!(fs::metadata(moved).unwrap().len(), 65536);
        } else {
            assert_eq!(task.state, "finalizing");
            assert_eq!(fs::read(path).unwrap(), vec![11; 65536]);
        }
        service.stop().await.unwrap();
    }
}

/// 删除覆盖队列、活动、暂停和失败任务；旧提交和迟到检查点都不能复活任务。
#[tokio::test]
async fn removing_all_live_states_keeps_final_paths() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, dir) = setup(temp.path());
    let client = service.client();
    let mut ids = Vec::new();
    server.control.fail_data.store(true, Ordering::SeqCst);
    let failed = client
        .add(request(&server, &dir, "failed"))
        .await
        .unwrap()
        .id;
    wait_task(&client, &failed, |t| t.state == "failed").await;
    ids.push(failed);
    server.control.fail_data.store(false, Ordering::SeqCst);
    for i in 0..6 {
        ids.push(
            client
                .add(request(&server, &dir, &format!("remove{i}")))
                .await
                .unwrap()
                .id,
        );
    }
    client.pause(ids[1].clone()).await.unwrap();
    wait_task(&client, &ids[2], |t| t.written_bytes > 0).await;
    fs::write(dir.join("remove1.bin"), b"user").unwrap();
    let result = remove(&client, ids.clone()).await;
    assert!(
        result.items.iter().all(|row| row.error.is_empty()),
        "{result:?}"
    );
    assert!(client.list().await.unwrap().tasks.is_empty());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(fs::read(dir.join("remove1.bin")).unwrap(), b"user");
    assert!(remove(&client, ids)
        .await
        .items
        .iter()
        .all(|row| row.error.is_empty()));
    assert_eq!(
        client
            .add(request(&server, &dir, "remove1"))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Deleted
    );
    service.stop().await.unwrap();
}

/// 文件被占用时保留删除意图；文件清理后回执提交失败仍能在下一次删除中确认缺失并释放名额。
#[tokio::test]
async fn removal_restart_and_receipt_failure() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, dir) = setup(temp.path());
    let client = service.client();
    let id = client
        .add(request(&server, &dir, "locked"))
        .await
        .unwrap()
        .id;
    wait_task(&client, &id, |t| t.written_bytes > 0).await;
    client.pause(id.clone()).await.unwrap();
    let row = store
        .client()
        .task_row(id.clone())
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let record = row.runtime.unwrap().work.unwrap();
    let partial = dir.join(&record.work_name);
    let pinned = TargetDirectory::open(&dir)
        .unwrap()
        .reopen_work(record)
        .unwrap();
    assert!(!remove(&client, vec![id.clone()]).await.items[0]
        .error
        .is_empty());
    service.stop().await.unwrap();
    drop(pinned);
    store.close().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let mut service = TaskService::open(store.client()).unwrap();
    let client = service.client();
    assert_eq!(
        client.details(id.clone()).await.unwrap().task.state,
        "removing"
    );
    assert!(partial.exists());
    let db = rusqlite::Connection::open(temp.path().join("data-v2/metadata.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_receipt BEFORE INSERT ON deletion_receipts BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert!(!remove(&client, vec![id.clone()]).await.items[0]
        .error
        .is_empty());
    assert!(!partial.exists());
    assert_eq!(client.list().await.unwrap().tasks.len(), 1);
    db.execute_batch("DROP TRIGGER fail_receipt").unwrap();
    drop(db);
    assert!(remove(&client, vec![id]).await.items[0].error.is_empty());
    service.stop().await.unwrap();
}

/// 拒绝关闭继续下载；保存失败及来源责任未释放都保留实例锁，再确认后可正常释放。
#[tokio::test]
async fn shutdown_owns_source_work_and_lock() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("data-v2");
    let mut app = Application::open(root.clone()).unwrap();
    let client = app.client();
    let id = client
        .add(request(&server, temp.path(), "exit"))
        .await
        .unwrap()
        .id;
    assert!(!app.shutdown(false, Duration::from_secs(1)).await.unwrap());
    wait_task(&client, &id, |t| t.written_bytes > 0).await;
    let refresh = app.source_work().unwrap();
    let db = rusqlite::Connection::open(root.join("metadata.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_pause BEFORE UPDATE OF state ON tasks BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert_eq!(
        app.shutdown(true, Duration::from_secs(3))
            .await
            .unwrap_err()
            .code,
        ErrorCode::SaveFailed
    );
    assert!(MetadataStore::open(root.clone()).is_err());
    assert!(refresh.cancellation.is_cancelled());
    db.execute_batch("DROP TRIGGER fail_pause").unwrap();
    drop(db);
    assert_eq!(
        app.shutdown(true, Duration::from_millis(100))
            .await
            .unwrap_err()
            .code,
        ErrorCode::StillStopping
    );
    assert!(MetadataStore::open(root.clone()).is_err());
    drop(refresh);
    assert!(app.shutdown(true, Duration::from_secs(3)).await.unwrap());
    let store = MetadataStore::open(root).unwrap();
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

/// 改名已成功、完成事务仍挂起时发出真实删除，删除必须等待并保留同一个最终文件。
#[tokio::test]
async fn deletion_waits_between_rename_and_commit() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, dir) = setup(temp.path());
    let client = service.client();
    let id = client.add(request(&server, &dir, "race")).await.unwrap().id;
    let (entered, seen) = std::sync::mpsc::sync_channel(1);
    let (release, gate) = std::sync::mpsc::sync_channel(1);
    *super::super::disposition::RENAME_GATE.lock().unwrap() = Some((id.clone(), entered, gate));
    server.control.body_gate.add_permits(32);
    tokio::task::spawn_blocking(move || seen.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    let deletion = remove(&client, vec![id.clone()]);
    tokio::pin!(deletion);
    // 首次轮询将删除命令送入 FIFO，再读取详情以确认 actor 已接收而最终提交仍然阻塞。
    tokio::select! {biased; _=&mut deletion=>panic!("过早确认删除"),_=tokio::task::yield_now()=>{}}
    assert_eq!(client.details(id).await.unwrap().task.state, "finalizing");
    release.send(()).unwrap();
    assert!(deletion.await.items[0].error.is_empty());
    assert_eq!(
        fs::read(dir.join("race.bin")).unwrap(),
        *server.control.data
    );
    service.stop().await.unwrap();
}
