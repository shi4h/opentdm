//! 文件意图事务绑定运行代次、真实对象及内容摘要；文件 I/O 在事务外完成。
use super::*;
use crate::files::WorkRecord;
use rusqlite::{params, OptionalExtension};

impl MetadataClient {
    /// 读取原发布摘要供中断恢复；任何不匹配的现有意图由后续登记事务拒绝。
    pub(crate) fn publish_digest(&self, v: TaskVersion) -> Result<Pending<Option<[u8; 32]>>> {
        self.enqueue(move |db,_| Ok(db.query_row("SELECT digest FROM intents WHERE task_id=?1 AND generation=?2 AND kind='publish'",params![v.task_id,v.generation],|r|r.get(0)).optional()?))
    }
    /// 同事务检查范围、代次、来源及工作登记。重放时要求所有发布字段与原意图相等。
    pub(crate) fn record_publish(
        &self,
        v: TaskVersion,
        work: WorkRecord,
        digest: [u8; 32],
    ) -> Result<Pending<()>> {
        self.enqueue(move |db, _| persist_intent(db, v, work, digest))
    }
    /// 只有发布协调器确认改名或核对了原最终对象后，才在同一事务清除意图并标记完成。
    pub(crate) fn confirm_publish(&self, v: TaskVersion) -> Result<Pending<()>> {
        self.enqueue(move |db,_| {
            let tx=db.transaction()?;
            let args=params![v.task_id,v.generation];
            if tx.execute("DELETE FROM intents WHERE task_id=?1 AND generation=?2 AND kind='publish'",args)?!=1 ||
               tx.execute("UPDATE tasks SET state='completed' WHERE id=?1 AND generation=?2 AND state='finalizing'",args)?!=1 {return Err(Error::StaleGeneration);}
            tx.commit()?;Ok(())
        })
    }
    /// 按删除意图恢复清理权限，已发布的任务永远仅移除数据库记录。
    pub(crate) fn keep_published(&self, v: TaskVersion) -> Result<Pending<bool>> {
        self.enqueue(move |db,_| Ok(db.query_row("SELECT file_id IS 'published' FROM intents WHERE task_id=?1 AND generation=?2 AND kind='delete'",params![v.task_id,v.generation],|r|r.get(0))?))
    }
    /// 唯一应用协调器核验清理结果后提交回执，外部调用方不能直接构造清理证明。
    pub(crate) fn confirm_cleanup(&self, version: TaskVersion) -> Result<Pending<()>> {
        if !types::valid_id(&version.task_id) {
            return Err(Error::InvalidInput);
        }
        let id = version.task_id.clone();
        let proof = CleanupCompleted { version };
        self.enqueue(move |connection, root| {
            transactions::finish_delete(connection, proof)?;
            credentials::ftp::erase(connection, root, &id)
        })
    }
}

/// 验证账本与工作记录后比较全部意图字段，确保恢复时重复登记只能确认同一对象。
fn persist_intent(
    db: &mut Connection,
    version: TaskVersion,
    work: WorkRecord,
    digest: [u8; 32],
) -> Result<()> {
    let tx = db.transaction()?;
    let task = lifecycle::row(&tx, &version.task_id)?;
    let runtime = task.runtime.ok_or(Error::RecoveryUnavailable)?;
    if task.state != "finalizing"
        || task.generation != version.generation
        || runtime.work.as_ref() != Some(&work)
        || work.task_id != task.id
        || work.expected_size != task.total
        || task.saved != task.total
    {
        return Err(Error::InvalidState);
    }
    // 所有区间都必须首尾相接且完整保存，零长度任务允许空布局。
    let mut end = 0;
    for range in transactions::read_ranges(&tx, &task.id)? {
        if range.start != end || range.saved != range.end - range.start {
            return Err(Error::InvalidState);
        }
        end = range.end;
    }
    if end as u64 != task.total {
        return Err(Error::InvalidState);
    }
    // 目录身份与创建代次保存在同事务核对的 runtime 内，意图另外固定文件和来源。
    let object = serde_json::to_string(&work.file).map_err(|_| Error::InvalidInput)?;
    let fields = params![
        version.task_id,
        version.generation,
        task.source_identity,
        work.work_name,
        work.final_name,
        work.directory.volume_guid,
        object,
        task.total as i64,
        digest
    ];
    tx.execute("INSERT INTO intents(task_id,kind,generation,source_identity,work_path,final_path,volume_id,file_id,expected_size,digest)
        VALUES(?1,'publish',?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(task_id) DO NOTHING",fields)?;
    // 已有意图禁止被新的文件、来源或摘要静默替换。
    let matches: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE task_id=?1 AND kind='publish'
        AND generation=?2 AND source_identity=?3 AND work_path=?4 AND final_path=?5
        AND volume_id=?6 AND file_id=?7 AND expected_size=?8 AND digest=?9)",
        fields,
        |r| r.get(0),
    )?;
    if !matches {
        return Err(Error::IdentityConflict);
    }
    tx.commit()?;
    Ok(())
}
