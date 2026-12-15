use super::*;
use std::{
    fs,
    io::{BufRead, Write},
    process::{Child, Command as ProcessCommand, Stdio},
    sync::{Arc, Barrier},
    time::{Duration, Instant},
};
use tempfile::TempDir;

/// 所有测试使用系统临时根，不读取项目真实 data、data-v2 或 HF 凭据。
fn store() -> (TempDir, MetadataStore) {
    let temporary = tempfile::tempdir().unwrap();
    let store = MetadataStore::open(temporary.path().join("data-v2")).unwrap();
    (temporary, store)
}

/// 合成来源仅作为数据库字段，不发起网络请求；身份固定便于重试核对。
pub(super) fn submission(id: &str) -> Submission {
    Submission {
        key: format!("key_{id}"),
        fingerprint: [7; 32],
        task_id: id.into(),
        source_identity: [9; 32],
        source_locator: "https://example.invalid/file".into(),
        target_path: "C:\\test-only\\file.bin".into(),
        connections: 8,
    }
}

/// 在元数据层登记两个空区间；测试不以此声称工作文件已创建或同步。
fn plan(client: &MetadataClient, id: &str) -> i64 {
    client
        .begin_run(RunPlan {
            task_id: id.into(),
            expected_generation: 0,
            total_bytes: 10,
            work_identity: "test-file-identity".into(),
            ranges: vec![
                RangeRecord {
                    start: 0,
                    end: 5,
                    saved: 0,
                },
                RangeRecord {
                    start: 5,
                    end: 10,
                    saved: 0,
                },
            ],
        })
        .unwrap()
        .blocking_wait()
        .unwrap()
}

/// 证明只在测试模块构造，专门核验元数据约束，不作为物理同步证据。
fn proof(id: &str, generation: i64, prefixes: Vec<i64>) -> SyncedCheckpoint {
    SyncedCheckpoint {
        task_id: id.into(),
        generation,
        work_identity: "test-file-identity".into(),
        saved_prefixes: prefixes,
        source_identity: [9; 32],
        layout: vec![(0, 5), (5, 10)],
    }
}

/// 正常关闭重开保留身份及进度，重复提交不增加任务，配置回读来自真实 SQLite。
#[test]
fn reopen_identity_and_configuration() {
    let (temporary, store) = store();
    let client = store.client();
    assert_eq!(store.info().journal_mode, "wal");
    assert_eq!(
        (store.info().synchronous, store.info().foreign_keys),
        (2, 1)
    );
    assert!(rusqlite::version_number() >= 3_051_003);
    println!("SQLite 配置：{:?}", store.info());
    assert_eq!(
        client
            .accept(submission("a"))
            .unwrap()
            .blocking_wait()
            .unwrap(),
        Acceptance::Accepted("a".into())
    );
    plan(&client, "a");
    client
        .commit_checkpoint(proof("a", 1, vec![3, 2]))
        .unwrap()
        .blocking_wait()
        .unwrap();
    store.close().unwrap();
    let reopened = MetadataStore::open(temporary.path().join("data-v2")).unwrap();
    let client = reopened.client();
    assert_eq!(
        client
            .accept(submission("a"))
            .unwrap()
            .blocking_wait()
            .unwrap(),
        Acceptance::Existing("a".into())
    );
    let tasks = client
        .list_tasks(String::new())
        .unwrap()
        .blocking_wait()
        .unwrap();
    assert_eq!(
        (tasks.len(), tasks[0].saved_bytes, tasks[0].state.as_str()),
        (1, 5, "paused")
    );
}

/// 未知文件、零字节、未知版本、缺失约束和坏库均原样保留，不被当成空库覆盖。
#[test]
fn reject_unknown_or_corrupt_database_without_replacement() {
    for kind in [
        "garbage", "empty", "foreign", "future", "old", "schema", "corrupt",
    ] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("data-v2");
        fs::create_dir(&root).unwrap();
        let path = root.join("metadata.sqlite3");
        match kind {
            "garbage" => fs::write(&path, b"not a database").unwrap(),
            "empty" => fs::write(&path, []).unwrap(),
            "foreign" => {
                let db = Connection::open(&path).unwrap();
                db.execute_batch("CREATE TABLE unrelated(id INTEGER)")
                    .unwrap();
            }
            _ => {
                MetadataStore::open(root.clone()).unwrap().close().unwrap();
                let db = Connection::open(&path).unwrap();
                match kind {
                    "future" => db.execute_batch("PRAGMA user_version=99").unwrap(),
                    "old" => db.execute_batch("PRAGMA user_version=0").unwrap(),
                    "schema" => db.execute_batch("DROP TRIGGER task_capacity").unwrap(),
                    _ => {}
                }
                drop(db);
                if kind == "corrupt" {
                    let mut bytes = fs::read(&path).unwrap();
                    bytes[100..120].fill(255);
                    fs::write(&path, bytes).unwrap();
                }
            }
        }
        let before = fs::read(&path).unwrap();
        assert!(MetadataStore::open(root).is_err(), "{kind}");
        assert_eq!(fs::read(path).unwrap(), before, "{kind}");
    }
}

