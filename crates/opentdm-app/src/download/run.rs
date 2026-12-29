use super::FileTarget;
use crate::{
    files::WorkFile,
    metadata::{self, InvalidateRange, MetadataClient, SplitRange, SyncedCheckpoint},
};
use futures_util::{future::BoxFuture, stream::FuturesUnordered, FutureExt, StreamExt};
use opentdm_engine::{
    http::{self, CancellationToken, StreamEvent, INITIAL_RANGES},
    transfer::RangedPlan,
    writer::{
        self, BufferBudget, ResetRange, StealRequest, WriteAck, WriteRequest, Writer, WriterClient,
        WriterPlan, CHECKPOINT_BYTES, CHECKPOINT_INTERVAL, MIN_STEAL_REMAINING,
    },
};
use std::{
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Notify};

#[derive(Debug, Clone)]
pub enum RunError {
    Http(http::Error),
    Writer(writer::Error),
    Metadata(metadata::Error),
    InvalidPlan,
    AlreadyStarted,
    Cancelled,
}
impl fmt::Display for RunError {
    /// 固定阶段包装避免把文件错误归为网络错误，未知提交结果交由持久层原身份重试。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "下载执行失败：{self:?}")
    }
}
impl std::error::Error for RunError {}
impl From<writer::Error> for RunError {
    /// 保留写盘和同步阶段，不触发 HTTP 重试。
    fn from(error: writer::Error) -> Self {
        Self::Writer(error)
    }
}
impl From<metadata::Error> for RunError {
    /// 数据库提交失败不能冒充已保存状态。
    fn from(error: metadata::Error) -> Self {
        Self::Metadata(error)
    }
}
impl From<http::Error> for RunError {
    /// 仅传递已经脱敏的网络诊断。
    fn from(error: http::Error) -> Self {
        Self::Http(error)
    }
}

