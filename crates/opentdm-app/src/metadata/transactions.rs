use super::{database, types::*};
use rusqlite::{params, Connection, OptionalExtension};

/// 先识别重复或已删除提交，再检查名额；同 key 不同指纹是冲突，不能当成功重试。
pub(super) fn accept(connection: &mut Connection, input: Submission) -> Result<Acceptance> {
    let transaction = connection.transaction()?;
    let accepted = accept_in(&transaction, input)?;
    transaction.commit()?;
    Ok(accepted)
}

/// 与任务运行登记共用同一接收逻辑，调用者负责事务边界，避免任务和目标预约分开提交。
pub(super) fn accept_in(transaction: &Connection, input: Submission) -> Result<Acceptance> {
    let existing: Option<(Vec<u8>, String, bool)> = transaction.query_row(
        "SELECT fingerprint,task_id,0 FROM submissions WHERE key=?1 UNION ALL SELECT fingerprint,task_id,1 FROM deletion_receipts WHERE key=?1 LIMIT 1",
        [&input.key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    if let Some((fingerprint, id, deleted)) = existing {
        if fingerprint != input.fingerprint {
            return Err(Error::IdentityConflict);
        }
        return Ok(if deleted {
            Acceptance::Deleted(id)
        } else {
            Acceptance::Existing(id)
        });
    }
    // 任务 ID 不能复用已删除身份，避免新提交和旧控制请求指向不同任务。
    let used: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 UNION ALL SELECT 1 FROM deletion_receipts WHERE task_id=?1)", [&input.task_id], |row| row.get(0))?;
    if used {
        return Err(Error::IdentityConflict);
    }
    require_capacity(transaction)?;
    transaction.execute("INSERT INTO tasks(id,source_identity,source_locator,target_path,connections,state) VALUES(?1,?2,?3,?4,?5,'paused')", params![input.task_id,input.source_identity,input.source_locator,input.target_path,input.connections])?;
    transaction.execute(
        "INSERT INTO submissions(key,fingerprint,task_id) VALUES(?1,?2,?3)",
        params![input.key, input.fingerprint, input.task_id],
    )?;
    Ok(Acceptance::Accepted(input.task_id))
}

/// 同一写事务内统计全部在册任务，清理完成后才释放名额。
pub(super) fn require_capacity(transaction: &Connection) -> Result<()> {
    let count: i64 = transaction.query_row(
        "SELECT (SELECT count(*) FROM tasks) + (SELECT count(*) FROM bt_tasks)",
        [],
        |row| row.get(0),
    )?;
    if count >= i64::from(MAX_TASKS) {
        Err(Error::Capacity)
    } else {
        Ok(())
    }
}

/// 新运行计划只允许从无已有区间的暂停记录建立；恢复和完整重下由 V2-07 明确裁决。
pub(super) fn begin_run(connection: &mut Connection, plan: RunPlan) -> Result<i64> {
    let transaction = connection.transaction()?;
    let next = plan
        .expected_generation
        .checked_add(1)
        .filter(|n| *n <= MAX_INTEGER)
        .ok_or(Error::StaleGeneration)?;
    let (state, generation) = task_version(&transaction, &plan.task_id)?;
    if generation != plan.expected_generation {
        return Err(Error::StaleGeneration);
    }
    // 零字节任务没有区间，也不能借此覆盖已登记文件身份；完整重下必须走独立恢复裁决。
    let exists: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM ranges WHERE task_id=?1) OR EXISTS(SELECT 1 FROM intents WHERE task_id=?1) OR EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND work_identity IS NOT NULL)", [&plan.task_id], |row| row.get(0))?;
    if state != "paused" || exists {
        return Err(Error::InvalidState);
    }
    transaction.execute(
        "UPDATE tasks SET generation=?2,total_bytes=?3,work_identity=?4 WHERE id=?1",
        params![plan.task_id, next, plan.total_bytes, plan.work_identity],
    )?;
    // 此处只登记零前缀布局，绝不把文件长度或调用者的预估进度当作已保存数据。
    for (ordinal, range) in plan.ranges.iter().enumerate() {
        transaction.execute(
            "INSERT INTO ranges VALUES(?1,?2,?3,?4,?5,0)",
            params![plan.task_id, ordinal as i64, next, range.start, range.end],
        )?;
    }
    transaction.commit()?;
    Ok(next)
}