/// 检查点越界、回退、错文件及旧代次全部回滚，删除责任也不能被迟到进度覆盖。
#[test]
fn checkpoints_are_atomic_and_generation_guarded() {
    let (_temporary, store) = store();
    let client = store.client();
    client
        .accept(submission("a"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    plan(&client, "a");
    client
        .commit_checkpoint(proof("a", 1, vec![2, 2]))
        .unwrap()
        .blocking_wait()
        .unwrap();
    for prefixes in [vec![3, 6], vec![1, 2], vec![3]] {
        assert_eq!(
            client
                .commit_checkpoint(proof("a", 1, prefixes))
                .unwrap()
                .blocking_wait(),
            Err(Error::InvalidInput)
        );
        assert_eq!(
            client
                .read_ranges("a".into())
                .unwrap()
                .blocking_wait()
                .unwrap()
                .iter()
                .map(|range| range.saved)
                .collect::<Vec<_>>(),
            vec![2, 2]
        );
    }
    let mut wrong_file = proof("a", 1, vec![4, 4]);
    wrong_file.work_identity = "another-file".into();
    assert_eq!(
        client
            .commit_checkpoint(wrong_file)
            .unwrap()
            .blocking_wait(),
        Err(Error::IdentityConflict)
    );
    assert_eq!(
        client
            .begin_delete(TaskVersion {
                task_id: "a".into(),
                generation: 1
            })
            .unwrap()
            .blocking_wait(),
        Ok(DeleteResult::Pending(2))
    );
    assert_eq!(
        client
            .commit_checkpoint(proof("a", 1, vec![5, 5]))
            .unwrap()
            .blocking_wait(),
        Err(Error::StaleGeneration)
    );
    assert_eq!(
        client
            .commit_checkpoint(proof("a", 2, vec![5, 5]))
            .unwrap()
            .blocking_wait(),
        Err(Error::InvalidState)
    );
}

/// 数据库自身的外键、范围约束和重叠触发器作为第二道防线，不只依赖入口校验。
#[test]
fn schema_constraints_reject_invalid_rows() {
    let (_temporary, store) = store();
    let client = store.client();
    client
        .accept(submission("a"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    plan(&client, "a");
    client
        .enqueue(|db, _| {
            for sql in [
                "INSERT INTO ranges VALUES('missing',0,1,0,1,0)",
                "INSERT INTO ranges VALUES('a',2,1,4,6,0)",
                "INSERT INTO ranges VALUES('a',2,1,10,11,0)",
                "UPDATE ranges SET saved=99 WHERE task_id='a'",
                "UPDATE tasks SET connections=33 WHERE id='a'",
            ] {
                assert!(db.execute_batch(sql).is_err(), "{sql}");
            }
            Ok(())
        })
        .unwrap()
        .blocking_wait()
        .unwrap();
}

/// 最后一个名额由事务裁决，并发接收仅一项成功；重复提交在满额时仍可查询原结果。
#[test]
fn ten_thousand_tasks_and_last_slot_competition() {
    let (_temporary, store) = store();
    let client = store.client();
    client.enqueue(|db, _| {
        db.execute_batch("BEGIN; WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<9999) INSERT INTO tasks(id,source_identity,source_locator,target_path,connections,state) SELECT printf('seed_%05d',x),zeroblob(32),'test','test',8,CASE WHEN x%2=0 THEN 'completed' ELSE 'removing' END FROM n; INSERT INTO submissions SELECT id,zeroblob(32),id FROM tasks; COMMIT;")?;
        Ok(())
    }).unwrap().blocking_wait().unwrap();
    let barrier = Arc::new(Barrier::new(3));
    let threads: Vec<_> = ["last_a", "last_b"]
        .into_iter()
        .map(|id| {
            let client = client.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                (id, client.accept(submission(id)).unwrap().blocking_wait())
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = threads
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(
        results.iter().filter(|(_, result)| result.is_ok()).count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|(_, result)| *result == Err(Error::Capacity))
            .count(),
        1
    );
    let winner = results.iter().find(|(_, result)| result.is_ok()).unwrap().0;
    assert_eq!(
        client.accept(submission(winner)).unwrap().blocking_wait(),
        Ok(Acceptance::Existing(winner.into()))
    );
    let mut cursor = String::new();
    let mut count = 0;
    loop {
        let rows = client.list_tasks(cursor).unwrap().blocking_wait().unwrap();
        assert!(rows.len() <= PAGE_SIZE);
        if rows.is_empty() {
            break;
        }
        count += rows.len();
        cursor = rows.last().unwrap().id.clone();
    }
    assert_eq!(count, 10000);
}

/// 超过十万历史回执仍能接收和删除，最老身份不复活，回执不含原始来源内容。
#[test]
fn durable_receipts_exceed_old_limit_and_remain_idempotent() {
    let (temporary, store) = store();
    let client = store.client();
    client.enqueue(|db, _| {
        db.execute_batch("BEGIN; WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<100000) INSERT INTO deletion_receipts SELECT printf('old_%06d',x),zeroblob(32),printf('gone_%06d',x) FROM n; COMMIT;")?;
        Ok(())
    }).unwrap().blocking_wait().unwrap();
    client
        .accept(submission("new"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    let version = TaskVersion {
        task_id: "new".into(),
        generation: 0,
    };
    assert_eq!(
        client.begin_delete(version).unwrap().blocking_wait(),
        Ok(DeleteResult::Pending(1))
    );
    client
        .finish_delete(CleanupCompleted {
            version: TaskVersion {
                task_id: "new".into(),
                generation: 1,
            },
        })
        .unwrap()
        .blocking_wait()
        .unwrap();
    store.close().unwrap();
    let reopened = MetadataStore::open(temporary.path().join("data-v2")).unwrap();
    let client = reopened.client();
    let mut old = submission("different");
    old.key = "old_000000".into();
    old.fingerprint = [0; 32];
    assert_eq!(
        client.accept(old).unwrap().blocking_wait(),
        Ok(Acceptance::Deleted("gone_000000".into()))
    );
    assert_eq!(
        client.accept(submission("new")).unwrap().blocking_wait(),
        Ok(Acceptance::Deleted("new".into()))
    );
    assert_eq!(
        client
            .begin_delete(TaskVersion {
                task_id: "new".into(),
                generation: 0
            })
            .unwrap()
            .blocking_wait(),
        Ok(DeleteResult::Deleted)
    );
    assert!(client
        .list_tasks(String::new())
        .unwrap()
        .blocking_wait()
        .unwrap()
        .is_empty());
    client
        .enqueue(|db, _| {
            assert_eq!(
                db.query_row("SELECT count(*) FROM deletion_receipts", [], |row| row
                    .get::<_, i64>(0))?,
                100002
            );
            let details: String = db.query_row(
                "EXPLAIN QUERY PLAN SELECT task_id FROM deletion_receipts WHERE key='old_000000'",
                [],
                |row| row.get(3),
            )?;
            assert!(details.contains("SEARCH"));
            Ok(())
        })
        .unwrap()
        .blocking_wait()
        .unwrap();
}

/// 失败发生在回执插入后也必须回滚整个删除事务，任务名额和待清理责任不能提前释放。
#[test]
fn deletion_write_failure_preserves_responsibility() {
    let (_temporary, store) = store();
    let client = store.client();
    client
        .accept(submission("a"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    client
        .begin_delete(TaskVersion {
            task_id: "a".into(),
            generation: 0,
        })
        .unwrap()
        .blocking_wait()
        .unwrap();
    client.enqueue(|db, _| { db.execute_batch("CREATE TEMP TRIGGER reject_task_delete BEFORE DELETE ON tasks BEGIN SELECT RAISE(ABORT,'injected failure'); END;")?; Ok(()) }).unwrap().blocking_wait().unwrap();
    assert!(client
        .finish_delete(CleanupCompleted {
            version: TaskVersion {
                task_id: "a".into(),
                generation: 1
            }
        })
        .unwrap()
        .blocking_wait()
        .is_err());
    assert_eq!(
        client.accept(submission("a")).unwrap().blocking_wait(),
        Ok(Acceptance::Existing("a".into()))
    );
    assert_eq!(
        client
            .list_tasks(String::new())
            .unwrap()
            .blocking_wait()
            .unwrap()[0]
            .state,
        "removing"
    );
    client
        .enqueue(|db, _| {
            db.execute_batch("DROP TRIGGER reject_task_delete")?;
            Ok(())
        })
        .unwrap()
        .blocking_wait()
        .unwrap();
    client
        .finish_delete(CleanupCompleted {
            version: TaskVersion {
                task_id: "a".into(),
                generation: 1,
            },
        })
        .unwrap()
        .blocking_wait()
        .unwrap();
}

/// 用 SQLite 页数上限产生真实 SQLITE_FULL，不制造大文件或填满用户磁盘。
#[test]
fn sqlite_full_does_not_confirm_or_overwrite_existing_task() {
    let (temporary, store) = store();
    let client = store.client();
    client
        .accept(submission("existing"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    client
        .enqueue(|db, _| {
            db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
            let pages: i64 = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
            db.pragma_update(None, "max_page_count", pages)?;
            Ok(())
        })
        .unwrap()
        .blocking_wait()
        .unwrap();
    let mut large = submission("rejected");
    large.source_locator = "x".repeat(8192);
    large.target_path = "y".repeat(32768);
    assert_eq!(
        client.accept(large).unwrap().blocking_wait(),
        Err(Error::Database(13))
    );
    store.close().unwrap();
    let reopened = MetadataStore::open(temporary.path().join("data-v2")).unwrap();
    let tasks = reopened
        .client()
        .list_tasks(String::new())
        .unwrap()
        .blocking_wait()
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].id, "existing");
}

/// 读写只读错误按失败返回；调用方不能把数据库拒绝当成成功的内存态。
#[test]
fn readonly_failure_keeps_prior_state() {
    let (_temporary, store) = store();
    let client = store.client();
    client
        .enqueue(|db, _| {
            db.execute_batch("PRAGMA query_only=ON")?;
            Ok(())
        })
        .unwrap()
        .blocking_wait()
        .unwrap();
    assert_eq!(
        client.accept(submission("a")).unwrap().blocking_wait(),
        Err(Error::Database(8))
    );
    assert!(client
        .list_tasks(String::new())
        .unwrap()
        .blocking_wait()
        .unwrap()
        .is_empty());
}

/// 队列正满时即刻拒绝第 65 项，已有项仍执行；丢弃结果不等于取消已接受业务。
#[test]
fn bounded_queue_and_dropped_receivers() {
    let (_temporary, store) = store();
    let client = store.client();
    let (started, observed) = mpsc::sync_channel(1);
    let (release, gate) = mpsc::sync_channel(1);
    let hold = client
        .enqueue(move |_, _| {
            started.send(()).unwrap();
            gate.recv().unwrap();
            Ok(())
        })
        .unwrap();
    observed.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut pending = Vec::new();
    for _ in 0..QUEUE_CAPACITY {
        pending.push(client.list_tasks(String::new()).unwrap());
    }
    assert!(matches!(
        client.accept(submission("rejected")),
        Err(Error::Busy)
    ));
    release.send(()).unwrap();
    hold.blocking_wait().unwrap();
    for result in pending {
        result.blocking_wait().unwrap();
    }
    drop(client.accept(submission("accepted")).unwrap());
    assert_eq!(
        client
            .accept(submission("accepted"))
            .unwrap()
            .blocking_wait(),
        Ok(Acceptance::Existing("accepted".into()))
    );
    store.close().unwrap();
    assert!(matches!(
        client.list_tasks(String::new()),
        Err(Error::Closed)
    ));
}

/// 备份包含 WAL 中已提交内容，失败不覆盖旧备份；未知版本仍拒绝而不是尝试降级。
#[test]
fn backup_is_consistent_and_never_overwrites() {
    let (temporary, store) = store();
    let client = store.client();
    client
        .accept(submission("a"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    client
        .backup_metadata("before-upgrade".into())
        .unwrap()
        .blocking_wait()
        .unwrap();
    client
        .accept(submission("b"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    assert!(client
        .backup_metadata("before-upgrade".into())
        .unwrap()
        .blocking_wait()
        .is_err());
    let path = temporary
        .path()
        .join("data-v2/backup-before-upgrade.sqlite3");
    let backup =
        Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    database::validate(&backup).unwrap();
    assert_eq!(transactions::list(&backup, "").unwrap().len(), 1);
}

/// 身份冲突、非法尺寸和非零初始进度在业务入口拒绝，不能落入队列制造过大消息。
#[test]
fn invalid_input_and_fingerprint_conflict() {
    let (_temporary, store) = store();
    let client = store.client();
    client
        .accept(submission("a"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    let mut conflict = submission("a");
    conflict.fingerprint = [8; 32];
    assert_eq!(
        client.accept(conflict).unwrap().blocking_wait(),
        Err(Error::IdentityConflict)
    );
    let mut huge = submission("b");
    huge.source_locator = "x".repeat(8193);
    assert!(matches!(client.accept(huge), Err(Error::InvalidInput)));
    assert!(matches!(
        client.list_tasks("../escape".into()),
        Err(Error::InvalidInput)
    ));
    assert!(matches!(
        client.begin_run(RunPlan {
            task_id: "a".into(),
            expected_generation: 0,
            total_bytes: 10,
            work_identity: "file".into(),
            ranges: vec![RangeRecord {
                start: 0,
                end: 10,
                saved: 1
            }]
        }),
        Err(Error::InvalidInput)
    ));
}

/// 主库缺失时遗留日志必须保留，不能以“第一次启动”名义创建空库并覆盖恢复线索。
#[test]
fn orphaned_journals_are_preserved() {
    for suffix in ["-wal", "-shm", "-journal"] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("data-v2");
        fs::create_dir(&root).unwrap();
        let journal = root.join(format!("metadata.sqlite3{suffix}"));
        fs::write(&journal, b"orphaned recovery evidence").unwrap();
        assert!(matches!(
            MetadataStore::open(root.clone()),
            Err(Error::UnknownDatabase)
        ));
        assert!(!root.join("metadata.sqlite3").exists());
        assert_eq!(fs::read(journal).unwrap(), b"orphaned recovery evidence");
    }
}

/// 零字节布局虽然没有区间，工作身份仍须稳定，重复登记不得丢失已有文件责任。
#[test]
fn zero_length_plan_cannot_replace_work_identity() {
    let (_temporary, store) = store();
    let client = store.client();
    client
        .accept(submission("empty"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    for generation in [0, 1] {
        let result = client
            .begin_run(RunPlan {
                task_id: "empty".into(),
                expected_generation: generation,
                total_bytes: 0,
                work_identity: format!("file-{generation}"),
                ranges: vec![],
            })
            .unwrap()
            .blocking_wait();
        assert_eq!(
            result,
            if generation == 0 {
                Ok(1)
            } else {
                Err(Error::InvalidState)
            }
        );
    }
}

/// 已登记发布意图时不能接受删除或新检查点，避免元数据层提前越过文件发布裁决。
#[test]
fn publication_intent_blocks_delete_and_checkpoint() {
    let (_temporary, store) = store();
    let client = store.client();
    client
        .accept(submission("a"))
        .unwrap()
        .blocking_wait()
        .unwrap();
    plan(&client, "a");
    client.enqueue(|db, _| {
        db.execute_batch("INSERT INTO intents(task_id,kind,generation,source_identity,work_path,final_path,volume_id,file_id,expected_size) VALUES('a','publish',1,zeroblob(32),'test-work','test-final','test-volume','test-file',10)")?;
        Ok(())
    }).unwrap().blocking_wait().unwrap();
    assert_eq!(
        client
            .begin_delete(TaskVersion {
                task_id: "a".into(),
                generation: 1
            })
            .unwrap()
            .blocking_wait(),
        Err(Error::InvalidState)
    );
    assert_eq!(
        client
            .commit_checkpoint(proof("a", 1, vec![5, 5]))
            .unwrap()
            .blocking_wait(),
        Err(Error::InvalidState)
    );
}

/// 元数据根或祖先为目录链接时拒绝启动；测试仅创建和移除临时 junction 本身。
#[cfg(windows)]
#[test]
fn data_root_rejects_directory_junctions() {
    let temporary = tempfile::tempdir().unwrap();
    let real = temporary.path().join("real");
    let link = temporary.path().join("data-v2");
    fs::create_dir(&real).unwrap();
    let output = ProcessCommand::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&real)
        .output()
        .unwrap();
    assert!(output.status.success());
    let result = MetadataStore::open(link.clone());
    // Windows remove_dir 删除 junction 入口，不递归删除目标目录。
    fs::remove_dir(link).unwrap();
    assert!(matches!(result, Err(Error::UnsafePath)));
    assert_eq!(fs::read_dir(real).unwrap().count(), 0);
}

/// 子进程测试守卫只终止自己创建的测试进程，失败也不留下持锁后台进程。
struct TestChild(Child);
impl Drop for TestChild {
    /// 测试 panic 时释放子进程和句柄，临时目录由 TempDir 在其后清理。
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 用同一测试二进制启动真实独立进程，ready 文件代表指定事务边界，最多等 15 秒。
fn child(root: &Path, mode: &str) -> TestChild {
    let marker = root.join("ready");
    let _ = fs::remove_file(&marker);
    let mut process = TestChild(
        ProcessCommand::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "metadata::tests::process_child",
                "--ignored",
                "--nocapture",
            ])
            .env("OPENTDM_TEST_ROOT", root)
            .env("OPENTDM_TEST_MODE", mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !marker.exists() {
        assert!(process.0.try_wait().unwrap().is_none(), "子进程提前退出");
        assert!(Instant::now() < deadline, "等待子进程边界超时");
        thread::sleep(Duration::from_millis(10));
    }
    process
}

/// 子进程入口仅由上面的父测试调用；普通 cargo test 不会单独运行此挂起进程。
#[test]
#[ignore = "由跨进程测试在隔离临时目录调用"]
fn process_child() {
    let root = PathBuf::from(std::env::var_os("OPENTDM_TEST_ROOT").unwrap());
    let mode = std::env::var("OPENTDM_TEST_MODE").unwrap();
    let store = MetadataStore::open(root.clone()).unwrap();
    if mode == "hold" {
        fs::write(root.join("ready"), b"locked").unwrap();
        let _ = std::io::stdin().lock().lines().next();
        store.close().unwrap();
    } else {
        store.client().enqueue(move |db, root| {
            let transaction = db.transaction()?;
            transaction.execute_batch("UPDATE tasks SET state='removing',generation=1 WHERE id='a'; INSERT INTO intents(task_id,kind,generation) VALUES('a','delete',1)")?;
            if mode == "after" { transaction.commit()?; }
            else {
                // 把未提交脏页实际刷入 WAL，再保持事务存活，避免只测进程内缓存丢弃。
                transaction.cache_flush()?;
                assert!(fs::metadata(root.join("metadata.sqlite3-wal"))?.len() > 32);
                fs::write(root.join("ready"), b"before-commit")?;
                let _ = std::io::stdin().lock().lines().next();
                drop(transaction);
                return Ok(());
            }
            fs::write(root.join("ready"), b"after-commit")?;
            let _ = std::io::stdin().lock().lines().next();
            Ok(())
        }).unwrap().blocking_wait().unwrap();
    }
}

/// 两个真实进程竞争同一数据根，正常关闭与强制终止后均由系统释放锁。
#[test]
fn real_process_lock_and_release() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("data-v2");
    let mut first = child(&root, "hold");
    // 持锁期间禁止锁文件被改名，否则第二实例可能创建不同文件对象绕开互斥。
    #[cfg(windows)]
    assert!(fs::rename(root.join("instance.lock"), root.join("moved.lock")).is_err());
    assert!(matches!(
        MetadataStore::open(root.clone()),
        Err(Error::AlreadyRunning)
    ));
    writeln!(first.0.stdin.as_mut().unwrap(), "close").unwrap();
    assert!(first.0.wait().unwrap().success());
    MetadataStore::open(root.clone()).unwrap().close().unwrap();
    let mut killed = child(&root, "hold");
    killed.0.kill().unwrap();
    killed.0.wait().unwrap();
    MetadataStore::open(root).unwrap().close().unwrap();
}

/// 提交前后分别终止真实进程，重开必须呈现完整前态或后态，不能只出现一半删除事实。
#[test]
fn process_termination_preserves_transaction_atomicity() {
    for mode in ["before", "after"] {
        let (temporary, store) = store();
        store
            .client()
            .accept(submission("a"))
            .unwrap()
            .blocking_wait()
            .unwrap();
        store.close().unwrap();
        let root = temporary.path().join("data-v2");
        let mut process = child(&root, mode);
        process.0.kill().unwrap();
        process.0.wait().unwrap();
        let reopened = MetadataStore::open(root).unwrap();
        let expected = if mode == "before" {
            ("paused", 0, 0)
        } else {
            ("removing", 1, 1)
        };
        reopened.client().enqueue(move |db, _| {
            let actual: (String,i64,i64) = db.query_row("SELECT state,generation,(SELECT count(*) FROM intents) FROM tasks WHERE id='a'", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
            assert_eq!(actual, (expected.0.into(), expected.1, expected.2)); Ok(())
        }).unwrap().blocking_wait().unwrap();
    }
}

// 用旧格式原生 SQL 制造升级输入，当前接收事务只运行于升级后的库。
fn legacy_submission(connection: &Connection, id: &str) {
    let input = submission(id);
    connection.execute("INSERT INTO tasks(id,source_identity,source_locator,target_path,connections,state) VALUES(?1,?2,?3,?4,?5,'paused')", rusqlite::params![id,input.source_identity,input.source_locator,input.target_path,input.connections]).unwrap();
    connection
        .execute(
            "INSERT INTO submissions VALUES(?1,?2,?3)",
            rusqlite::params![input.key, input.fingerprint, id],
        )
        .unwrap();
}

#[test]
fn schema_five_backup_and_saved_ranges_survive_cloud_upgrade() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("data-v2");
    fs::create_dir(&root).unwrap();
    let old = Connection::open(root.join("metadata.sqlite3")).unwrap();
    for sql in [
        database::SCHEMA,
        database::UPGRADE_V2,
        database::UPGRADE_V3,
        include_str!("schema-v4.sql"),
        include_str!("schema-v5.sql"),
    ] {
        old.execute_batch(sql).unwrap();
    }
    legacy_submission(&old, "retained");
    old.execute_batch(
        "UPDATE tasks SET generation=1,total_bytes=8 WHERE id='retained';
         INSERT INTO ranges VALUES('retained',0,1,0,8,3);",
    )
    .unwrap();
    drop(old);
    let store = MetadataStore::open(root.clone()).unwrap();
    assert_eq!(store.info().schema_version, database::SCHEMA_VERSION);
    let ranges = store
        .client()
        .read_ranges("retained".into())
        .unwrap()
        .blocking_wait()
        .unwrap();
    assert_eq!(ranges[0].saved, 3);
    let backup = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("backup-schema-5-")
        })
        .unwrap();
    let backup = Connection::open(backup).unwrap();
    assert_eq!(
        backup
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        5
    );
    assert_eq!(
        backup
            .query_row("SELECT saved FROM ranges", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        3
    );
}

/// 已知 schema 1 升级前创建一致备份，所有任务、前缀、回执和数据空间身份均保持原值。
#[test]
fn schema_one_upgrade_preserves_existing_v2_data_and_backup() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("data-v2");
    fs::create_dir(&root).unwrap();
    let path = root.join("metadata.sqlite3");
    let old = Connection::open(&path).unwrap();
    old.execute_batch(database::SCHEMA).unwrap();
    legacy_submission(&old, "retained");
    old.execute_batch("UPDATE tasks SET generation=1,total_bytes=8,work_identity='legacy-object' WHERE id='retained'; INSERT INTO ranges VALUES('retained',0,1,0,8,3);").unwrap();
    old.execute(
        "INSERT INTO deletion_receipts VALUES('gone',zeroblob(32),'deleted-id')",
        [],
    )
    .unwrap();
    let space: Vec<u8> = old
        .query_row("SELECT space_id FROM metadata", [], |row| row.get(0))
        .unwrap();
    drop(old);
    let store = MetadataStore::open(root.clone()).unwrap();
    assert_eq!(store.info().schema_version, database::SCHEMA_VERSION);
    assert_eq!(
        store
            .client()
            .read_writer_plan("retained".into())
            .unwrap()
            .blocking_wait()
            .unwrap()
            .ranges[0]
            .written,
        3
    );
    assert_eq!(
        store
            .client()
            .list_tasks(String::new())
            .unwrap()
            .blocking_wait()
            .unwrap()[0]
            .id,
        "retained"
    );
    store.close().unwrap();
    let current = Connection::open(&path).unwrap();
    assert_eq!(
        current
            .query_row("SELECT space_id FROM metadata", [], |row| row
                .get::<_, Vec<u8>>(0))
            .unwrap(),
        space
    );
    assert_eq!(
        current
            .query_row("SELECT count(*) FROM deletion_receipts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        current
            .query_row("SELECT count(*) FROM task_runtime", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(current);
    let backups: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("backup-schema-1-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    let backup = Connection::open(&backups[0]).unwrap();
    assert_eq!(
        backup
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        backup
            .query_row("SELECT count(*) FROM tasks", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

/// 只读错误使升级事务失败，旧库版本与内容原样保留，一致备份仍可读取；解除后可以重试升级。
#[test]
fn schema_upgrade_write_failure_rolls_back_without_reset() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("data-v2");
    fs::create_dir(&root).unwrap();
    let path = root.join("metadata.sqlite3");
    let mut old = Connection::open(&path).unwrap();
    old.execute_batch(database::SCHEMA).unwrap();
    legacy_submission(&old, "retained");
    let before = fs::read(&path).unwrap();
    old.execute_batch("PRAGMA query_only=ON").unwrap();
    assert!(database::upgrade_v1(&mut old, &root).is_err());
    assert_eq!(
        old.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    old.execute_batch("PRAGMA query_only=OFF").unwrap();
    drop(old);
    let store = MetadataStore::open(root).unwrap();
    assert_eq!(store.info().schema_version, database::SCHEMA_VERSION);
    assert_eq!(
        store
            .client()
            .list_tasks(String::new())
            .unwrap()
            .blocking_wait()
            .unwrap()
            .len(),
        1
    );
}

/// schema 2 库升级到 3：先做一致备份，旧任务原样保留，BT 表可用且结构与参照一致。
#[test]
fn schema_two_upgrades_to_three_keeping_tasks_and_adding_bt_tables() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("data-v2");
    fs::create_dir(&root).unwrap();
    let path = root.join("metadata.sqlite3");
    let old = Connection::open(&path).unwrap();
    old.execute_batch(database::SCHEMA).unwrap();
    old.execute_batch(database::UPGRADE_V2).unwrap();
    legacy_submission(&old, "kept");
    drop(old);
    let store = MetadataStore::open(root.clone()).unwrap();
    assert_eq!(store.info().schema_version, database::SCHEMA_VERSION);
    drop(store);
    let backups = fs::read_dir(&root)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("backup-schema-2-")
        })
        .count();
    assert_eq!(backups, 1);
    let current = Connection::open(&path).unwrap();
    let count = |sql: &str| {
        current
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(count("SELECT count(*) FROM tasks"), 1);
    for table in ["bt_tasks", "bt_files", "bt_submissions"] {
        assert_eq!(count(&format!("SELECT count(*) FROM {table}")), 0);
    }
    assert_eq!(count("PRAGMA user_version"), database::SCHEMA_VERSION);
}

#[test]
fn scheduling_schema_six_keeps_full_layout_and_bindings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("data-v2");
    fs::create_dir(&root).unwrap();
    let old = Connection::open(root.join("metadata.sqlite3")).unwrap();
    for sql in [
        database::SCHEMA,
        database::UPGRADE_V2,
        database::UPGRADE_V3,
        include_str!("schema-v4.sql"),
        include_str!("schema-v5.sql"),
        include_str!("schema-v6.sql"),
    ] {
        old.execute_batch(sql).unwrap();
    }
    legacy_submission(&old, "old");
    old.execute_batch("UPDATE tasks SET source_locator='cloud-v1:uc:old', generation=1,total_bytes=1024,connections=32 WHERE id='old';
        INSERT INTO task_runtime(task_id,directory_path,final_name,target_key,directory_record,phase) VALUES('old','dir','old',hex(zeroblob(32)),'{}','registered');
        INSERT INTO cloud_bindings(task_id,account,submission) VALUES('old',hex(zeroblob(32)),'submission');
        WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<31)
        INSERT INTO ranges SELECT 'old',x,1,32*x,32*x+32,x FROM n;").unwrap();
    drop(old);
    let store = MetadataStore::open(root.clone()).unwrap();
    let client = store.client();
    let ranges = client
        .read_ranges("old".into())
        .unwrap()
        .blocking_wait()
        .unwrap();
    assert_eq!(ranges.len(), 32);
    for (i, r) in ranges.iter().enumerate() {
        let i = i as i64;
        assert_eq!((r.start, r.end, r.saved), (32 * i, 32 * i + 32, i));
    }
    client.enqueue(|db,_|{
        let row=db.query_row("SELECT t.connections,t.priority FROM tasks t JOIN task_runtime r ON r.task_id=t.id JOIN cloud_bindings c ON c.task_id=t.id JOIN submissions s ON s.task_id=t.id WHERE t.id='old'",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?;
        assert_eq!(row,(32,1));
        assert!(db.execute_batch("UPDATE tasks SET connections=49").is_err());
        assert!(db.execute_batch("UPDATE tasks SET priority=3").is_err());
        assert!(db.execute_batch("UPDATE ranges SET ordinal=48 WHERE ordinal=31").is_err());
        assert_eq!(db.query_row("PRAGMA foreign_keys",[],|row|row.get::<_,i64>(0))?,1);
        Ok(())
    }).unwrap().blocking_wait().unwrap();
    assert!(fs::read_dir(root).unwrap().any(|e| e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("backup-schema-6-")));
}

#[tokio::test]
async fn media_schema_seven_preserves_settings_and_player_across_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("data-v2");
    fs::create_dir(&root).unwrap();
    let old = Connection::open(root.join("metadata.sqlite3")).unwrap();
    for sql in [
        database::SCHEMA,
        database::UPGRADE_V2,
        database::UPGRADE_V3,
        include_str!("schema-v4.sql"),
        include_str!("schema-v5.sql"),
        include_str!("schema-v6.sql"),
        include_str!("schema-v7.sql"),
    ] {
        old.execute_batch(sql).unwrap();
    }
    let config = crate::tasks::Scheduling {
        host: 19,
        ..Default::default()
    };
    old.execute(
        "INSERT INTO scheduling VALUES(1, ?1)",
        [serde_json::to_string(&config).unwrap()],
    )
    .unwrap();
    drop(old);
    let store = MetadataStore::open(root.clone()).unwrap();
    let player = temp.path().join("my player").to_string_lossy().into_owned();
    let client = store.client();
    assert_eq!(
        client.scheduling(None).unwrap().resolve().await.unwrap(),
        config
    );
    assert_eq!(client.external_player(None).await.unwrap(), None);
    client.external_player(Some(player.clone())).await.unwrap();
    store.close().unwrap();
    let store = MetadataStore::open(root).unwrap();
    assert_eq!(
        store.client().external_player(None).await.unwrap(),
        Some(player)
    );
}

#[tokio::test]
async fn media_schema_eight_upgrades_with_player_and_empty_history() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("data-v2");
    fs::create_dir(&root).unwrap();
    let old = Connection::open(root.join("metadata.sqlite3")).unwrap();
    for sql in [
        database::SCHEMA,
        database::UPGRADE_V2,
        database::UPGRADE_V3,
        include_str!("schema-v4.sql"),
        include_str!("schema-v5.sql"),
        include_str!("schema-v6.sql"),
        include_str!("schema-v7.sql"),
        database::UPGRADE_V8,
    ] {
        old.execute_batch(sql).unwrap();
    }
    let player = temp.path().join("mpv").to_string_lossy().into_owned();
    old.execute("INSERT INTO external_player VALUES(1,?1)", [&player])
        .unwrap();
    drop(old);
    let store = MetadataStore::open(root).unwrap();
    let db = store.client();
    assert_eq!(db.external_player(None).await.unwrap(), Some(player));
    assert!(db.playback_history().await.unwrap().is_empty());
}

/// LF 与 CRLF 行尾建成的 V2 数据库都应通过结构校验并正常升级，不因平台检出换行差异误判损坏。
#[test]
fn schema_validation_accepts_both_lf_and_crlf_line_endings() {
    for crlf in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("data-v2");
        fs::create_dir(&root).unwrap();
        let old = Connection::open(root.join("metadata.sqlite3")).unwrap();
        for raw in [
            database::SCHEMA,
            database::UPGRADE_V2,
            database::UPGRADE_V3,
            include_str!("schema-v4.sql"),
            include_str!("schema-v5.sql"),
        ] {
            let normalized = raw.replace("\r\n", "\n");
            let sql = if crlf {
                normalized.replace('\n', "\r\n")
            } else {
                normalized
            };
            old.execute_batch(&sql).unwrap();
        }
        drop(old);
        let store = MetadataStore::open(root).unwrap();
        assert_eq!(store.info().schema_version, database::SCHEMA_VERSION);
        store.close().unwrap();
    }
}

/// 同一任务 ID 重复保存 FTP 凭据应保持幂等，不触发 ftp_logins 主键冲突。
#[test]
fn save_ftp_login_is_idempotent_on_same_task_id() {
    let (_temp, store) = store();
    let client = store.client();
    client
        .save_ftp_login("t1".into(), "alice".into(), "first".into())
        .unwrap()
        .blocking_wait()
        .unwrap();
    client
        .save_ftp_login("t1".into(), "alice".into(), "second".into())
        .unwrap()
        .blocking_wait()
        .unwrap();
    assert_eq!(
        client.ftp_login("t1".into()).unwrap().blocking_wait().unwrap(),
        Some(("alice".into(), "second".into()))
    );
    client
        .reap_unused_ftp_logins()
        .unwrap()
        .blocking_wait()
        .unwrap();
    assert_eq!(
        client.ftp_login("t1".into()).unwrap().blocking_wait().unwrap(),
        None
    );
}