pub struct PreparedRequest {
    pub task_id: String,
    pub plan: Arc<dyn RangedPlan>,
    pub metadata: MetadataClient,
    pub budget: BufferBudget,
}
#[derive(Debug, Clone)]
pub struct SavedCheckpoint {
    pub generation: u64,
    pub saved_bytes: u64,
    pub sync_sequence: u64,
}
#[derive(Debug)]
pub struct RunReport {
    pub transfer: Result<(), RunError>,
    pub saved: Result<SavedCheckpoint, RunError>,
}
pub struct PreparedDownload {
    writer: Writer<FileTarget>,
    client: WriterClient,
    metadata: MetadataClient,
    plan: WriterPlan,
    download: Arc<dyn RangedPlan>,
    resumable: bool,
    gate: Arc<Mutex<()>>,
    started: bool,
    last_saved: (u64, u64),
}
impl PreparedDownload {
    /// 观察实际写入量供停止／诊断使用，已保存量仍仅由成功的数据库提交结果确认。
    pub fn watch_written(&self) -> tokio::sync::watch::Receiver<writer::WriteSnapshot> {
        self.client.watch_written()
    }
    /// 接入已经登记的任务与实际文件，核对来源、对象和固定布局；不承担新增任务或自动恢复决策。
    pub async fn attach(work: WorkFile, request: PreparedRequest) -> Result<Self, RunError> {
        let plan = request
            .metadata
            .read_writer_plan(request.task_id)?
            .resolve()
            .await?;
        if plan.task_id != work.record().task_id
            || plan.file_identity != work.identity_key()
            || plan.total_size != request.plan.size()
            || plan.source_identity != request.plan.identity_digest()
            || plan.ranges.iter().map(|r| r.range).collect::<Vec<_>>() != request.plan.ranges()
        {
            return Err(RunError::InvalidPlan);
        }
        let resumable = request.plan.resumable();
        let download = request.plan;
        let startup_plan = plan.clone();
        let budget = request.budget;
        // 启动期文件核验也不占异步执行器线程，长期实际写入由一个独立 OS 线程承担。
        let writer = tokio::task::spawn_blocking(move || {
            Writer::start(FileTarget::new(work), startup_plan, budget)
        })
        .await
        .map_err(|_| RunError::InvalidPlan)??;
        let client = writer.client();
        let saved = plan.ranges.iter().map(|r| r.written).sum();
        Ok(Self {
            writer,
            client,
            metadata: request.metadata,
            last_saved: (plan.generation, saved),
            plan,
            download,
            resumable,
            gate: Arc::new(Mutex::new(())),
            started: false,
        })
    }
    /// 一轮传输只执行一次；取消通过 token 并等待本方法返回，不能通过丢弃 future 声称磁盘已停。
    pub async fn run(&mut self, cancel: &CancellationToken) -> RunReport {
        if self.started {
            return RunReport {
                transfer: Err(RunError::AlreadyStarted),
                saved: Err(RunError::AlreadyStarted),
            };
        }
        self.started = true;
        let stopped = cancel.child_token();
        let registration = self.metadata.media.register(
            &self.plan.task_id,
            self.client.clone(),
            self.download.clone(),
        );
        let mut workers = FuturesUnordered::new();
        let actual = if self.resumable {
            self.download.connections() as usize
        } else {
            1
        };
        let coordinator = Arc::new(RunCoordinator::new());
        // 区间数少于并发数时，多余 worker 由协调器按当前有效并发与速率样本按需拆分，避免启动盲拆。
        for slot in 0..self.plan.ranges.len().max(actual) {
            workers.push(drive(Drive {
                live: registration.live.clone(),
                download: self.download.clone(),
                index: (slot < self.plan.ranges.len()).then_some(slot),
                plan: self.plan.clone(),
                client: self.client.clone(),
                metadata: self.metadata.clone(),
                gate: self.gate.clone(),
                coordinator: coordinator.clone(),
                cancel: stopped.clone(),
                resumable: self.resumable,
            }));
        }
        let mut progress = self.client.watch_written();
        let mut timer = tokio::time::interval(CHECKPOINT_INTERVAL);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        timer.tick().await;
        let mut failure = None;
        let mut cancelled = false;
        let mut saving: Option<BoxFuture<'static, Result<SavedCheckpoint, RunError>>> = None;
        // FuturesUnordered 自身持有网络 future，没有可因丢弃 JoinHandle 而脱离管理的下载任务。
        while !workers.is_empty() {
            tokio::select! {
                biased;
                _=cancel.cancelled(),if !cancelled=>{cancelled=true;failure.get_or_insert(RunError::Cancelled);stopped.cancel();}
                result=workers.next()=>{if let Some(Err(error))=result{failure.get_or_insert(error);stopped.cancel();}}
                result=async{saving.as_mut().unwrap().await},if saving.is_some()=>{
                    saving=None;match result{Ok(saved)=>self.last_saved=(saved.generation,saved.saved_bytes),Err(error)=>{failure.get_or_insert(error);stopped.cancel();}}
                }
                changed=progress.changed(),if failure.is_none()&&saving.is_none()=>{
                    if changed.is_ok(){let current=progress.borrow().clone();if current.written.saturating_sub(self.last_saved.1)>=CHECKPOINT_BYTES{saving=Some(save_checkpoint(self.client.clone(),self.metadata.clone(),self.gate.clone(),false).boxed());}}
                }
                _=timer.tick(),if failure.is_none()&&saving.is_none()=>{
                    let current=progress.borrow().clone();if (current.generation,current.written)!=self.last_saved{saving=Some(save_checkpoint(self.client.clone(),self.metadata.clone(),self.gate.clone(),false).boxed());}
                }
            }
        }
        // 周期保存与网络 future 同时被驱动，避免保存等待重置锁、而持锁 worker 又得不到轮询。
        if let Some(saving) = saving {
            match saving.await {
                Ok(saved) => self.last_saved = (saved.generation, saved.saved_bytes),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        // 所有生产者已结束后才封闭写入口；已接受的磁盘 I/O 必须等 ACK 和同步结果。
        let saved = self.save(true).await;
        RunReport {
            transfer: failure.map_or(Ok(()), Err),
            saved,
        }
    }
    /// 同一轮运行器的轻量观察句柄，仅供调度器采样区间槽与来源能力。
    pub(crate) fn observed_plan(&self) -> Arc<dyn RangedPlan> {
        self.download.clone()
    }
    /// 暴露写入客户端以便任务调度器无阻塞读取写入诊断统计。
    pub(crate) fn writer_client(&self) -> WriterClient {
        self.client.clone()
    }
    /// 保存失败后保留工作对象及锁，调用方可以再次同步和提交，不重启网络或伪造暂停成功。
    pub async fn retry_save(&mut self) -> Result<SavedCheckpoint, RunError> {
        self.save(true).await
    }
    /// 显式等写线程结束后归还唯一工作对象；发布／删除仍由后续持久意图协议决定。
    pub async fn finish_io(&mut self) -> Result<WorkFile, RunError> {
        Ok(self.writer.finish_io().await?.into_work())
    }
    /// 同步与数据库提交串行化于范围失效事务，防止完整重下与迟到证明在同一代次相互覆盖。
    async fn save(&mut self, seal: bool) -> Result<SavedCheckpoint, RunError> {
        let saved = save_checkpoint(
            self.client.clone(),
            self.metadata.clone(),
            self.gate.clone(),
            seal,
        )
        .await?;
        // 只有收到事务成功结果才推进保存投影，文件已同步但提交失败时仍保留旧值。
        self.last_saved = (saved.generation, saved.saved_bytes);
        Ok(saved)
    }
}
/// 保存 future 不借用整个运行器，使持有重置锁的网络 worker 在保存等待期间仍能被轮询。
async fn save_checkpoint(
    client: WriterClient,
    metadata: MetadataClient,
    gate: Arc<Mutex<()>>,
    seal: bool,
) -> Result<SavedCheckpoint, RunError> {
    let _guard = gate.lock().await;
    if seal {
        client.seal();
    }
    let proof = client.checkpoint().await?;
    let saved = SavedCheckpoint {
        generation: proof.plan().generation,
        saved_bytes: proof.plan().ranges.iter().map(|r| r.written).sum(),
        sync_sequence: proof.sequence(),
    };
    metadata
        .commit_checkpoint(SyncedCheckpoint::from_writer(proof))?
        .resolve()
        .await?;
    Ok(saved)
}
struct PressureState {
    consecutive_slow_writes: u8,
    last_sync_pressure_batch: u64,
    last_reported: Option<Instant>,
}
struct RunCoordinator {
    started_at: Instant,
    completed_any: AtomicBool,
    notify: Notify,
    pressure: std::sync::Mutex<PressureState>,
}
impl RunCoordinator {
    /// 初始化本轮下载的区间完成通知与磁盘压力去重状态。
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            completed_any: AtomicBool::new(false),
            notify: Notify::new(),
            pressure: std::sync::Mutex::new(PressureState {
                consecutive_slow_writes: 0,
                last_sync_pressure_batch: 0,
                last_reported: None,
            }),
        }
    }
    /// 通知窃取等待方有区间刚完成，可立即评估空闲槽位。
    fn notify_range_complete(&self) {
        self.completed_any.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
    /// 分别且独立地评估“检查点同步批次压力”与“纯磁盘写入／非同步队列压力”：
    /// 即使某次写入同时被 `sync_all` 阻塞，只要其自身 `write_io >= 40ms` 仍会计入纯写盘压力。
    fn observe_write(&self, ack: &WriteAck, client: &WriterClient) -> bool {
        let pure_slow = ack.write_io >= Duration::from_millis(40);
        let queue_slow = !ack.blocked_by_sync && ack.queue_wait >= Duration::from_millis(80);
        let mut state = self.pressure.lock().unwrap();
        let now = Instant::now();
        let cooled = state
            .last_reported
            .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(500));

        let mut trigger_sync_pressure = false;
        if ack.blocked_by_sync {
            let metrics = client.metrics();
            if metrics.consecutive_slow_syncs >= 3
                && metrics.sync_count > state.last_sync_pressure_batch
            {
                state.last_sync_pressure_batch = metrics.sync_count;
                trigger_sync_pressure = true;
            }
        }

        let mut trigger_write_pressure = false;
        if pure_slow || queue_slow {
            state.consecutive_slow_writes = state.consecutive_slow_writes.saturating_add(1);
            if state.consecutive_slow_writes >= 3 {
                state.consecutive_slow_writes = 0;
                trigger_write_pressure = true;
            }
        } else if !ack.blocked_by_sync {
            state.consecutive_slow_writes = 0;
        }

        if (trigger_sync_pressure || trigger_write_pressure) && cooled {
            state.last_reported = Some(now);
            return true;
        }
        false
    }
}

