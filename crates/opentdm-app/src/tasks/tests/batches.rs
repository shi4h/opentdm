use super::*;

/// Rust 真实服务序列化与前端共用同一份协议样本，仅替换随机任务 ID 和临时来源／目录。
#[tokio::test]
async fn real_batch_receipts_match_shared_frontend_contract() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/batch-wire.json"
    ))
    .unwrap();
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut input: BatchAddRequest = serde_json::from_value(fixture["addRequest"].clone()).unwrap();
    input.directory = directory.to_string_lossy().into_owned();
    input.items[0].url = server.url.clone();
    let mut added = client.add_batch(input).await.unwrap();
    let id = added.items[0].id.clone();
    assert!(!id.is_empty());
    added.items[0].id = "task-fixture".into();
    assert_eq!(serde_json::to_value(added).unwrap(), fixture["addResult"]);
    let mut input: BatchControlRequest =
        serde_json::from_value(fixture["controlRequest"].clone()).unwrap();
    input.ids[0] = id;
    let mut controlled = client.control_batch(input).await.unwrap();
    controlled.items[0].id = "task-fixture".into();
    assert_eq!(
        serde_json::to_value(controlled).unwrap(),
        fixture["controlResult"]
    );
    // 反序列化拒绝缺字段、额外字段及未知动作，不能把协议拼写错误变成静默缺省。
    for value in [
        serde_json::json!({"batchID":"batch-test","directory":"C:/test"}),
        serde_json::json!({"batchID":"batch-test","directory":"C:/test","items":[],"extra":true}),
    ] {
        assert!(serde_json::from_value::<BatchAddRequest>(value).is_err());
    }
    assert!(serde_json::from_value::<BatchControlRequest>(
        serde_json::json!({"action":"Delete","ids":["task-fixture"]})
    )
    .is_err());
    service.stop().await.unwrap();
}

