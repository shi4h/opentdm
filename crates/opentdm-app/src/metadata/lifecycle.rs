use super::{transactions, types::*, MetadataClient, Pending};
use crate::files::{DirectoryIdentity, WorkRecord};
use rusqlite::{params, Connection, OptionalExtension};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub(crate) struct ServiceLease(pub Arc<AtomicBool>);
impl Drop for ServiceLease {
    /// 调度器真正结束后才释放唯一服务资格，存量 HTTP 和文件任务必须已停止。
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub(crate) struct TaskRow {
    pub priority: u8,
    pub cloud_account: Option<String>,
    pub id: String,
    pub state: String,
    pub generation: i64,
    pub connections: u8,
    pub source_identity: [u8; 32],
    pub source_locator: String,
    pub total: u64,
    pub saved: u64,
    pub runtime: Option<RuntimeRecord>,
}
#[derive(Clone)]
pub(crate) struct RuntimeRecord {
    pub directory: String,
    pub filename: String,
    pub directory_identity: DirectoryIdentity,
    pub work: Option<WorkRecord>,
    pub phase: String,
    pub creation_generation: Option<u64>,
    pub error: Option<String>,
    pub running_connections: Option<u8>,
}
pub(crate) struct Registration {
    pub cloud: Option<super::cloud::Binding>,
    pub hls_segments: Option<Vec<u64>>,
    pub submission: Submission,
    pub directory: String,
    pub filename: String,
    pub target_key: String,
    pub directory_identity: DirectoryIdentity,
    pub total: u64,
}
pub(crate) struct HlsUpgrade {
    pub old: [u8; 32],
    pub new: [u8; 32],
    pub layout: Vec<opentdm_engine::http::ByteRange>,
    pub lengths: Vec<u64>,
}
pub(crate) struct BindWork {
    pub id: String,
    pub generation: i64,
    pub work: WorkRecord,
    pub identity: String,
    pub ranges: Vec<RangeRecord>,
}
pub(crate) struct Transition {
    pub id: String,
    pub generation: i64,
    pub state: &'static str,
    pub error: Option<String>,
}
pub(crate) struct TaskSummary {
    pub priority: u8,
    pub protocol: crate::tasks::scheduling::Protocol,
    pub provider: Option<crate::metadata::cloud::Provider>,
    pub group: Option<String>,
    pub plain_http: bool,
    pub directory: Option<String>,
    pub range_count: Option<u8>,
    pub id: String,
    pub state: String,
    pub generation: u64,
    pub connections: u8,
    pub total: u64,
    pub saved: u64,
    pub filename: Option<String>,
    pub error: Option<String>,
    pub running_connections: Option<u8>,
}

/// 已登记的 HF 使用固定定位符。播放清单和 FTP 由各自协议管理。
pub(crate) fn plain_http(locator: &str) -> bool {
    (locator.starts_with("http://") || locator.starts_with("https://"))
        && !opentdm_engine::hls::is_hls(locator)
}

pub(crate) struct SourceChange {
    pub version: TaskVersion,
    pub previous: [u8; 32],
    pub locator: String,
    pub source: opentdm_engine::http::Source,
    pub restart: bool,
}

impl MetadataClient {
    /// 只暂停调度器确认尚无写入者的固定排队集合，一次事务保存，失败不影响集合外的任务。
    pub(crate) fn pause_selected_queued(
        &self,
        ids: Vec<String>,
    ) -> Result<Pending<Vec<(String, u64)>>> {
        if ids.len() > 10000 {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| {
            let transaction = connection.transaction()?;
            let mut changed = Vec::with_capacity(ids.len());
            for id in ids {
                // 带状态与代次上限的更新防止误暂停活动任务；整批失败会回滚所有排队事实。
                let generation: i64 = transaction.query_row(
                    "UPDATE tasks SET state='paused',generation=generation+1 WHERE id=?1 AND state='queued' AND generation<9007199254740991 RETURNING generation",
                    [&id], |row| row.get(0))?;
                transaction.execute("UPDATE ranges SET generation=?2 WHERE task_id=?1", params![id, generation])?;
                // 状态保存与瞬时运行字段清理必须一起提交，不遗留旧轮次的连接数或错误。
                transaction.execute("UPDATE task_runtime SET running_connections=NULL,last_error=NULL WHERE task_id=?1", [&id])?;
                changed.push((id, generation as u64));
            }
            transaction.commit()?;
            Ok(changed)
        })
    }
    /// 服务停止时一次性暂停尚未开跑的排队任务，避免一万条队列逐条 FULL 提交拖延取消。
    pub(crate) fn pause_queued_tasks(&self) -> Result<Pending<Vec<(String, u64)>>> {
        self.enqueue(move |connection,_|{
            let transaction=connection.transaction()?;
            let overflow:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE state='queued' AND generation>=9007199254740991)",[],|row|row.get(0))?;
            if overflow{return Err(Error::StaleGeneration);}
            let changed={let mut statement=transaction.prepare("UPDATE tasks SET state='paused',generation=generation+1 WHERE state='queued' RETURNING id,generation")?;let rows=statement.query_map([],|row|Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)? as u64)))?.collect::<rusqlite::Result<Vec<_>>>()?;rows};
            transaction.execute("UPDATE ranges SET generation=(SELECT generation FROM tasks WHERE id=ranges.task_id) WHERE task_id IN (SELECT id FROM tasks WHERE state='paused') AND generation!=(SELECT generation FROM tasks WHERE id=ranges.task_id)",[])?;
            transaction.commit()?;Ok(changed)
        })
    }
    /// 活动投影只读取代次和已提交前缀总量，不反复加载 URL、工作 JSON 或全部区间对象。
    pub(crate) fn read_task_progress(&self, id: String) -> Result<Pending<(u64, u64)>> {
        self.enqueue(move |connection,_|connection.query_row("SELECT generation,coalesce((SELECT sum(saved) FROM ranges WHERE task_id=tasks.id),0) FROM tasks WHERE id=?1",[id],|row|Ok((row.get::<_,i64>(0)? as u64,row.get::<_,i64>(1)? as u64))).optional()?.ok_or(Error::NotFound))
    }
    /// 先按稳定 key 查询，重放不会再次联网、检查已经出现的目标或占用新名额。
    pub(crate) fn lookup_submission(
        &self,
        key: String,
        fingerprint: [u8; 32],
    ) -> Result<Pending<Option<Acceptance>>> {
        self.enqueue(move |connection, _| lookup(connection, &key, &fingerprint))
    }
    /// 任务、提交索引和目标唯一预约一起接收；登记成功即可靠拥有原任务身份。
    pub(crate) fn register_task(
        &self,
        input: Registration,
    ) -> Result<Pending<(Acceptance, Option<TaskRow>)>> {
        self.enqueue(move |connection, _| register(connection, input))
    }
    pub(crate) fn hls_segments(&self, id: String) -> Result<Pending<Option<Vec<u64>>>> {
        self.enqueue(move |db, _| {
            let lengths: Option<String> = db
                .query_row(
                    "SELECT lengths FROM hls_segments WHERE task_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?;
            lengths
                .map(|value| serde_json::from_str(&value).map_err(|_| Error::CorruptDatabase))
                .transpose()
        })
    }
    /// 读取单任务内部上下文，原始来源只供准备使用，不进入列表／详情投影。
    pub(crate) fn task_row(&self, id: String) -> Result<Pending<TaskRow>> {
        self.enqueue(move |connection, _| row(connection, &id))
    }
    /// 启动仅归类持久状态，不联网；普通活动和排队记录变为暂停，其他责任保持原样。
    pub(crate) fn recover_task_states(&self) -> Result<Pending<()>> {
        self.enqueue(move |connection, _| recover(connection))
    }
    /// 启动分批取不超过 200 个身份，回执不加载到调度器内存。
    pub(crate) fn task_summaries(&self, after: String) -> Result<Pending<Vec<TaskSummary>>> {
        self.enqueue(move |connection, _| {
            let mut statement = connection.prepare(
                "SELECT t.id,t.state,t.generation,t.connections,coalesce(t.total_bytes,0),
                        coalesce((SELECT sum(saved) FROM ranges WHERE task_id=t.id),0),
                        r.final_name,r.last_error,r.running_connections,r.directory_path,
                        (SELECT nullif(count(*),0) FROM ranges WHERE task_id=t.id),t.source_locator,t.priority
                 FROM tasks t LEFT JOIN task_runtime r ON r.task_id=t.id
                 WHERE t.id>?1 ORDER BY t.id LIMIT 200",
            )?;
            let rows = statement.query_map([after], |row| {
                let locator: String = row.get(11)?;
                Ok(TaskSummary {
                    priority:row.get(12)?,protocol:crate::tasks::scheduling::Protocol::of(&locator),
                    id: row.get(0)?,
                    state: row.get(1)?,
                    generation: row.get::<_, i64>(2)? as u64,
                    connections: row.get(3)?,
                    total: row.get::<_, i64>(4)? as u64,
                    saved: row.get::<_, i64>(5)? as u64,
                    filename: row.get(6)?,
                    error: row.get(7)?,
                    running_connections: row.get(8)?,
                    directory: row.get(9)?,
                    range_count: row.get(10)?,
                    provider: super::cloud::Binding::provider(&locator),
                    group: super::cloud::Binding::group(&locator),
                    plain_http: plain_http(&locator),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
    /// 从排队进入本轮运行时提升代次，并固定本轮连接数；配置修改只影响下一次调用。
    pub(crate) fn begin_execution(
        &self,
        id: String,
        generation: i64,
        connections: u8,
        upgrade: Option<HlsUpgrade>,
    ) -> Result<Pending<TaskRow>> {
        self.enqueue(move |connection, _| begin(connection, &id, generation, connections, upgrade))
    }
    /// 创建之后立即登记完整对象身份和区间账本，后续准备失败也不丢失清理责任。
    pub(crate) fn bind_work(&self, input: BindWork) -> Result<Pending<()>> {
        self.enqueue(move |connection, _| bind(connection, input))
    }
    /// 停写保存后才确认终态；提升代次阻止旧检查点覆盖暂停／失败的新事实。
    pub(crate) fn transition_task(&self, input: Transition) -> Result<Pending<TaskRow>> {
        self.enqueue(move |connection, _| transition(connection, input))
    }
    /// 只有准备成功且操作仍有效时才提交换链，提交指纹和文件归属继续随原任务保存。
    pub(crate) fn renew_source(&self, change: SourceChange) -> Result<Pending<TaskRow>> {
        self.enqueue(move |connection, _| renew_source(connection, change))
    }
    /// 只修改保存偏好，绝不改正在执行的连接数、区间布局或进度。
    pub(crate) fn set_task_connections(
        &self,
        id: String,
        connections: u8,
        priority: Option<u8>,
    ) -> Result<Pending<()>> {
        self.enqueue(move |connection, _| {
            if !(1..=48).contains(&connections) || priority.is_some_and(|p| p > 2) {
                return Err(Error::InvalidInput);
            }
            if connections > 32 {
                let is_cloud: Option<bool> = connection
                    .query_row(
                        "SELECT source_locator GLOB 'cloud-v1:*' FROM tasks WHERE id=?1",
                        [&id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if is_cloud == Some(false) {
                    return Err(Error::InvalidInput);
                }
            }
            let changed = connection.execute(
                "UPDATE tasks SET connections=?2, priority=coalesce(?3,priority)
                 WHERE id=?1 AND state IN ('paused','queued','downloading','failed')",
                params![id, connections, priority],
            )?;
            if changed != 1 {
                return Err(Error::InvalidState);
            }
            Ok(())
        })
    }
}

/// 重复、已删除和冲突共用明确结果；指纹固定后不受当前来源或目录可用性影响。
fn lookup(
    connection: &Connection,
    key: &str,
    fingerprint: &[u8; 32],
) -> Result<Option<Acceptance>> {
    let existing:Option<(Vec<u8>,String,bool)>=connection.query_row("SELECT s.fingerprint,s.task_id,t.state='removing' FROM submissions s JOIN tasks t ON t.id=s.task_id WHERE s.key=?1 UNION ALL SELECT fingerprint,task_id,1 FROM deletion_receipts WHERE key=?1 LIMIT 1",[key],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
    match existing {
        Some((actual, _, _)) if actual != fingerprint => Err(Error::IdentityConflict),
        Some((_, id, deleted)) => Ok(Some(if deleted {
            Acceptance::Deleted(id)
        } else {
            Acceptance::Existing(id)
        })),
        None => Ok(None),
    }
}
/// 唯一目标键由真实目录身份和规范化单组件名计算，防止不同任务争用同一最终名字。
fn register(
    connection: &mut Connection,
    input: Registration,
) -> Result<(Acceptance, Option<TaskRow>)> {
    let transaction = connection.transaction()?;
    if let Some(result) = lookup(
        &transaction,
        &input.submission.key,
        &input.submission.fingerprint,
    )? {
        let task = match &result {
            Acceptance::Accepted(id) | Acceptance::Existing(id) => Some(row(&transaction, id)?),
            Acceptance::Deleted(_) => None,
        };
        return Ok((result, task));
    }
    let conflict: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_runtime WHERE target_key=?1)",
        [&input.target_key],
        |row| row.get(0),
    )?;
    if conflict {
        return Err(Error::TargetConflict);
    }
    let id = input.submission.task_id.clone();
    let mut submission = input.submission;
    if let Some(binding) = &input.cloud {
        submission.source_locator = binding.seal(&transaction, &id)?;
    }
    let result = transactions::accept_in(&transaction, submission)?;
    if let Some(binding) = input.cloud {
        binding.insert(&transaction, &id)?;
    }
    transaction.execute(
        "UPDATE tasks SET state='queued',total_bytes=?2 WHERE id=?1",
        params![id, input.total as i64],
    )?;
    let directory =
        serde_json::to_string(&input.directory_identity).map_err(|_| Error::InvalidInput)?;
    transaction.execute("INSERT INTO task_runtime(task_id,directory_path,final_name,target_key,directory_record,phase) VALUES(?1,?2,?3,?4,?5,'registered')",params![id,input.directory,input.filename,input.target_key,directory])?;
    if let Some(lengths) = input.hls_segments {
        let lengths = serde_json::to_string(&lengths).map_err(|_| Error::InvalidInput)?;
        transaction.execute(
            "INSERT INTO hls_segments(task_id,lengths) VALUES(?1,?2)",
            params![id, lengths],
        )?;
    }
    let task = row(&transaction, &id)?;
    transaction.commit()?;
    Ok((result, Some(task)))
}
/// 只返回一条任务及至多一个工作记录，JSON 损坏明确拒绝，不根据名称或长度补造身份。
pub(super) fn row(connection: &Connection, id: &str) -> Result<TaskRow> {
    let mut task = connection.query_row(
        "SELECT id,state,generation,connections,source_identity,source_locator,coalesce(total_bytes,0),
            coalesce((SELECT sum(saved) FROM ranges WHERE task_id=tasks.id),0),priority,
            (SELECT account FROM cloud_bindings WHERE task_id=tasks.id) FROM tasks WHERE id=?1",
        [id], |row| {
            let source:Vec<u8>=row.get(4)?;
            Ok(TaskRow{
                id:row.get(0)?,state:row.get(1)?,generation:row.get(2)?,connections:row.get(3)?,
                source_identity:source.try_into().map_err(|_|rusqlite::Error::InvalidQuery)?,
                source_locator:row.get(5)?,total:row.get::<_,i64>(6)? as u64,saved:row.get::<_,i64>(7)? as u64,
                priority:row.get(8)?,cloud_account:row.get(9)?,runtime:None,
            })
        }).optional()?.ok_or(Error::NotFound)?;
    let runtime=connection.query_row("SELECT directory_path,final_name,directory_record,work_record,phase,creation_generation,last_error,running_connections FROM task_runtime WHERE task_id=?1",[id],|row|{
        Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,Option<String>>(3)?,row.get::<_,String>(4)?,row.get::<_,Option<i64>>(5)?,row.get::<_,Option<String>>(6)?,row.get::<_,Option<u8>>(7)?))
    }).optional()?;
    if let Some((
        directory,
        filename,
        identity,
        work,
        phase,
        generation,
        error,
        running_connections,
    )) = runtime
    {
        task.runtime = Some(RuntimeRecord {
            directory,
            filename,
            directory_identity: serde_json::from_str(&identity)
                .map_err(|_| Error::CorruptDatabase)?,
            work: work
                .map(|raw| serde_json::from_str(&raw).map_err(|_| Error::CorruptDatabase))
                .transpose()?,
            phase,
            creation_generation: generation.map(|value| value as u64),
            error,
            running_connections,
        });
    }
    Ok(task)
}
/// 启动恢复只改变可安全暂停的状态及代次；完成、失败、完成处理中和待清理均保留。
fn recover(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction()?;
    let overflow:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE state IN ('queued','downloading') AND generation>=9007199254740991)",[],|row|row.get(0))?;
    if overflow {
        return Err(Error::StaleGeneration);
    }
    transaction.execute("UPDATE tasks SET state='paused',generation=generation+1 WHERE state IN ('queued','downloading')",[])?;
    transaction.execute("UPDATE ranges SET generation=(SELECT generation FROM tasks WHERE id=ranges.task_id) WHERE task_id IN (SELECT id FROM tasks WHERE state='paused')",[])?;
    transaction.execute("UPDATE task_runtime SET running_connections=NULL", [])?;
    transaction.commit()?;
    Ok(())
}
/// 开始前先写创建责任，若文件已创建而登记中断，后续只允许独占创建或原身份恢复，不接管未知文件。
fn begin(
    connection: &mut Connection,
    id: &str,
    generation: i64,
    connections: u8,
    upgrade: Option<HlsUpgrade>,
) -> Result<TaskRow> {
    if !(1..=48).contains(&connections) {
        return Err(Error::InvalidInput);
    }
    let transaction = connection.transaction()?;
    let task = row(&transaction, id)?;
    if task.state != "queued" || task.generation != generation {
        return Err(Error::InvalidState);
    }
    if task.runtime.is_none() {
        return Err(Error::RecoveryUnavailable);
    }
    let next = generation
        .checked_add(1)
        .filter(|n| *n <= MAX_INTEGER)
        .ok_or(Error::StaleGeneration)?;
    transaction.execute(
        "UPDATE tasks SET state='downloading',generation=?2 WHERE id=?1",
        params![id, next],
    )?;
    transaction.execute(
        "UPDATE ranges SET generation=?2 WHERE task_id=?1",
        params![id, next],
    )?;
    transaction.execute("UPDATE task_runtime SET phase=CASE WHEN phase='registered' THEN 'creating' ELSE phase END,creation_generation=coalesce(creation_generation,?2),running_connections=?3,last_error=NULL WHERE task_id=?1",params![id,next,connections])?;
    if let Some(upgrade) = upgrade {
        let has_intent: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM intents WHERE task_id=?1)",
            [id],
            |r| r.get(0),
        )?;
        if has_intent
            || task.source_identity != upgrade.old
            || !opentdm_engine::hls::is_hls(&task.source_locator)
        {
            return Err(Error::InvalidState);
        }
        transaction.execute(
            "INSERT INTO hls_segments(task_id,lengths) VALUES(?1,?2)",
            params![
                id,
                serde_json::to_string(&upgrade.lengths).map_err(|_| Error::InvalidInput)?
            ],
        )?;
        transaction.execute(
            "UPDATE tasks SET source_identity=?2 WHERE id=?1",
            params![id, upgrade.new],
        )?;
        transaction.execute("DELETE FROM ranges WHERE task_id=?1", [id])?;
        if task.runtime.as_ref().is_some_and(|r| r.work.is_some()) {
            for (index, range) in upgrade.layout.iter().enumerate() {
                transaction.execute(
                    "INSERT INTO ranges VALUES(?1,?2,?3,?4,?5,0)",
                    params![id, index as i64, next, range.start as i64, range.end as i64],
                )?;
            }
        }
    }
    let task = row(&transaction, id)?;
    transaction.commit()?;
    Ok(task)
}
/// 真实文件身份、工作路径和零前缀布局在同一事务中登记，准备失败仍可按记录恢复。
fn bind(connection: &mut Connection, input: BindWork) -> Result<()> {
    let transaction = connection.transaction()?;
    let task = row(&transaction, &input.id)?;
    let runtime = task.runtime.ok_or(Error::RecoveryUnavailable)?;
    // 删除意图可能在独占创建与绑定之间提交。允许原创建者仅补登记文件身份，供删除方限定清理。
    let removing = task.state == "removing" && task.generation == input.generation + 1;
    if (!removing && (task.generation != input.generation || task.state != "downloading"))
        || runtime.phase != "creating"
    {
        return Err(Error::StaleGeneration);
    }
    if input.work.task_id != input.id
        || Some(input.work.generation) != runtime.creation_generation
        || input.work.directory != runtime.directory_identity
        || input.work.final_name != runtime.filename
        || input.work.expected_size != task.total
    {
        return Err(Error::IdentityConflict);
    }
    let mut end = 0;
    for range in &input.ranges {
        if range.start != end || range.end <= end || range.saved != 0 {
            return Err(Error::InvalidInput);
        }
        end = range.end;
    }
    if end != task.total as i64 || input.ranges.len() > 48 {
        return Err(Error::InvalidInput);
    }
    transaction.execute(
        "UPDATE tasks SET work_identity=?2 WHERE id=?1",
        params![input.id, input.identity],
    )?;
    for (index, range) in input.ranges.iter().enumerate() {
        transaction.execute(
            "INSERT INTO ranges VALUES(?1,?2,?3,?4,?5,0)",
            params![
                input.id,
                index as i64,
                task.generation,
                range.start,
                range.end
            ],
        )?;
    }
    let record = serde_json::to_string(&input.work).map_err(|_| Error::InvalidInput)?;
    transaction.execute(
        "UPDATE task_runtime SET work_record=?2,phase='ready' WHERE task_id=?1",
        params![input.id, record],
    )?;
    transaction.commit()?;
    Ok(())
}
/// 在同一个事务内提交新地址、代次和入队状态。确认重下时原有数据仅作为待覆盖空间。
fn renew_source(connection: &mut Connection, change: SourceChange) -> Result<TaskRow> {
    let transaction = connection.transaction()?;
    let id = change.version.task_id;
    let task = row(&transaction, &id)?;
    let runtime = task.runtime.ok_or(Error::RecoveryUnavailable)?;
    if task.generation != change.version.generation || task.generation >= MAX_INTEGER {
        return Err(Error::StaleGeneration);
    }
    if !matches!(task.state.as_str(), "paused" | "failed")
        || !plain_http(&task.source_locator)
        || !plain_http(&change.locator)
        || change.source.hf_locator().is_some()
        || change.source.size() != task.total
        || change.previous != task.source_identity
        || (!change.restart
            && !change
                .source
                .verifies_previous(&task.source_locator, &task.source_identity))
    {
        return Err(Error::InvalidState);
    }
    let next = task.generation + 1;
    let changed = transaction.execute(
        "UPDATE tasks SET source_locator=?2,source_identity=?3,state='queued',generation=?4
         WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM intents WHERE task_id=?1)",
        params![id, change.locator, change.source.identity_digest(), next],
    )?;
    if changed != 1 {
        return Err(Error::InvalidState);
    }
    if change.restart && runtime.work.is_some() {
        transaction.execute("DELETE FROM ranges WHERE task_id=?1", [&id])?;
        for (ordinal, range) in change.source.ranges().into_iter().enumerate() {
            transaction.execute(
                "INSERT INTO ranges VALUES(?1,?2,?3,?4,?5,0)",
                params![
                    id,
                    ordinal as i64,
                    next,
                    range.start as i64,
                    range.end as i64
                ],
            )?;
        }
    } else {
        transaction.execute(
            "UPDATE ranges SET generation=?2 WHERE task_id=?1",
            params![id, next],
        )?;
    }
    transaction.execute(
        "UPDATE task_runtime SET running_connections=NULL,last_error=NULL WHERE task_id=?1",
        [&id],
    )?;
    let updated = row(&transaction, &id)?;
    transaction.commit()?;
    Ok(updated)
}

/// 仅内部状态机可以调用此事务；最终发布成功和删除仍留给对应持久意图接口。
fn transition(connection: &mut Connection, input: Transition) -> Result<TaskRow> {
    if !matches!(input.state, "paused" | "queued" | "failed" | "finalizing") {
        return Err(Error::InvalidInput);
    }
    let transaction = connection.transaction()?;
    let task = row(&transaction, &input.id)?;
    if task.generation != input.generation {
        return Err(Error::StaleGeneration);
    }
    if matches!(task.state.as_str(), "completed" | "removing" | "finalizing") {
        return Err(Error::InvalidState);
    }
    if input.state == "finalizing" && task.saved != task.total {
        return Err(Error::InvalidState);
    }
    let next = task
        .generation
        .checked_add(1)
        .filter(|n| *n <= MAX_INTEGER)
        .ok_or(Error::StaleGeneration)?;
    transaction.execute(
        "UPDATE tasks SET state=?2,generation=?3 WHERE id=?1",
        params![input.id, input.state, next],
    )?;
    transaction.execute(
        "UPDATE ranges SET generation=?2 WHERE task_id=?1",
        params![input.id, next],
    )?;
    transaction.execute(
        "UPDATE task_runtime SET last_error=?2,running_connections=NULL WHERE task_id=?1",
        params![input.id, input.error],
    )?;
    let task = row(&transaction, &input.id)?;
    transaction.commit()?;
    Ok(task)
}
