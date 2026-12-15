//! BT 任务元数据：独立于单文件流水线，只读写 bt_* 表；删除先持久化 removing，清理成功后才移除行。
use super::{Error, MetadataClient, Pending, Result};
use rusqlite::{params, Connection, OptionalExtension};

const MAX_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Clone, Debug)]
pub struct BtFile {
    pub path: String,
    pub size: u64,
    pub selected: bool,
}

#[derive(Clone)]
pub struct BtRegistration {
    pub trackers: Vec<String>,
    pub key: String,
    pub fingerprint: [u8; 32],
    pub id: String,
    pub source_identity: [u8; 32],
    pub info_hash: [u8; 20],
    pub magnet: Option<String>,
    pub torrent: Option<Vec<u8>>,
    pub directory: String,
    pub directory_record: String,
    pub folder_name: String,
    pub target_key: String,
    pub total: u64,
    pub files: Vec<BtFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BtAcceptance {
    Accepted(String),
    Existing(String),
}

pub struct BtSummary {
    pub id: String,
    pub state: String,
    pub generation: i64,
    pub info_hash: [u8; 20],
    pub folder_name: String,
    pub total: u64,
    pub saved: u64,
    pub seed: bool,
    pub files: u32,
    pub selected_files: u32,
}

#[derive(Clone)]
pub struct BtRow {
    pub id: String,
    pub state: String,
    pub generation: i64,
    pub info_hash: [u8; 20],
    pub magnet: Option<String>,
    pub torrent: Option<Vec<u8>>,
    pub directory: String,
    pub directory_record: String,
    pub folder_name: String,
    pub total: u64,
    pub saved: u64,
    pub error: Option<String>,
    pub seed: bool,
    pub files: Vec<BtFile>,
}

fn bad(condition: bool) -> Result<()> {
    if condition {
        Err(Error::InvalidInput)
    } else {
        Ok(())
    }
}

fn read(connection: &Connection, id: &str) -> Result<BtRow> {
    let mut row = connection
        .query_row(
            "SELECT id,state,generation,info_hash,magnet,torrent,directory_path,directory_record,folder_name,coalesce(total_bytes,0),saved_bytes,last_error,seed FROM bt_tasks WHERE id=?1",
            [id],
            |row| {
                let hash: Vec<u8> = row.get(3)?;
                Ok(BtRow {
                    id: row.get(0)?,
                    state: row.get(1)?,
                    generation: row.get(2)?,
                    info_hash: hash.try_into().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    magnet: row.get(4)?,
                    torrent: row.get(5)?,
                    directory: row.get(6)?,
                    directory_record: row.get(7)?,
                    folder_name: row.get(8)?,
                    total: row.get::<_, i64>(9)? as u64,
                    saved: row.get::<_, i64>(10)? as u64,
                    error: row.get(11)?,
                    seed: row.get::<_, i64>(12)? == 1,
                    files: Vec::new(),
                })
            },
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let mut statement = connection
        .prepare("SELECT path,size,selected FROM bt_files WHERE task_id=?1 ORDER BY ordinal")?;
    row.files = statement
        .query_map([id], |file| {
            Ok(BtFile {
                path: file.get(0)?,
                size: file.get::<_, i64>(1)? as u64,
                selected: file.get::<_, i64>(2)? == 1,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(row)
}

// 先预约容量、提交键与清理责任，文件归属提交后才允许启动。
const REGISTERING: &str = "registration-pending";

fn register(
    connection: &mut Connection,
    input: BtRegistration,
    reserve: bool,
) -> Result<(BtAcceptance, BtRow)> {
    let transaction = connection.transaction()?;
    let existing: Option<(String, Vec<u8>)> = transaction
        .query_row(
            "SELECT task_id,fingerprint FROM bt_submissions WHERE key=?1",
            [&input.key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((id, fingerprint)) = existing {
        if fingerprint != input.fingerprint {
            return Err(Error::IdentityConflict);
        }
        let row = read(&transaction, &id)?;
        if row.state == "removing" {
            return Err(Error::InvalidState);
        }
        return Ok((BtAcceptance::Existing(id), row));
    }
    if let Some(fingerprint) = transaction
        .query_row(
            "SELECT fingerprint FROM bt_deletion_receipts WHERE key=?1",
            [&input.key],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?
    {
        return Err(if fingerprint == input.fingerprint {
            Error::InvalidState
        } else {
            Error::IdentityConflict
        });
    }
    let conflict: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM bt_tasks WHERE target_key=?1 OR info_hash=?2)",
        params![input.target_key, input.info_hash.as_slice()],
        |row| row.get(0),
    )?;
    if conflict {
        return Err(Error::TargetConflict);
    }
    super::transactions::require_capacity(&transaction)?;
    transaction.execute(
        "INSERT INTO bt_tasks(id,source_identity,info_hash,magnet,torrent,directory_path,directory_record,folder_name,target_key,state,total_bytes,last_error) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            input.id,
            input.source_identity.as_slice(),
            input.info_hash.as_slice(),
            input.magnet,
            input.torrent,
            input.directory,
            input.directory_record,
            input.folder_name,
            input.target_key,
            if reserve { "removing" } else { "paused" },
            input.total as i64,
            reserve.then_some(REGISTERING)
        ],
    )?;
    for (ordinal, file) in input.files.iter().enumerate() {
        transaction.execute(
            "INSERT INTO bt_files(task_id,ordinal,path,size,selected) VALUES(?1,?2,?3,?4,?5)",
            params![
                input.id,
                ordinal as i64,
                file.path,
                file.size as i64,
                file.selected as i64
            ],
        )?;
    }
    transaction.execute(
        "INSERT INTO bt_submissions(key,fingerprint,task_id) VALUES(?1,?2,?3)",
        params![input.key, input.fingerprint.as_slice(), input.id],
    )?;
    if !input.trackers.is_empty() {
        write_trackers(&transaction, &input.id, &input.trackers)?;
    }
    let row = read(&transaction, &input.id)?;
    transaction.commit()?;
    Ok((BtAcceptance::Accepted(input.id), row))
}

fn write_trackers(db: &Connection, id: &str, urls: &[String]) -> Result<()> {
    let plain = serde_json::to_vec(urls).map_err(|_| Error::InvalidInput)?;
    let cipher = super::credentials::vault::Vault::Trackers.seal(db, id, &plain)?;
    db.execute("INSERT INTO bt_trackers(task_id,cipher) VALUES(?1,?2) ON CONFLICT(task_id) DO UPDATE SET cipher=excluded.cipher", params![id,cipher])?;
    Ok(())
}

fn transition(
    connection: &mut Connection,
    id: &str,
    generation: i64,
    state: &'static str,
    error: Option<String>,
    saved: Option<u64>,
) -> Result<BtRow> {
    let transaction = connection.transaction()?;
    let row = read(&transaction, id)?;
    if row.generation != generation || row.state == "removing" {
        return Err(Error::StaleGeneration);
    }
    let next = generation
        .checked_add(1)
        .filter(|value| *value <= MAX_INTEGER)
        .ok_or(Error::StaleGeneration)?;
    transaction.execute(
        "UPDATE bt_tasks SET state=?2,generation=?3,last_error=?4,
         saved_bytes=CASE WHEN ?5 IS NULL THEN saved_bytes ELSE min(?5,coalesce(total_bytes,?5)) END
         WHERE id=?1",
        params![
            id,
            state,
            next,
            error,
            saved.map(|n| n.min(MAX_INTEGER as u64) as i64)
        ],
    )?;
    let row = read(&transaction, id)?;
    transaction.commit()?;
    Ok(row)
}

impl MetadataClient {
    pub fn bt_register(&self, input: BtRegistration) -> Result<Pending<(BtAcceptance, BtRow)>> {
        self.register_bt(input, false)
    }

    pub(crate) fn bt_reserve(
        &self,
        input: BtRegistration,
    ) -> Result<Pending<(BtAcceptance, BtRow)>> {
        self.register_bt(input, true)
    }

    fn register_bt(
        &self,
        input: BtRegistration,
        reserve: bool,
    ) -> Result<Pending<(BtAcceptance, BtRow)>> {
        bad(!super::types::valid_id(&input.key) || !super::types::valid_id(&input.id))?;
        bad(input.magnet.is_none() && input.torrent.is_none())?;
        bad(input.folder_name.is_empty() || input.folder_name.contains(['/', '\\']))?;
        bad(input.target_key.len() != 64 || input.files.is_empty() || input.files.len() > 100_000)?;
        bad(input.total > MAX_INTEGER as u64
            || input
                .files
                .iter()
                .any(|file| file.size > MAX_INTEGER as u64))?;
        self.enqueue(move |connection, _| register(connection, input, reserve))
    }

    /// 撤销尚未启动且未保留磁盘对象的新增登记，不写入删除回执，避免污染同一提交键的后续确认。
    pub(crate) fn bt_abort_register(&self, id: String) -> Result<Pending<()>> {
        bad(!super::types::valid_id(&id))?;
        self.enqueue(move |db, _| {
            let tx = db.transaction()?;
            let changed = tx.execute(
                "DELETE FROM bt_tasks WHERE id=?1 AND generation=0 AND state='removing' AND last_error=?2",
                params![id, REGISTERING],
            )?;
            if changed != 1 {
                return Err(Error::InvalidState);
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn bt_tracker_urls(&self, id: String) -> Result<Pending<Option<Vec<String>>>> {
        self.enqueue(move |db, _| {
            let cipher = db
                .query_row(
                    "SELECT cipher FROM bt_trackers WHERE task_id=?1",
                    [&id],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .optional()?;
            cipher
                .map(|c| {
                    let plain = super::credentials::vault::Vault::Trackers.open(db, &id, c)?;
                    serde_json::from_slice(&plain).map_err(|_| Error::CorruptDatabase)
                })
                .transpose()
        })
    }

    pub(crate) fn bt_save_trackers(
        &self,
        id: String,
        generation: i64,
        urls: Vec<String>,
        stripped: Vec<u8>,
    ) -> Result<Pending<()>> {
        self.enqueue(move |db, _| {
            let tx = db.transaction()?;
            // 暂停与失败状态均允许修正 Tracker，避免因失效 Tracker 报错后陷入无法编辑的僵局。
            if tx.execute("UPDATE bt_tasks SET generation=generation+1,torrent=?3,magnet=NULL WHERE id=?1 AND state IN ('paused','failed') AND generation=?2 AND generation<9007199254740991", params![id,generation,stripped])? != 1 { return Err(Error::StaleGeneration); }
            if urls.is_empty() { tx.execute("DELETE FROM bt_trackers WHERE task_id=?1", [&id])?; }
            else { write_trackers(&tx, &id, &urls)?; }
            tx.commit()?;
            Ok(())
        })
    }

    /// 部分创建时也保留归属清单，便于重启后继续限定清理。
    pub(crate) fn bt_bind_objects(
        &self,
        id: String,
        manifest: String,
        complete: bool,
    ) -> Result<Pending<()>> {
        self.enqueue(move |db, _| {
            let tx = db.transaction()?;
            if tx.execute(
                "UPDATE bt_tasks SET state=?3,last_error=?4
                 WHERE id=?1 AND state='removing' AND generation=0 AND last_error=?2",
                params![
                    id,
                    REGISTERING,
                    if complete { "paused" } else { "removing" },
                    (!complete).then_some(REGISTERING)
                ],
            )? != 1
            {
                return Err(Error::InvalidState);
            }
            tx.execute(
                "INSERT INTO bt_ownership(task_id,manifest) VALUES(?1,?2)",
                params![id, manifest],
            )?;
            tx.commit()?;
            Ok(())
        })
    }
    pub(crate) fn bt_objects(&self, id: String) -> Result<Pending<Option<String>>> {
        self.enqueue(move |db, _| {
            Ok(db
                .query_row(
                    "SELECT manifest FROM bt_ownership WHERE task_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?)
        })
    }

    pub fn bt_row(&self, id: String) -> Result<Pending<BtRow>> {
        self.enqueue(move |connection, _| read(connection, &id))
    }

    pub fn bt_list(&self) -> Result<Pending<Vec<BtSummary>>> {
        self.enqueue(|db, _| {
            let mut query = db.prepare("SELECT t.id,state,generation,info_hash,folder_name,coalesce(total_bytes,0),saved_bytes,seed,count(f.ordinal),coalesce(sum(f.selected),0) FROM bt_tasks t LEFT JOIN bt_files f ON f.task_id=t.id GROUP BY t.id ORDER BY t.id")?;
            let rows = query.query_map([], |r| Ok(BtSummary {
                id:r.get(0)?, state:r.get(1)?, generation:r.get(2)?, info_hash:r.get(3)?, folder_name:r.get(4)?, total:r.get::<_, i64>(5)? as u64, saved:r.get::<_, i64>(6)? as u64, seed:r.get(7)?, files:r.get(8)?, selected_files:r.get(9)?,
            }))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    pub fn bt_receipt(
        &self,
        id: String,
        generation: i64,
        start: u32,
    ) -> Result<Pending<Vec<(u32, BtFile)>>> {
        bad(!super::types::valid_id(&id) || start >= 100_000)?;
        self.enqueue(move |db, _| {
            let ready: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM bt_tasks WHERE id=?1 AND generation=?2 AND state='completed')",params![id,generation], |r| r.get(0))?;
            if !ready { return Err(Error::InvalidState); }
            let mut query = db.prepare("SELECT ordinal,path,size,selected FROM bt_files WHERE task_id=?1 AND ordinal>=?2 ORDER BY ordinal LIMIT 100")?;
            let page = query.query_map(params![id,start], |r| Ok((r.get(0)?, BtFile { path:r.get(1)?,size:r.get::<_, i64>(2)? as u64,selected:r.get(3)? })))?;
            Ok(page.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// 状态转换提升代次，迟到的进度或完成事件不能覆盖删除与新一轮状态。
    pub fn bt_transition(
        &self,
        id: String,
        generation: i64,
        state: &'static str,
        error: Option<String>,
    ) -> Result<Pending<BtRow>> {
        self.bt_transition_with_progress(id, generation, state, error, None)
    }

    pub(crate) fn bt_transition_with_progress(
        &self,
        id: String,
        generation: i64,
        state: &'static str,
        error: Option<String>,
        saved: Option<u64>,
    ) -> Result<Pending<BtRow>> {
        bad(!matches!(
            state,
            "paused" | "downloading" | "completed" | "failed"
        ))?;
        bad(error.as_ref().is_some_and(|text| text.len() > 64))?;
        self.enqueue(move |connection, _| {
            transition(connection, &id, generation, state, error, saved)
        })
    }

    pub fn bt_save_progress(&self, id: String, generation: i64, saved: u64) -> Result<Pending<()>> {
        let clamped = saved.min(MAX_INTEGER as u64) as i64;
        self.enqueue(move |connection, _| {
            let changed = connection.execute(
                "UPDATE bt_tasks SET saved_bytes=min(?3,coalesce(total_bytes,?3)) WHERE id=?1 AND generation=?2 AND state!='removing'",
                params![id, generation, clamped],
            )?;
            if changed == 1 {
                Ok(())
            } else {
                Err(Error::StaleGeneration)
            }
        })
    }

    pub fn bt_set_seed(&self, id: String, seed: bool) -> Result<Pending<()>> {
        self.enqueue(move |connection, _| {
            let changed = connection.execute(
                "UPDATE bt_tasks SET seed=?2 WHERE id=?1 AND state!='removing'",
                params![id, seed as i64],
            )?;
            if changed == 1 {
                Ok(())
            } else {
                Err(Error::NotFound)
            }
        })
    }

    /// 启动恢复：运行中的 BT 任务一律变为暂停并提升代次，不在启动时联网。
    pub fn bt_recover(&self) -> Result<Pending<()>> {
        self.enqueue(|connection, _| {
            connection.execute(
                "UPDATE bt_tasks SET state='paused',generation=generation+1 WHERE state='downloading'",
                [],
            )?;
            Ok(())
        })
    }

    /// 先持久化删除责任；已在 removing 时幂等返回当前代次，避免重试使清理证明失效。
    pub fn bt_begin_delete(&self, id: String) -> Result<Pending<i64>> {
        self.enqueue(move |connection, _| {
            let transaction = connection.transaction()?;
            let row = read(&transaction, &id)?;
            if row.state == "removing" {
                return Ok(row.generation);
            }
            let next = row
                .generation
                .checked_add(1)
                .filter(|value| *value <= MAX_INTEGER)
                .ok_or(Error::StaleGeneration)?;
            transaction.execute(
                "UPDATE bt_tasks SET state='removing',generation=?2 WHERE id=?1",
                params![id, next],
            )?;
            transaction.commit()?;
            Ok(next)
        })
    }

    /// 清理核验成功后才移除任务行；级联只删内部元数据，不触碰下载内容。
    pub fn bt_finish_delete(&self, id: String, generation: i64) -> Result<Pending<()>> {
        self.enqueue(move |connection, _| {
            let transaction = connection.transaction()?;
            let row = read(&transaction, &id)?;
            if row.state != "removing" || row.generation != generation {
                return Err(Error::InvalidState);
            }
            let rollback = generation == 0 && row.error.as_deref() == Some(REGISTERING);
            if !rollback && transaction.execute("INSERT INTO bt_deletion_receipts SELECT key,fingerprint,task_id FROM bt_submissions WHERE task_id=?1", [&id])? != 1 {
                return Err(Error::CorruptDatabase);
            }
            transaction.execute("DELETE FROM bt_tasks WHERE id=?1", [&id])?;
            transaction.commit()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::MetadataStore;

    fn registration(key: &str, id: &str, hash: u8, target: char) -> BtRegistration {
        BtRegistration {
            trackers: vec![],
            key: key.into(),
            fingerprint: [1; 32],
            id: id.into(),
            source_identity: [2; 32],
            info_hash: [hash; 20],
            magnet: Some("magnet:?xt=urn:btih:synthetic".into()),
            torrent: None,
            directory: "/tmp/downloads".into(),
            directory_record: "{}".into(),
            folder_name: format!("folder-{id}"),
            target_key: target.to_string().repeat(64),
            total: 300,
            files: vec![
                BtFile {
                    path: "a/one.bin".into(),
                    size: 100,
                    selected: true,
                },
                BtFile {
                    path: "a/two.bin".into(),
                    size: 200,
                    selected: false,
                },
            ],
        }
    }

    fn open() -> (tempfile::TempDir, MetadataStore) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("data-v2");
        std::fs::create_dir(&root).unwrap();
        let store = MetadataStore::open(root).unwrap();
        (temp, store)
    }

    #[test]
    fn mixed_tasks_compete_for_last_slot_and_preserve_overfull_database() {
        use crate::metadata::tests::submission;
        let (temp, store) = open();
        let client = store.client();
        client
            .bt_register(registration("held", "held", 1, 'a'))
            .unwrap()
            .blocking_wait()
            .unwrap();
        client.enqueue(|db, _| {
            db.execute_batch("WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<9998) INSERT INTO tasks(id,source_identity,source_locator,target_path,connections,state) SELECT 't'||i,zeroblob(32),'x','y',1,'completed' FROM seq")?;
            Ok(())
        }).unwrap().blocking_wait().unwrap();
        let bt = || {
            client
                .bt_register(registration("contender", "contender", 2, 'b'))
                .unwrap()
                .blocking_wait()
        };
        let ordinary = || {
            client
                .accept(submission("ordinary"))
                .unwrap()
                .blocking_wait()
        };
        let (one, two) = std::thread::scope(|scope| {
            let task = scope.spawn(bt);
            (ordinary(), task.join().unwrap())
        });
        assert!(matches!(
            (one, two),
            (Ok(_), Err(Error::Capacity)) | (Err(Error::Capacity), Ok(_))
        ));
        assert_eq!(
            client
                .bt_register(registration("held", "held", 1, 'a'))
                .unwrap()
                .blocking_wait()
                .unwrap()
                .0,
            BtAcceptance::Existing("held".into())
        );
        let generation = client
            .bt_begin_delete("held".into())
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(
            client.accept(submission("extra")).unwrap().blocking_wait(),
            Err(Error::Capacity)
        );
        // 模拟旧版已按两表分别计数的超限库，再从磁盘重新打开。
        client.enqueue(|db, _| {
            db.execute("INSERT INTO tasks(id,source_identity,source_locator,target_path,connections,state) VALUES('legacy',zeroblob(32),'x','y',1,'paused')", [])?;
            Ok(())
        }).unwrap().blocking_wait().unwrap();
        store.close().unwrap();
        let reopened = MetadataStore::open(temp.path().join("data-v2")).unwrap();
        let client = reopened.client();
        assert_eq!(
            client
                .bt_row("held".into())
                .unwrap()
                .blocking_wait()
                .unwrap()
                .state,
            "removing"
        );
        assert_eq!(
            client
                .bt_register(registration("extra", "extra", 3, 'c'))
                .unwrap()
                .blocking_wait()
                .err(),
            Some(Error::Capacity)
        );
        client
            .bt_finish_delete("held".into(), generation)
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(
            client.accept(submission("extra")).unwrap().blocking_wait(),
            Err(Error::Capacity)
        );
        assert_eq!(
            client
                .bt_register(registration("held", "held", 1, 'a'))
                .unwrap()
                .blocking_wait()
                .err(),
            Some(Error::InvalidState)
        );
        client
            .enqueue(|db, _| {
                db.execute("DELETE FROM tasks WHERE id='legacy'", [])?;
                Ok(())
            })
            .unwrap()
            .blocking_wait()
            .unwrap();
        client
            .accept(submission("extra"))
            .unwrap()
            .blocking_wait()
            .unwrap();
    }

    #[test]
    fn register_is_idempotent_and_keeps_the_file_receipt() {
        let (_temp, store) = open();
        let client = store.client();
        let (first, row) = client
            .bt_register(registration("k1", "t1", 7, 'a'))
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(first, BtAcceptance::Accepted("t1".into()));
        assert_eq!(row.state, "paused");
        assert_eq!(row.files.len(), 2);
        assert!(row.files[0].selected && !row.files[1].selected);
        let (again, _) = client
            .bt_register(registration("k1", "t9", 9, 'b'))
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(again, BtAcceptance::Existing("t1".into()));
        let mut changed = registration("k1", "t9", 9, 'b');
        changed.fingerprint = [5; 32];
        assert_eq!(
            client.bt_register(changed).unwrap().blocking_wait().err(),
            Some(Error::IdentityConflict)
        );
    }

    #[test]
    fn completed_receipt_pages_survive_reopen_and_reject_removing_generation() {
        let (temp, store) = open();
        let client = store.client();
        let mut input = registration("receipt", "receipt", 5, 'a');
        input.files = (0..101)
            .map(|i| BtFile {
                path: format!("dir/part-{i}"),
                size: i,
                selected: i % 2 == 0,
            })
            .collect();
        client.bt_register(input).unwrap().blocking_wait().unwrap();
        let row = client
            .bt_transition("receipt".into(), 0, "completed", None)
            .unwrap()
            .blocking_wait()
            .unwrap();
        store.close().unwrap();
        let reopened = MetadataStore::open(temp.path().join("data-v2")).unwrap();
        let client = reopened.client();
        let page = |start| {
            client
                .bt_receipt("receipt".into(), row.generation, start)
                .unwrap()
                .blocking_wait()
        };
        let first = page(0).unwrap();
        assert_eq!(first.len(), 100);
        assert_eq!(first[0].1.size, 0);
        assert!(!first[99].1.selected);
        let last = page(100).unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!((last[0].0, last[0].1.path.as_str()), (100, "dir/part-100"));
        assert!(page(101).unwrap().is_empty());
        let generation = client
            .bt_begin_delete("receipt".into())
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(page(0).err(), Some(Error::InvalidState));
        client
            .bt_finish_delete("receipt".into(), generation)
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(page(0).err(), Some(Error::InvalidState));
    }

    #[test]
    fn duplicate_info_hash_or_target_is_rejected() {
        let (_temp, store) = open();
        let client = store.client();
        client
            .bt_register(registration("k1", "t1", 7, 'a'))
            .unwrap()
            .blocking_wait()
            .unwrap();
        let same_hash = client
            .bt_register(registration("k2", "t2", 7, 'b'))
            .unwrap()
            .blocking_wait();
        assert_eq!(same_hash.err(), Some(Error::TargetConflict));
        let same_target = client
            .bt_register(registration("k3", "t3", 8, 'a'))
            .unwrap()
            .blocking_wait();
        assert_eq!(same_target.err(), Some(Error::TargetConflict));
    }

    #[test]
    fn stale_generation_cannot_override_and_recovery_pauses_running_tasks() {
        let (_temp, store) = open();
        let client = store.client();
        client
            .bt_register(registration("k1", "t1", 7, 'a'))
            .unwrap()
            .blocking_wait()
            .unwrap();
        let running = client
            .bt_transition("t1".into(), 0, "downloading", None)
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(
            (running.state.as_str(), running.generation),
            ("downloading", 1)
        );
        let stale = client
            .bt_transition("t1".into(), 0, "failed", None)
            .unwrap()
            .blocking_wait();
        assert_eq!(stale.err(), Some(Error::StaleGeneration));
        client
            .bt_save_progress("t1".into(), 1, 150)
            .unwrap()
            .blocking_wait()
            .unwrap();
        client.bt_recover().unwrap().blocking_wait().unwrap();
        let row = client.bt_row("t1".into()).unwrap().blocking_wait().unwrap();
        assert_eq!(
            (row.state.as_str(), row.generation, row.saved),
            ("paused", 2, 150)
        );
        let late = client
            .bt_save_progress("t1".into(), 1, 200)
            .unwrap()
            .blocking_wait();
        assert_eq!(late.err(), Some(Error::StaleGeneration));
    }

    #[test]
    fn delete_is_two_phase_and_idempotent() {
        let (_temp, store) = open();
        let client = store.client();
        client
            .bt_register(registration("k1", "t1", 7, 'a'))
            .unwrap()
            .blocking_wait()
            .unwrap();
        let generation = client
            .bt_begin_delete("t1".into())
            .unwrap()
            .blocking_wait()
            .unwrap();
        let again = client
            .bt_begin_delete("t1".into())
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(generation, again);
        let late = client
            .bt_transition("t1".into(), generation, "paused", None)
            .unwrap()
            .blocking_wait();
        assert_eq!(late.err(), Some(Error::StaleGeneration));
        assert_eq!(
            client
                .bt_finish_delete("t1".into(), generation - 1)
                .unwrap()
                .blocking_wait()
                .err(),
            Some(Error::InvalidState)
        );
        client
            .bt_finish_delete("t1".into(), generation)
            .unwrap()
            .blocking_wait()
            .unwrap();
        assert_eq!(
            client.bt_row("t1".into()).unwrap().blocking_wait().err(),
            Some(Error::NotFound)
        );
        assert!(client
            .bt_list()
            .unwrap()
            .blocking_wait()
            .unwrap()
            .is_empty());
        assert_eq!(
            client
                .bt_register(registration("k1", "t2", 7, 'a'))
                .unwrap()
                .blocking_wait()
                .err(),
            Some(Error::InvalidState)
        );
    }

    #[test]
    fn register_rejects_sizes_beyond_js_safe_integer_range() {
        let (_temp, store) = open();
        let client = store.client();
        let mut oversized = registration("big", "big", 9, 'd');
        oversized.total = (MAX_INTEGER as u64) + 1;
        assert_eq!(client.bt_register(oversized).err(), Some(Error::InvalidInput));

        let mut oversized_file = registration("big2", "big2", 10, 'e');
        oversized_file.files[0].size = (MAX_INTEGER as u64) + 1;
        assert_eq!(
            client.bt_register(oversized_file).err(),
            Some(Error::InvalidInput)
        );
    }
}