/// 批量重试沿用失败任务身份；真正继续仍核验源版本，变化时逐项失败并保留所有暂停断点。
#[tokio::test]
async fn batch_retry_and_resume_share_single_task_source_rules() {
    let server = server(true).await;
    server.control.fail_data.store(true, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let added = client
        .add_batch(batch(&server, &directory, "retry", 5))
        .await
        .unwrap();
    for item in &added.items {
        wait_task(&client, &item.id, |task| task.state == "failed").await;
    }
    server.control.fail_data.store(false, Ordering::SeqCst);
    let retried = client
        .control_batch(selection(&added, ControlAction::Retry))
        .await
        .unwrap();
    assert!(retried.items.iter().all(|row| row.error.is_empty()));
    let snapshot = client.list().await.unwrap();
    for task in snapshot
        .tasks
        .iter()
        .filter(|task| task.operation != Some(Operation::Waiting))
    {
        wait_task(&client, &task.id, |task| task.written_bytes > 0).await;
    }
    let paused = client
        .control_batch(selection(&added, ControlAction::Pause))
        .await
        .unwrap();
    assert!(paused.items.iter().all(|row| row.error.is_empty()));
    let before = client.list().await.unwrap();
    server.control.version.store(2, Ordering::SeqCst);
    let changed = client
        .control_batch(selection(&added, ControlAction::Resume))
        .await
        .unwrap();
    assert!(changed
        .items
        .iter()
        .all(|row| row.error.contains("SourceChanged")));
    let after = client.list().await.unwrap();
    for (a, b) in before.tasks.iter().zip(&after.tasks) {
        assert_eq!(a.id, b.id);
        assert_eq!(a.saved_bytes, b.saved_bytes);
        assert_eq!(b.state, "paused");
    }
    service.stop().await.unwrap();
}

/// 批次使用固定可重放的身份，每项只有 64 KiB 合成内容，目标互不覆盖。
pub(super) fn batch(
    server: &Server,
    directory: &Path,
    prefix: &str,
    count: usize,
) -> BatchAddRequest {
    BatchAddRequest {
        batch_id: format!("batch-{prefix}"),
        directory: directory.to_string_lossy().into_owned(),
        connections: Some(1),
        items: (0..count)
            .map(|index| BatchItem {
                key: format!("item-{prefix}-{index:03}"),
                url: server.url.clone(),
                filename: Some(format!("{prefix}-{index}.bin")),
                directory: None,
                connections: None,
            })
            .collect(),
    }
}
/// 固定选择只从本次新增回执产生，不读取随后变化的列表或焦点。
pub(super) fn selection(added: &BatchAddResult, action: ControlAction) -> BatchControlRequest {
    BatchControlRequest {
        action,
        ids: added
            .items
            .iter()
            .filter(|item| !item.id.is_empty())
            .map(|item| item.id.clone())
            .collect(),
    }
}
/// 以应用层可观测准备数等待门闩，不靠长时间睡眠猜测网络是否已经启动。
async fn wait_preparations(client: &TaskClient, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while client.resources().await.unwrap().preparing != count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

/// 信封失败没有任何任务或网络副作用；单链接及覆盖项错误只拒绝对应条目。
#[tokio::test]
async fn batch_envelopes_and_item_limits_are_distinct() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let original = batch(&server, &directory, "limits", 2);
    let mut duplicate = original.clone();
    duplicate.items[1].key = duplicate.items[0].key.clone();
    let mut too_large = original.clone();
    too_large.items[0].url = "文".repeat(90000);
    let mut invalid_default = original.clone();
    invalid_default.connections = Some(0);
    for input in [
        duplicate,
        too_large,
        invalid_default,
        batch(&server, &directory, "overflow", 101),
        batch(&server, &directory, "empty", 0),
    ] {
        let result = client.add_batch(input).await.unwrap();
        assert!(!result.error.is_empty());
        assert!(result.items.is_empty());
    }
    assert_eq!(server.control.requests.load(Ordering::SeqCst), 0);
    let mut items = batch(&server, &directory, "item-limits", 4);
    items.items[0].url = format!("http://localhost/{}", "x".repeat(8192));
    items.items[1].connections = Some(33);
    items.items[2].url.clear();
    let result = client.add_batch(items).await.unwrap();
    assert_eq!((result.accepted, result.rejected), (1, 3));
    assert_eq!(
        result
            .items
            .iter()
            .map(|row| row.field.as_str())
            .collect::<Vec<_>>(),
        ["url", "connections", "url", ""]
    );
    let mut hundred = batch(&server, &directory, "hundred", 100);
    for item in &mut hundred.items {
        item.url = "invalid".into();
    }
    let result = client.add_batch(hundred).await.unwrap();
    assert!(result.error.is_empty());
    assert_eq!(result.rejected, 100);
    service.stop().await.unwrap();
}

/// 部分失败不回滚接收，修正与子集重试保留 key，重开真实数据库后也能离线确认原任务。
#[tokio::test]
async fn partial_batches_correct_and_replay_durable_identities() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    fs::write(directory.join("occupied.bin"), b"owned-by-user").unwrap();
    let mut input = batch(&server, &directory, "partial", 5);
    input.items[1].url = "invalid".into();
    input.items[2].filename = input.items[0].filename.clone();
    input.items[3].filename = Some("occupied.bin".into());
    let result = client.add_batch(input.clone()).await.unwrap();
    assert_eq!((result.accepted, result.rejected), (2, 3));
    assert!(result.items[3].error.contains("TargetConflict"));
    assert_eq!(
        fs::read(directory.join("occupied.bin")).unwrap(),
        b"owned-by-user"
    );
    assert!(!serde_json::to_string(&result)
        .unwrap()
        .contains("synthetic-secret"));
    for (index, row) in result.items.iter().enumerate() {
        assert_eq!(row.index, index);
        assert_eq!(row.key, input.items[index].key);
    }
    let mut correction = input.clone();
    correction.items = vec![input.items[1].clone()];
    correction.items[0].url = server.url.clone();
    let corrected = client.add_batch(correction).await.unwrap();
    assert_eq!(corrected.accepted, 1);
    assert_eq!(corrected.items[0].index, 0);
    assert_eq!(corrected.items[0].key, input.items[1].key);
    // 已接收身份不能用“修正”替换内容；未接收条目没有持久占位，可以修正后正常创建。
    let accepted_index = result
        .items
        .iter()
        .position(|row| !row.id.is_empty())
        .unwrap();
    let mut changed = input.clone();
    changed.items = vec![input.items[accepted_index].clone()];
    changed.items[0].connections = Some(2);
    assert!(client.add_batch(changed).await.unwrap().items[0]
        .error
        .contains("IdentityConflict"));
    service.stop().await.unwrap();
    drop(service);
    store.close().unwrap();
    let before = server.control.requests.load(Ordering::SeqCst);
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let mut service = TaskService::open(store.client()).unwrap();
    input.items = input
        .items
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !result.items[*index].id.is_empty())
        .map(|(_, item)| item)
        .collect();
    let replay = service.client().add_batch(input).await.unwrap();
    assert_eq!(
        replay.items.iter().map(|row| &row.id).collect::<Vec<_>>(),
        result
            .items
            .iter()
            .filter(|row| !row.id.is_empty())
            .map(|row| &row.id)
            .collect::<Vec<_>>()
    );
    assert_eq!(server.control.requests.load(Ordering::SeqCst), before);
    assert_eq!(service.client().list().await.unwrap().tasks.len(), 3);
    service.stop().await.unwrap();
}