struct Drive {
    live: Arc<crate::media::Live>,
    download: Arc<dyn RangedPlan>,
    index: Option<usize>,
    plan: WriterPlan,
    client: WriterClient,
    metadata: MetadataClient,
    gate: Arc<Mutex<()>>,
    coordinator: Arc<RunCoordinator>,
    cancel: CancellationToken,
    resumable: bool,
}

/// 每个区间最多持有一个计费缓冲，收到写入 ACK 后再拉取下一段，磁盘错误直接终止网络。
async fn drive(context: Drive) -> Result<(), RunError> {
    let mut next = context.index;
    loop {
        let index = match next.take() {
            Some(index) => index,
            None => match acquire_stolen_range(&context).await? {
                Some(index) => index,
                None => return Ok(()),
            },
        };
        drive_range(&context, index).await?;
        context.coordinator.notify_range_complete();
    }
}

/// 按当前有效并发窗口和速率样本按需窃取，杜绝启动阶段盲目耗尽拆分额度。
async fn acquire_stolen_range(context: &Drive) -> Result<Option<usize>, RunError> {
    const STARTUP_MEASURE_WAIT: Duration = Duration::from_millis(750);
    loop {
        if context.cancel.is_cancelled() {
            return Ok(None);
        }
        let incomplete = context.client.incomplete_ranges();
        if incomplete == 0 {
            return Ok(None);
        }
        if !context.download.resumable()
            || context.download.ranges().len() >= context.download.range_limit()
        {
            return Ok(None);
        }
        let effective = context.download.effective_concurrency().max(1);
        // 已有足够未完成区间覆盖当前有效并发窗口，不超前拆分拿不到请求额度的空排队区间。
        if incomplete >= effective {
            tokio::select! {
                biased;
                _ = context.cancel.cancelled() => return Ok(None),
                _ = context.coordinator.notify.notified() => continue,
                _ = tokio::time::sleep(Duration::from_millis(400)) => continue,
            }
        }
        // 启动阶段已有满初始区间（>= 16）且尚无有效速率样本时，短暂等待首批测速再按需拆分，避免盲拆。
        let completed_any = context.coordinator.completed_any.load(Ordering::Acquire);
        if !completed_any
            && incomplete >= INITIAL_RANGES as usize
            && !context.client.has_measured_active_range()
            && context.coordinator.started_at.elapsed() < STARTUP_MEASURE_WAIT
        {
            let wait = STARTUP_MEASURE_WAIT
                .saturating_sub(context.coordinator.started_at.elapsed())
                .min(Duration::from_millis(200));
            tokio::select! {
                biased;
                _ = context.cancel.cancelled() => return Ok(None),
                _ = context.coordinator.notify.notified() => continue,
                _ = tokio::time::sleep(wait) => continue,
            }
        }
        if !context.download.can_steal() {
            tokio::select! {
                biased;
                _ = context.cancel.cancelled() => return Ok(None),
                _ = context.coordinator.notify.notified() => continue,
                _ = tokio::time::sleep(Duration::from_millis(250)) => continue,
            }
        }
        match steal(context).await? {
            Some(index) => return Ok(Some(index)),
            None => {
                // 再次确认是因为确实无法拆分（剩余过小或账本满），而非瞬时有效并发限制。
                if context.client.incomplete_ranges() == 0
                    || context.download.ranges().len() >= context.download.range_limit()
                    || !context
                        .client
                        .active_range_rates()
                        .iter()
                        .any(|&(_, rem, _)| rem >= MIN_STEAL_REMAINING)
                {
                    return Ok(None);
                }
                tokio::select! {
                    biased;
                    _ = context.cancel.cancelled() => return Ok(None),
                    _ = context.coordinator.notify.notified() => continue,
                    _ = tokio::time::sleep(Duration::from_millis(250)) => continue,
                }
            }
        }
    }
}