/// 检查点只提交已经同步的单调前缀；代次、文件身份和删除／发布意图共同挡住迟到消息。
pub(super) fn checkpoint(connection: &mut Connection, proof: SyncedCheckpoint) -> Result<()> {
    let transaction = connection.transaction()?;
    let (state, generation) = task_version(&transaction, &proof.task_id)?;
    if generation != proof.generation {
        return Err(Error::StaleGeneration);
    }
    let identity: Option<String> = transaction.query_row(
        "SELECT work_identity FROM tasks WHERE id=?1",
        [&proof.task_id],
        |row| row.get(0),
    )?;
    if identity.as_deref() != Some(&proof.work_identity) {
        return Err(Error::IdentityConflict);
    }
    let source: Vec<u8> = transaction.query_row(
        "SELECT source_identity FROM tasks WHERE id=?1",
        [&proof.task_id],
        |row| row.get(0),
    )?;
    if source != proof.source_identity {
        return Err(Error::IdentityConflict);
    }
    let intent: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE task_id=?1)",
        [&proof.task_id],
        |row| row.get(0),
    )?;
    if intent || !matches!(state.as_str(), "paused" | "downloading") {
        return Err(Error::InvalidState);
    }
    let ranges = read_ranges(&transaction, &proof.task_id)?;
    if ranges.len() != proof.saved_prefixes.len() || ranges.len() != proof.layout.len() {
        return Err(Error::InvalidInput);
    }
    // 相同区间数不代表相同布局，必须逐段核对，避免把其他切分方式的同步前缀记到账本中。
    if ranges
        .iter()
        .zip(&proof.layout)
        .any(|(range, bounds)| (range.start, range.end) != *bounds)
    {
        return Err(Error::IdentityConflict);
    }
    // 所有区间及任务状态是一次提交；任何范围非法都回滚此前本事务的更新。
    for (ordinal, (range, saved)) in ranges.iter().zip(&proof.saved_prefixes).enumerate() {
        if *saved < range.saved || *saved > range.end - range.start {
            return Err(Error::InvalidInput);
        }
        let changed = transaction.execute(
            "UPDATE ranges SET saved=?3 WHERE task_id=?1 AND ordinal=?2 AND generation=?4",
            params![proof.task_id, ordinal as i64, saved, proof.generation],
        )?;
        // 区间代次不一致意味着库内事实损坏，不能因 UPDATE 零行仍返回保存成功。
        if changed != 1 {
            return Err(Error::CorruptDatabase);
        }
    }
    transaction.commit()?;
    Ok(())
}

/// 删除先持久记录责任并提升代次；已有发布意图不能被覆盖，交给文件层裁决后再重试。
pub(super) fn begin_delete(
    connection: &mut Connection,
    version: TaskVersion,
) -> Result<DeleteResult> {
    let transaction = connection.transaction()?;
    let deleted: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM deletion_receipts WHERE task_id=?1)",
        [&version.task_id],
        |row| row.get(0),
    )?;
    if deleted {
        return Ok(DeleteResult::Deleted);
    }
    let (state, generation) = task_version(&transaction, &version.task_id)?;
    // 重复删除确认已有责任，不能每次重试都提高代次导致清理证明失效。
    if state == "removing" {
        return Ok(DeleteResult::Pending(generation));
    }
    if generation != version.generation {
        return Err(Error::StaleGeneration);
    }
    let next = generation
        .checked_add(1)
        .filter(|n| *n <= MAX_INTEGER)
        .ok_or(Error::StaleGeneration)?;
    let intent: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE task_id=?1)",
        [&version.task_id],
        |row| row.get(0),
    )?;
    if intent {
        return Err(Error::InvalidState);
    }
    transaction.execute(
        // 完成任务永久撤销临时文件清理资格，即使用户后来把最终文件改回旧工作名。
        "INSERT INTO intents(task_id,kind,generation,file_id) VALUES(?1,'delete',?2,?3)",
        params![
            version.task_id,
            next,
            (state == "completed").then_some("published")
        ],
    )?;
    transaction.execute(
        "UPDATE tasks SET state='removing',generation=?2 WHERE id=?1",
        params![version.task_id, next],
    )?;
    transaction.commit()?;
    Ok(DeleteResult::Pending(next))
}