/// 同一在途快照共用准备；丢失调用 future 不取消整批，其后重放只确认原来的任务。
#[tokio::test]
async fn lost_and_concurrent_batch_replies_do_not_duplicate_work() {
    let server = server(true).await;
    server.control.hold_probe.store(true, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let input = batch(&server, &directory, "concurrent", 9);
    let request = input.clone();
    let caller = client.clone();
    let first = tokio::spawn(async move { caller.add_batch(request).await });
    wait_preparations(&client, 4).await;
    first.abort();
    let _ = first.await;
    let mut replays = JoinSet::new();
    for _ in 0..6 {
        let request = input.clone();
        let caller = client.clone();
        replays.spawn(async move { caller.add_batch(request).await.unwrap() });
    }
    assert_eq!(client.resources().await.unwrap().preparing, 4);
    server.control.hold_probe.store(false, Ordering::SeqCst);
    server.control.probe_gate.add_permits(4);
    let mut expected = None;
    while let Some(result) = replays.join_next().await {
        let result = result.unwrap();
        assert_eq!(result.accepted, 9);
        let ids: Vec<_> = result.items.into_iter().map(|row| row.id).collect();
        if let Some(expected) = &expected {
            assert_eq!(&ids, expected);
        } else {
            expected = Some(ids);
        }
    }
    assert_eq!(client.list().await.unwrap().tasks.len(), 9);
    service.stop().await.unwrap();
}

/// 混合整组暂停先保护排队项；释放活动槽后仅未选择项能补位，成功回执对应真实可重开的文件。
#[tokio::test]
async fn group_pause_prevents_selected_queue_replacement() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let added = client
        .add_batch(batch(&server, &directory, "pause", 8))
        .await
        .unwrap();
    let snapshot = client.list().await.unwrap();
    let queued: Vec<_> = snapshot
        .tasks
        .iter()
        .filter(|task| task.state == "queued" && task.operation == Some(Operation::Waiting))
        .map(|task| task.id.clone())
        .collect();
    assert!(queued.len() >= 5);
    let unselected = queued.last().unwrap().clone();
    let mut request = selection(&added, ControlAction::Pause);
    request.ids.retain(|id| id != &unselected);
    request.ids.push("missing-task".into());
    let result = client.control_batch(request.clone()).await.unwrap();
    assert!(result.error.is_empty());
    assert_eq!(result.items.len(), request.ids.len());
    assert!(result.items.last().unwrap().error.contains("NotFound"));
    for item in &result.items[..result.items.len() - 1] {
        assert!(item.error.is_empty(), "{}", item.error);
        let task = client.details(item.id.clone()).await.unwrap().task;
        assert_eq!(task.state, "paused");
        assert_eq!(task.saved_bytes, task.written_bytes);
        let row = store
            .client()
            .task_row(item.id.clone())
            .unwrap()
            .resolve()
            .await
            .unwrap();
        let runtime = row.runtime.unwrap();
        if queued.contains(&item.id) {
            assert!(runtime.work.is_none());
            assert_eq!(runtime.phase, "registered");
        } else if let Some(record) = runtime.work {
            TargetDirectory::open(&directory)
                .unwrap()
                .reopen_work(record)
                .unwrap();
        }
    }
    wait_task(&client, &unselected, |task| task.written_bytes > 0).await;
    let repeated = client.control_batch(request).await.unwrap();
    assert!(repeated.items[0].error.contains("InvalidState"));
    service.stop().await.unwrap();
}