/// 有空闲槽位时在保存闸门内拆分预计剩余时间最长的区间：先由写入者改内存账本并缩短受害传输，再提交数据库拆分。
/// 数据库拆分失败属任务级存储错误；此后带新布局的检查点会被拒绝，进度只保留到上次已提交的检查点。
async fn steal(context: &Drive) -> Result<Option<usize>, RunError> {
    if context.cancel.is_cancelled() || !context.download.can_steal() {
        return Ok(None);
    }
    let _guard = context.gate.lock().await;
    if !context.download.can_steal() {
        return Ok(None);
    }
    let effective = context.download.effective_concurrency().max(1);
    if context.client.incomplete_ranges() >= effective {
        return Ok(None);
    }
    // 在写入线程实际挑选受害区间时实时核对退避状态，彻底消除排队期间的快照竞态窗口。
    let check_plan = context.download.clone();
    let download = context.download.clone();
    let split = context
        .client
        .steal(StealRequest {
            min_remaining: MIN_STEAL_REMAINING,
            can_split: Box::new(move |index| !check_plan.is_range_backing_off(index)),
            apply: Box::new(move |split| download.apply_split(split)),
        })
        .await?;
    let Some(split) = split else {
        return Ok(None);
    };
    let generation = context.client.watch_written().borrow().generation as i64;
    context
        .metadata
        .split_range(SplitRange {
            task_id: context.plan.task_id.clone(),
            generation,
            work_identity: context.plan.file_identity.clone(),
            victim: split.victim,
            boundary: split.boundary as i64,
            end: split.end as i64,
        })?
        .resolve()
        .await?;
    Ok(Some(split.new_index))
}