/// 清理完成后同事务保存最小回执并移除任务；保存失败仍保留任务、区间和删除责任。
pub(super) fn finish_delete(connection: &mut Connection, proof: CleanupCompleted) -> Result<()> {
    let version = proof.version;
    let transaction = connection.transaction()?;
    let deleted: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM deletion_receipts WHERE task_id=?1)",
        [&version.task_id],
        |row| row.get(0),
    )?;
    if deleted {
        return Ok(());
    }
    let (state, generation) = task_version(&transaction, &version.task_id)?;
    if generation != version.generation {
        return Err(Error::StaleGeneration);
    }
    let intent: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE task_id=?1 AND kind='delete' AND generation=?2)",
        params![version.task_id, generation],
        |row| row.get(0),
    )?;
    if state != "removing" || !intent {
        return Err(Error::InvalidState);
    }
    // 回执不包含 URL、路径、完整进度；外键级联仅删除内部元数据，不触碰下载文件。
    let inserted = transaction.execute("INSERT INTO deletion_receipts SELECT key,fingerprint,task_id FROM submissions WHERE task_id=?1", [&version.task_id])?;
    if inserted != 1 {
        return Err(Error::CorruptDatabase);
    }
    transaction.execute(
        "DELETE FROM ftp_logins WHERE task_id=?1",
        [&version.task_id],
    )?;
    transaction.execute("DELETE FROM tasks WHERE id=?1", [&version.task_id])?;
    transaction.commit()?;
    Ok(())
}