/// 运行和排队的提交故障分别保持错误；重试整组保存不能触发重新联网或偷偷启动被选排队项。
#[tokio::test]
async fn group_pause_save_failure_is_not_success() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let added = client
        .add_batch(batch(&server, &directory, "save-failure", 6))
        .await
        .unwrap();
    let request = selection(&added, ControlAction::Pause);
    for task in client
        .list()
        .await
        .unwrap()
        .tasks
        .into_iter()
        .filter(|task| task.operation != Some(Operation::Waiting))
    {
        wait_task(&client, &task.id, |task| task.written_bytes > 0).await;
    }
    store
        .client()
        .reject_test_states(true)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let active = client
        .list()
        .await
        .unwrap()
        .tasks
        .into_iter()
        .find(|task| task.state == "downloading")
        .unwrap()
        .id;
    // 单项与重复整批同时暂停同一轮；三者必须共享保存失败事实，不能重复创建写者或伪报成功。
    let (single, failed, repeated) = tokio::join!(
        client.pause(active),
        client.control_batch(request.clone()),
        client.control_batch(request.clone())
    );
    assert_eq!(single.unwrap_err().code, ErrorCode::SaveFailed);
    let failed = failed.unwrap();
    assert!(repeated
        .unwrap()
        .items
        .iter()
        .all(|row| row.error.contains("SaveFailed")));
    assert!(failed
        .items
        .iter()
        .all(|row| row.error.contains("SaveFailed")));
    assert_eq!(client.resources().await.unwrap().queued, 0);
    assert_eq!(client.resources().await.unwrap().pending_save, 3);
    let before = server.control.requests.load(Ordering::SeqCst);
    store
        .client()
        .reject_test_states(false)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    let saved = client.control_batch(request).await.unwrap();
    assert!(saved.items.iter().all(|row| row.error.is_empty()));
    assert_eq!(server.control.requests.load(Ordering::SeqCst), before);
    assert!(client
        .list()
        .await
        .unwrap()
        .tasks
        .iter()
        .all(|task| task.state == "paused"));
    service.stop().await.unwrap();
}

/// 后排恢复项也提前预约，单项及重复批次不能抢占；暂停等待项和退出均纳入同一操作责任。
#[tokio::test]
async fn batch_recovery_reserves_waiting_targets_and_stop_drains_work() {
    let server = server(true).await;
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let added = client
        .add_batch(batch(&server, &directory, "recover", 12))
        .await
        .unwrap();
    assert!(client
        .control_batch(selection(&added, ControlAction::Pause))
        .await
        .unwrap()
        .items
        .iter()
        .all(|row| row.error.is_empty()));
    server.control.hold_probe.store(true, Ordering::SeqCst);
    let before = server.control.requests.load(Ordering::SeqCst);
    let input = selection(&added, ControlAction::Resume);
    let caller = client.clone();
    let first = tokio::spawn(async move { caller.control_batch(input).await.unwrap() });
    wait_preparations(&client, 4).await;
    let last = added.items.last().unwrap().id.clone();
    assert_eq!(
        client.resume(last.clone()).await.unwrap_err().code,
        ErrorCode::InvalidState
    );
    let repeated = client
        .control_batch(selection(&added, ControlAction::Resume))
        .await
        .unwrap();
    assert!(repeated
        .items
        .iter()
        .all(|row| row.error.contains("InvalidState")));
    // 前四路探测仍被门闩阻塞时，后排等待项也能立即取消；不能被前排网络绑住。
    tokio::time::timeout(Duration::from_secs(3), client.pause(last.clone()))
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), service.stop())
        .await
        .unwrap()
        .unwrap();
    let result = first.await.unwrap();
    assert!(result
        .items
        .iter()
        .all(|row| row.error.contains("Cancelled")));
    assert!(server.control.requests.load(Ordering::SeqCst) <= before + 4);
    for item in added.items {
        assert_eq!(
            store
                .client()
                .task_row(item.id)
                .unwrap()
                .resolve()
                .await
                .unwrap()
                .state,
            "paused"
        );
    }
}