/// 单区间重试预算耗尽时，若其他区间仍在正常传输，则该区间可从已确认前缀重新领取一次新预算；
/// 全部区间耗尽或再次失败才使任务失败。预算数值与重试规则不变。
async fn drive_range(context: &Drive, index: usize) -> Result<(), RunError> {
    let mut prefix = match context.plan.ranges.get(index) {
        Some(progress) if context.resumable => progress.written,
        _ => 0,
    };
    let mut releases = 0;
    let mut retry_not_before: Option<Instant> = None;
    let mut lease_backoff: Option<LeaseBackoffGuard> = None;
    let mut slow_monitor = SlowMonitor::default();
    let mut generation = {
        let current = context.client.watch_written().borrow().generation;
        current
    };
    let budget = context.client.budget();
    let start_offset = context.download.ranges()[index].start;
    let mut focus = context.live.subscribe();
    'lease: loop {
        // 无论是跨预算重领还是边下边播拖动让出槽位，重开区间前都必须等到该逻辑区间的退避截止时刻；
        // 等待期间不占连接槽，且保持计划槽位的退避快照可见并禁止拆分。
        let pending_deadline = match (
            retry_not_before.take(),
            context.download.range_backoff_deadline(index),
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        if let Some(deadline) = pending_deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                tokio::select! {
                    biased;
                    _ = context.cancel.cancelled() => {
                        drop(lease_backoff.take());
                        context.download.set_range_backoff(index, None);
                        return Err(RunError::Cancelled);
                    }
                    _ = tokio::time::sleep(remaining) => {}
                }
            }
            drop(lease_backoff.take());
            context.download.set_range_backoff(index, None);
        }
        // 拖动时撤回尚在排队的预约，先给目标区间一个槽。只从已 ACK 的前缀重开。
        let yield_slot = context.live.yield_for(index, *focus.borrow_and_update());
        let mut transfer = tokio::select! {
            biased;
            _ = context.cancel.cancelled() => return Err(RunError::Cancelled),
            _ = focus.changed() => continue 'lease,
            result = context.download.open_range(index, prefix, context.cancel.clone()), if !yield_slot => result?,
        };
        if context.live.yield_for(index, *focus.borrow()) {
            continue 'lease;
        }
        let _active = context.live.entered(index);
        slow_monitor.reset_connection();
        let mut next_health_check = Instant::now() + Duration::from_secs(2);
        enum ReadOutcome {
            Event(http::Result<StreamEvent>),
            Yield,
            SlowReconnect,
        }
        loop {
            let mut buffer = budget.acquire(&context.cancel).await?;
            let outcome = {
                let read = transfer.next(buffer.bytes_mut());
                tokio::pin!(read);
                loop {
                    let monitor_slow = context.resumable
                        && slow_monitor.can_reconnect()
                        && context.metadata.admission.rate() == 0;
                    let sleep_until = next_health_check.saturating_duration_since(Instant::now());
                    tokio::select! {
                        biased;
                        result = &mut read => break ReadOutcome::Event(result),
                        _ = focus.changed() => {
                            if context.live.yield_for(index, *focus.borrow_and_update()) {
                                break ReadOutcome::Yield;
                            }
                        }
                        _ = tokio::time::sleep(sleep_until), if monitor_slow => {
                            next_health_check = Instant::now() + Duration::from_secs(2);
                            if slow_monitor.should_reconnect(
                                index,
                                context.download.as_ref(),
                                &context.client,
                            ) {
                                break ReadOutcome::SlowReconnect;
                            }
                        }
                    }
                }
            };
            let result = match outcome {
                ReadOutcome::Yield => continue 'lease,
                ReadOutcome::SlowReconnect => {
                    context.download.record_slow_reconnect();
                    // 原地重连保留同一 RetryState 预算；仅当预算真正耗尽且同伴仍在进展时走正式 R20 重领。
                    match transfer.reconnect() {
                        Ok(()) => {
                            slow_monitor.reset_connection();
                            continue;
                        }
                        Err(error) => Err(error),
                    }
                }
                ReadOutcome::Event(result) => result,
            };
            let event = match result {
                Ok(event) => event,
                Err(error) => {
                    if releases == 0
                        && context.resumable
                        && !context.cancel.is_cancelled()
                        && budget_exhausted(&error)
                        && has_progressing_peer(index, &context.client)
                    {
                        if let Some(wait) = error.retry_after.filter(|wait| !wait.is_zero()) {
                            let deadline = Instant::now() + wait;
                            retry_not_before = Some(
                                retry_not_before
                                    .map_or(deadline, |existing| existing.max(deadline)),
                            );
                            let last_failure = context
                                .download
                                .range_activity()
                                .get(index)
                                .and_then(|(_, snap)| snap.and_then(|s| s.last_failure));
                            let snapshot = http::RetrySnapshot {
                                range: error.range,
                                attempts: error.attempt.min(http::MAX_ATTEMPTS.saturating_sub(1)),
                                attempt_limit: http::MAX_ATTEMPTS,
                                no_progress: error.no_progress,
                                waited: error.waited,
                                next_wait: wait,
                                last_failure,
                            };
                            lease_backoff = Some(LeaseBackoffGuard::enter(
                                context.download.clone(),
                                index,
                                snapshot,
                                retry_not_before.unwrap(),
                            ));
                        }
                        prefix = transfer.position().saturating_sub(start_offset);
                        releases += 1;
                        continue 'lease;
                    }
                    context.download.set_range_backoff(index, None);
                    return Err(error.into());
                }
            };
            match event {
                StreamEvent::Data { offset, length } => {
                    if !context
                        .metadata
                        .admission
                        .pace(length, &context.cancel)
                        .await
                    {
                        return Err(RunError::Cancelled);
                    }
                    buffer.set_length(length)?;
                    let ack = context
                        .client
                        .write(
                            WriteRequest {
                                generation,
                                range: index,
                                offset,
                                buffer,
                            },
                            &context.cancel,
                        )
                        .await?;
                    slow_monitor.note_body_data();
                    prefix = transfer.position().saturating_sub(start_offset);
                    if context.coordinator.observe_write(&ack, &context.client) {
                        context.download.write_pressure();
                    }
                    if context.resumable
                        && slow_monitor.can_reconnect()
                        && context.metadata.admission.rate() == 0
                        && Instant::now() >= next_health_check
                    {
                        next_health_check = Instant::now() + Duration::from_secs(2);
                        if slow_monitor.should_reconnect(
                            index,
                            context.download.as_ref(),
                            &context.client,
                        ) {
                            context.download.record_slow_reconnect();
                            match transfer.reconnect() {
                                Ok(()) => {
                                    slow_monitor.reset_connection();
                                    continue;
                                }
                                Err(error) => {
                                    if releases == 0
                                        && !context.cancel.is_cancelled()
                                        && budget_exhausted(&error)
                                        && has_progressing_peer(index, &context.client)
                                    {
                                        releases += 1;
                                        continue 'lease;
                                    }
                                    return Err(error.into());
                                }
                            }
                        }
                    }
                }
                StreamEvent::Restart { .. } => {
                    drop(buffer);
                    // 必须先耐久撤销旧前缀，再提升写者代次，最后允许 HTTP 从零覆盖；其他范围绝不截断。
                    let _guard = context.gate.lock().await;
                    let next = context
                        .metadata
                        .invalidate_range(InvalidateRange {
                            task_id: context.plan.task_id.clone(),
                            generation: generation as i64,
                            work_identity: context.plan.file_identity.clone(),
                            range: index,
                        })?
                        .resolve()
                        .await? as u64;
                    context
                        .client
                        .reset_after_invalidation(ResetRange {
                            expected_generation: generation,
                            new_generation: next,
                            range: index,
                        })
                        .await?;
                    generation = next;
                    prefix = 0;
                    transfer.acknowledge_restart()?;
                }
                StreamEvent::Complete => {
                    context.live.finish_range(index);
                    return Ok(());
                }
            }
        }
    }
}