/// 索引游标分页最多 200 条；历史回执完全不参与列表扫描。
pub(super) fn list(connection: &Connection, after: &str) -> Result<Vec<TaskRecord>> {
    let mut statement = connection.prepare("SELECT t.id,t.state,t.generation,t.total_bytes,coalesce((SELECT sum(saved) FROM ranges WHERE task_id=t.id),0) FROM tasks t WHERE t.id>?1 ORDER BY t.id LIMIT 200")?;
    let rows = statement.query_map([after], |row| {
        Ok(TaskRecord {
            id: row.get(0)?,
            state: row.get(1)?,
            generation: row.get(2)?,
            total_bytes: row.get(3)?,
            saved_bytes: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// 详情只读取单任务最多 32 个区间；不存在的任务明确报错，不能冒充零进度。
pub(super) fn read_ranges(connection: &Connection, id: &str) -> Result<Vec<RangeRecord>> {
    task_version(connection, id)?;
    let mut statement = connection
        .prepare("SELECT start,end,saved FROM ranges WHERE task_id=?1 ORDER BY ordinal LIMIT 32")?;
    let rows = statement.query_map([id], |row| {
        Ok(RangeRecord {
            start: row.get(0)?,
            end: row.get(1)?,
            saved: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// 所有改变状态的事务先取持久代次；单写者保证核验与更新之间没有另一写入者插入。
fn task_version(connection: &Connection, id: &str) -> Result<(String, i64)> {
    connection
        .query_row(
            "SELECT state,generation FROM tasks WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)
}

/// 只读取一个可写任务的固定布局，供新写入线程恢复；源身份和文件身份均来自同一库快照。
pub(super) fn writer_plan(
    connection: &Connection,
    id: &str,
) -> Result<opentdm_engine::writer::WriterPlan> {
    use opentdm_engine::{
        http::ByteRange,
        writer::{RangeProgress, WriterPlan},
    };
    let (state, generation) = task_version(connection, id)?;
    if !matches!(state.as_str(), "paused" | "downloading") || generation < 1 {
        return Err(Error::InvalidState);
    }
    let (source, file, size): (Vec<u8>, Option<String>, Option<i64>) = connection.query_row(
        "SELECT source_identity,work_identity,total_bytes FROM tasks WHERE id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let ranges = read_ranges(connection, id)?
        .into_iter()
        .map(|range| RangeProgress {
            range: ByteRange {
                start: range.start as u64,
                end: range.end as u64,
            },
            written: range.saved as u64,
        })
        .collect();
    Ok(WriterPlan {
        task_id: id.into(),
        generation: generation as u64,
        source_identity: source.try_into().map_err(|_| Error::CorruptDatabase)?,
        file_identity: file.ok_or(Error::InvalidState)?,
        total_size: size.ok_or(Error::InvalidState)? as u64,
        ranges,
    })
}

/// 先清空选中区间的耐久前缀并原子提升代次；不修改物理文件或其他区间的有效字节。
pub(super) fn invalidate_range(connection: &mut Connection, input: InvalidateRange) -> Result<i64> {
    let transaction = connection.transaction()?;
    let plan = writer_plan(&transaction, &input.task_id)?;
    if plan.generation as i64 != input.generation {
        return Err(Error::StaleGeneration);
    }
    if plan.file_identity != input.work_identity {
        return Err(Error::IdentityConflict);
    }
    if input.range >= plan.ranges.len() {
        return Err(Error::InvalidInput);
    }
    let intent: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE task_id=?1)",
        [&input.task_id],
        |row| row.get(0),
    )?;
    if intent {
        return Err(Error::InvalidState);
    }
    let next = input
        .generation
        .checked_add(1)
        .filter(|value| *value <= MAX_INTEGER)
        .ok_or(Error::StaleGeneration)?;
    // 在同一事务里改任务和所有范围代次，迟到的旧同步证明即使已在队列中也会被拒绝。
    transaction.execute(
        "UPDATE tasks SET generation=?2 WHERE id=?1",
        params![input.task_id, next],
    )?;
    transaction.execute("UPDATE ranges SET generation=?2,saved=CASE WHEN ordinal=?3 THEN 0 ELSE saved END WHERE task_id=?1",params![input.task_id,next,input.range as i64])?;
    transaction.commit()?;
    Ok(next)
}

/// 单事务拆分一个区间：核对代次、文件身份、受害区间旧末端与已保存前缀，再缩短并追加新区间。
/// 数据库先于任何带新布局的检查点；拆分不改变代次，已在途的同代次写入保持有效。
pub(super) fn split_range(connection: &mut Connection, input: SplitRange) -> Result<()> {
    let transaction = connection.transaction()?;
    let plan = writer_plan(&transaction, &input.task_id)?;
    if plan.generation as i64 != input.generation {
        return Err(Error::StaleGeneration);
    }
    if plan.file_identity != input.work_identity {
        return Err(Error::IdentityConflict);
    }
    let intent: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE task_id=?1)",
        [&input.task_id],
        |row| row.get(0),
    )?;
    if intent {
        return Err(Error::InvalidState);
    }
    let ranges = read_ranges(&transaction, &input.task_id)?;
    let victim = ranges.get(input.victim).ok_or(Error::InvalidInput)?;
    if ranges.len() >= 32
        || victim.end != input.end
        || input.boundary <= victim.start + victim.saved
        || input.boundary >= victim.end
    {
        return Err(Error::InvalidInput);
    }
    transaction.execute(
        "UPDATE ranges SET end=?3 WHERE task_id=?1 AND ordinal=?2",
        params![input.task_id, input.victim as i64, input.boundary],
    )?;
    transaction.execute(
        "INSERT INTO ranges VALUES(?1,?2,?3,?4,?5,0)",
        params![
            input.task_id,
            ranges.len() as i64,
            input.generation,
            input.boundary,
            input.end
        ],
    )?;
    transaction.commit()?;
    Ok(())
}

/// 保存到数据根内固定名称，由调用方选择有界标签；只用于元数据快照和未来升级准备。
pub(super) fn backup(connection: &Connection, root: &std::path::Path, label: &str) -> Result<()> {
    database::backup(connection, &root.join(format!("backup-{label}.sqlite3")))
}