/// 每类最多四批，普通列表与预留退出仍可用；取消准备不产生半接收任务或脱离服务的网络工作。
#[tokio::test]
async fn distinct_batches_are_bounded_and_exit_cancels_pending_adds() {
    let server = server(true).await;
    server.control.hold_probe.store(true, Ordering::SeqCst);
    let temp = tempfile::tempdir().unwrap();
    let (store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut pending = JoinSet::new();
    for index in 0..4 {
        let input = batch(&server, &directory, &format!("bounded{index}"), 10);
        let caller = client.clone();
        pending.spawn(async move { caller.add_batch(input).await.unwrap() });
    }
    wait_preparations(&client, 4).await;
    // FIFO 命令边界保证前四批均已登记后才发第五批，不依赖准备完成顺序。
    client.list().await.unwrap();
    let fifth = client
        .add_batch(batch(&server, &directory, "fifth", 1))
        .await
        .unwrap();
    assert!(fifth.error.contains("Busy"));
    tokio::time::timeout(Duration::from_secs(5), service.stop())
        .await
        .unwrap()
        .unwrap();
    while let Some(result) = pending.join_next().await {
        let result = result.unwrap();
        assert_eq!(result.rejected, 10);
        assert_eq!(result.accepted, 0);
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

/// 一万条只是小型元数据及固定回执，不下载大文件；同一事务批量保存且不改变集合外的状态。
#[tokio::test]
async fn ten_thousand_controls_preserve_selection_and_capacity() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data-v2");
    MetadataStore::open(data.clone()).unwrap().close().unwrap();
    let db = rusqlite::Connection::open(data.join("metadata.sqlite3")).unwrap();
    db.execute_batch("BEGIN; WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO tasks(id,source_identity,source_locator,target_path,connections,state) SELECT printf('batch_%05d',x),zeroblob(32),'test','test',8,'paused' FROM n; COMMIT;").unwrap();
    drop(db);
    let store = MetadataStore::open(data).unwrap();
    let mut service = TaskService::open(store.client()).unwrap();
    let client = service.client();
    let ids: Vec<_> = (1..=10000).map(|n| format!("batch_{n:05}")).collect();
    let result = client
        .control_batch(BatchControlRequest {
            action: ControlAction::Pause,
            ids: ids.clone(),
        })
        .await
        .unwrap();
    assert!(result.error.is_empty());
    assert_eq!(result.items.len(), 10000);
    assert!(result
        .items
        .iter()
        .all(|row| row.error.contains("InvalidState")));
    let mut too_many = ids.clone();
    too_many.push("extra".into());
    let mut duplicate = ids.clone();
    duplicate[1] = duplicate[0].clone();
    for ids in [too_many, duplicate] {
        assert!(!client
            .control_batch(BatchControlRequest {
                action: ControlAction::Pause,
                ids
            })
            .await
            .unwrap()
            .error
            .is_empty());
    }
    assert_eq!(client.list().await.unwrap().tasks.len(), 10000);
    service.stop().await.unwrap();
    drop(service);
    // 独立存储事务覆盖完整排队集合的真实写入，重开服务仍不自动联网。
    let db = rusqlite::Connection::open(temp.path().join("data-v2/metadata.sqlite3")).unwrap();
    db.execute("UPDATE tasks SET state='queued'", []).unwrap();
    drop(db);
    let saved = store
        .client()
        .pause_selected_queued(ids)
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(saved.len(), 10000);
    assert!(saved.iter().all(|(_, generation)| *generation > 0));
    store.close().unwrap();
}