/// 单区间的相对慢连接治理器：仅在真正进入正文传输阶段（`is_range_streaming == true`）后计时，
/// 彻底排除配额排队、建连、等待响应头和重试退避耗时。
#[derive(Default)]
struct SlowMonitor {
    streaming_since: Option<Instant>,
    slow_since: Option<Instant>,
    last_reconnect: Option<Instant>,
    reconnects: u8,
}
impl SlowMonitor {
    const MAX_RECONNECTS: u8 = 3;
    const MIN_STREAMING_AGE: Duration = Duration::from_secs(10);
    const SLOW_SUSTAIN: Duration = Duration::from_secs(8);
    const RECONNECT_COOLDOWN: Duration = Duration::from_secs(30);
    const MIN_MEDIAN_BPS: f64 = 128.0 * 1024.0;
    const MIN_ETA_SECS: f64 = 15.0;

    /// 重置当前连接的慢连接计时起点，用于新建连接或主动重连之后。
    fn reset_connection(&mut self) {
        self.streaming_since = None;
        self.slow_since = None;
    }
    /// 记录本连接已收到真实正文写入，作为慢连接评估的起始时刻。
    fn note_body_data(&mut self) {
        self.streaming_since.get_or_insert_with(Instant::now);
    }
    /// 检查本区间是否仍保有主动慢连接重连次数额度。
    fn can_reconnect(&self) -> bool {
        self.reconnects < Self::MAX_RECONNECTS
    }
    /// 评估当前区间是否持续显著落后于活跃同伴中位数且预计剩余耗时较长；满足冷却条件时消费一次重连额度。
    fn should_reconnect(
        &mut self,
        index: usize,
        plan: &dyn RangedPlan,
        client: &WriterClient,
    ) -> bool {
        if !self.can_reconnect() {
            return false;
        }
        if !plan.is_range_streaming(index) {
            // 排队等待配额、建连、等待响应头或重试退避期间一律暂停并重置计时。
            self.streaming_since = None;
            self.slow_since = None;
            return false;
        }
        let now = Instant::now();
        let started = *self.streaming_since.get_or_insert(now);
        if now.duration_since(started) < Self::MIN_STREAMING_AGE {
            self.slow_since = None;
            return false;
        }
        if self
            .last_reconnect
            .is_some_and(|last| now.duration_since(last) < Self::RECONNECT_COOLDOWN)
        {
            self.slow_since = None;
            return false;
        }
        let rates = client.active_range_rates();
        let Some(&(_, remaining, my_rate)) = rates.iter().find(|&&(i, _, _)| i == index) else {
            self.slow_since = None;
            return false;
        };
        let mut peers: Vec<f64> = rates
            .iter()
            .filter(|&&(i, _, _)| i != index)
            .filter_map(|&(_, _, rate)| rate.filter(|r| *r > 0.0))
            .collect();
        if peers.len() < 2 {
            self.slow_since = None;
            return false;
        }
        peers.sort_by(f64::total_cmp);
        let median = peers[peers.len() / 2];
        if median < Self::MIN_MEDIAN_BPS {
            self.slow_since = None;
            return false;
        }
        let current = my_rate.unwrap_or(0.0);
        let eta = remaining as f64 / current.max(1024.0);
        if current < median * 0.25 && eta > Self::MIN_ETA_SECS {
            let since = *self.slow_since.get_or_insert(now);
            if now.duration_since(since) >= Self::SLOW_SUSTAIN {
                self.slow_since = None;
                self.streaming_since = None;
                self.last_reconnect = Some(now);
                self.reconnects = self.reconnects.saturating_add(1);
                return true;
            }
        } else {
            self.slow_since = None;
        }
        false
    }
}

/// 跨预算重领等待期间的 RAII 守卫：保持计划槽位的退避快照可见，结束或取消时自动清理。
struct LeaseBackoffGuard {
    plan: Arc<dyn RangedPlan>,
    index: usize,
}
impl LeaseBackoffGuard {
    /// 登记指定区间在重领前的服务端退避快照与截止时间。
    fn enter(
        plan: Arc<dyn RangedPlan>,
        index: usize,
        snapshot: http::RetrySnapshot,
        deadline: Instant,
    ) -> Self {
        plan.set_range_backoff(index, Some((snapshot, deadline)));
        Self { plan, index }
    }
}
impl Drop for LeaseBackoffGuard {
    fn drop(&mut self) {
        self.plan.set_range_backoff(self.index, None);
    }
}

/// 只有次数或无进展重试预算耗尽才允许重新领取；等待预算超限（`WaitBudget`）、协议、来源变化和消费端错误一律直接终止。
fn budget_exhausted(error: &http::Error) -> bool {
    error.stage == http::Stage::Retry
        && matches!(
            error.failure,
            http::Failure::AttemptsExhausted | http::Failure::NoProgress
        )
}

/// 确认是否至少有一个同伴区间在近期（10 秒内）实际写入了新字节；
/// 排除仅收到响应头但无正文写入、仅预约排队或已过期的历史速率缓存。
fn has_progressing_peer(index: usize, client: &WriterClient) -> bool {
    const PEER_PROGRESS_WINDOW: Duration = Duration::from_secs(10);
    client.has_recent_peer_progress(index, PEER_PROGRESS_WINDOW)
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use opentdm_engine::{
        http::{ByteRange, RetrySnapshot},
        transfer::RangeStream,
        writer::{IoFailure, RangeProgress, WriteTarget},
    };
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    struct DummyPlan {
        streaming: bool,
    }
    impl RangedPlan for DummyPlan {
        fn size(&self) -> u64 {
            1024
        }
        fn identity_digest(&self) -> [u8; 32] {
            [0; 32]
        }
        fn resumable(&self) -> bool {
            true
        }
        fn ranges(&self) -> Vec<ByteRange> {
            vec![]
        }
        fn can_steal(&self) -> bool {
            false
        }
        fn apply_split(&self, _: &opentdm_engine::transfer::Split) {}
        fn connections(&self) -> u8 {
            16
        }
        fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)> {
            vec![("transferring", None)]
        }
        fn is_range_streaming(&self, _: usize) -> bool {
            self.streaming
        }
        fn open_range(
            &self,
            _: usize,
            _: u64,
            _: CancellationToken,
        ) -> BoxFuture<'_, http::Result<Box<dyn RangeStream>>> {
            unreachable!()
        }
    }

    struct SlowSyncTarget {
        bytes: Vec<u8>,
        sync_delay_ms: Arc<AtomicU64>,
    }
    impl WriteTarget for SlowSyncTarget {
        fn identity(&self) -> &str {
            "sync-batch-test"
        }
        fn actual_length(&mut self) -> std::result::Result<u64, IoFailure> {
            Ok(self.bytes.len() as u64)
        }
        fn write_at(&mut self, offset: u64, bytes: &[u8]) -> std::result::Result<(), IoFailure> {
            self.bytes[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
        fn sync_all(&mut self) -> std::result::Result<(), IoFailure> {
            let ms = self.sync_delay_ms.load(AtomicOrdering::Acquire);
            if ms > 0 {
                std::thread::sleep(Duration::from_millis(ms));
            }
            Ok(())
        }
    }

    /// 排队等待资源、建连、等待响应头或重试退避（`is_range_streaming == false`）绝不会被误判为慢连接。
    #[tokio::test]
    async fn non_streaming_phases_never_trigger_slow_reconnect() {
        let budget = BufferBudget::new(4, 16).unwrap();
        let target = SlowSyncTarget {
            bytes: vec![0; 64],
            sync_delay_ms: Arc::new(AtomicU64::new(0)),
        };
        let plan_writer = WriterPlan {
            task_id: "t".into(),
            generation: 1,
            source_identity: [1; 32],
            file_identity: "sync-batch-test".into(),
            total_size: 64,
            ranges: vec![RangeProgress {
                range: ByteRange { start: 0, end: 64 },
                written: 0,
            }],
        };
        let mut writer = Writer::start(target, plan_writer, budget).unwrap();
        let client = writer.client();
        let waiting_headers = DummyPlan { streaming: false };
        let mut monitor = SlowMonitor {
            streaming_since: Some(Instant::now() - Duration::from_secs(30)),
            slow_since: Some(Instant::now() - Duration::from_secs(20)),
            last_reconnect: None,
            reconnects: 0,
        };
        assert!(!monitor.should_reconnect(0, &waiting_headers, &client));
        assert!(monitor.streaming_since.is_none());
        assert!(monitor.slow_since.is_none());
        writer.finish_io().await.unwrap();
    }

    /// 单次严重同步（>=250ms）即使挡住 16 个写入回执也不得误报压力；
    /// 连续 3 个独立慢同步批次才按批次上报一次。
    #[tokio::test]
    async fn single_slow_sync_batch_never_trips_disk_pressure() {
        let budget = BufferBudget::new(4, 16).unwrap();
        let delay = Arc::new(AtomicU64::new(260));
        let target = SlowSyncTarget {
            bytes: vec![0; 64],
            sync_delay_ms: delay.clone(),
        };
        let plan_writer = WriterPlan {
            task_id: "t".into(),
            generation: 1,
            source_identity: [1; 32],
            file_identity: "sync-batch-test".into(),
            total_size: 64,
            ranges: vec![RangeProgress {
                range: ByteRange { start: 0, end: 64 },
                written: 0,
            }],
        };
        let mut writer = Writer::start(target, plan_writer, budget).unwrap();
        let client = writer.client();
        let coordinator = RunCoordinator::new();
        let fake_blocked_ack = WriteAck {
            generation: 1,
            range: 0,
            written: 16,
            total_written: 16,
            queue_wait: Duration::from_millis(300),
            write_io: Duration::from_millis(1),
            blocked_by_sync: true,
        };

        // 第 1 次 260ms 同步后连续收到 16 个受阻写回执，均不应误报磁盘压力。
        client.checkpoint().await.unwrap();
        for _ in 0..16 {
            assert!(!coordinator.observe_write(&fake_blocked_ack, &client));
        }

        // 第 2 次 260ms 同步仍不足 3 批，不报。
        client.checkpoint().await.unwrap();
        for _ in 0..4 {
            assert!(!coordinator.observe_write(&fake_blocked_ack, &client));
        }

        // 第 3 次连续 260ms 同步达到持续压力门槛：同一批次只上报 1 次，后续同批回执去重。
        client.checkpoint().await.unwrap();
        assert!(coordinator.observe_write(&fake_blocked_ack, &client));
        assert!(!coordinator.observe_write(&fake_blocked_ack, &client));

        // 即使 blocked_by_sync 为真，若写入本身的纯 write_io >= 40ms 连续 3 次，也必须独立触发纯写盘压力。
        let fresh_coordinator = RunCoordinator::new();
        let sync_and_slow_write = WriteAck {
            write_io: Duration::from_millis(50),
            ..fake_blocked_ack
        };
        delay.store(0, AtomicOrdering::Release);
        client.checkpoint().await.unwrap();
        assert!(!fresh_coordinator.observe_write(&sync_and_slow_write, &client));
        assert!(!fresh_coordinator.observe_write(&sync_and_slow_write, &client));
        assert!(fresh_coordinator.observe_write(&sync_and_slow_write, &client));
        writer.finish_io().await.unwrap();
    }

    /// 仅收到响应头但未实际写入新字节的同伴不得触发重试预算重领；真实写入新字节后才允许重领。
    #[tokio::test]
    async fn progressing_peer_requires_recent_actual_bytes_written() {
        let budget = BufferBudget::new(4, 16).unwrap();
        let target = SlowSyncTarget {
            bytes: vec![0; 64],
            sync_delay_ms: Arc::new(AtomicU64::new(0)),
        };
        let plan_writer = WriterPlan {
            task_id: "t".into(),
            generation: 1,
            source_identity: [1; 32],
            file_identity: "sync-batch-test".into(),
            total_size: 64,
            ranges: vec![
                RangeProgress {
                    range: ByteRange { start: 0, end: 32 },
                    written: 0,
                },
                RangeProgress {
                    range: ByteRange { start: 32, end: 64 },
                    written: 0,
                },
            ],
        };
        let mut writer = Writer::start(target, plan_writer, budget.clone()).unwrap();
        let client = writer.client();
        let cancel = CancellationToken::new();

        // 所有同伴尚未写入任何字节时，不允许重领。
        assert!(!has_progressing_peer(0, &client));

        // 只有本区间 0 自身写入，同伴 1 仍无写入：对区间 0 仍不允许重领。
        let mut b0 = budget.acquire(&cancel).await.unwrap();
        b0.bytes_mut()[..4].copy_from_slice(b"aaaa");
        b0.set_length(4).unwrap();
        client
            .write(
                WriteRequest {
                    generation: 1,
                    range: 0,
                    offset: 0,
                    buffer: b0,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(!has_progressing_peer(0, &client));

        // 同伴区间 1 实际写入部分新字节（尚未完成）后，对区间 0 允许重领。
        let mut b1 = budget.acquire(&cancel).await.unwrap();
        b1.bytes_mut()[..4].copy_from_slice(b"bbbb");
        b1.set_length(4).unwrap();
        client
            .write(
                WriteRequest {
                    generation: 1,
                    range: 1,
                    offset: 32,
                    buffer: b1,
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(has_progressing_peer(0, &client));

        // 同伴区间 1 写满剩余字节变为完成后（remaining == 0），不再视作“仍在进展”，对区间 0 不允许重领。
        for chunk in 0..2u64 {
            let mut rest = budget.acquire(&cancel).await.unwrap();
            let len = if chunk == 0 { 16 } else { 12 };
            rest.bytes_mut()[..len].fill(b'c');
            rest.set_length(len).unwrap();
            client
                .write(
                    WriteRequest {
                        generation: 1,
                        range: 1,
                        offset: 36 + chunk * 16,
                        buffer: rest,
                    },
                    &cancel,
                )
                .await
                .unwrap();
        }
        assert!(!has_progressing_peer(0, &client));
        writer.finish_io().await.unwrap();
    }
}
