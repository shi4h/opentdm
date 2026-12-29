use super::{
    batch::*,
    prepare::{self, ProbedAdd, Resources, ValidatedAdd},
    service::{Command, Reply},
    types::*,
};
use crate::{
    download::{PreparedDownload, RunError, RunReport},
    metadata::{self, Acceptance, TaskRow, Transition},
};
use futures_util::{future::BoxFuture, stream::FuturesUnordered, FutureExt, StreamExt};
use opentdm_engine::{
    http::{
        limit::{RequestLimiter, SampleContext, TaskLimiterMetrics},
        CancellationToken,
    },
    writer::{WriteSnapshot, WriterClient, WriterMetrics},
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    time::Instant,
};
use tokio::sync::watch;
mod batches;
mod files;
use batches::BatchEvent;
use files::FileJobs;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Verifying { renewal: bool },
    Starting,
    Running,
    Saving,
}
/// 单次采样输入：封装速度、并发、区间覆盖与拆分状态，用于精确判定尾部与峰值速度。
#[derive(Clone, Copy)]
struct TrackerSample {
    speed: u64,
    working: u8,
    incomplete: u8,
    total_ranges: u8,
    window: u8,
    resumable: bool,
    can_split: bool,
}

struct RunMetricsTracker {
    started_at: Instant,
    initial_written: u64,
    peak_speed: Option<u64>,
    active_samples: u64,
    active_sum: u64,
    peak_active: u8,
    max_incomplete: u8,
    tail_started_at: Option<Instant>,
    last_tail_ms: u64,
}
impl RunMetricsTracker {
    /// 初始化本轮下载的内存性能追踪器，记录启动时刻与起始已写字节数。
    fn new(initial_written: u64) -> Self {
        Self {
            started_at: Instant::now(),
            initial_written,
            peak_speed: None,
            active_samples: 0,
            active_sum: 0,
            peak_active: 0,
            max_incomplete: 0,
            tail_started_at: None,
            last_tail_ms: 0,
        }
    }
    /// 纳入一次周期采样，更新峰值速度、活跃并发均值以及严格界定后的尾部耗时。
    fn sample(&mut self, input: TrackerSample) {
        self.peak_speed = Some(self.peak_speed.map_or(input.speed, |p| p.max(input.speed)));
        self.active_samples = self.active_samples.saturating_add(1);
        self.active_sum = self.active_sum.saturating_add(u64::from(input.working));
        self.peak_active = self.peak_active.max(input.working);
        self.max_incomplete = self.max_incomplete.max(input.incomplete);
        let now = Instant::now();
        // 不可续传或单区间任务不存在多连接拖尾；多区间任务须已实际完成至少一个区间、
        // 且剩余区间少于当前有效并行规模（窗口与历史最大区间数的较小值）且不可继续拆分，才计为尾部。
        let effective_target = input
            .window
            .min(self.max_incomplete.max(input.total_ranges));
        let completed_some = input.total_ranges > input.incomplete;
        let in_tail = input.resumable
            && input.total_ranges > 1
            && completed_some
            && input.incomplete > 0
            && effective_target > 1
            && input.incomplete < effective_target
            && !input.can_split;
        if in_tail {
            let started = *self.tail_started_at.get_or_insert(now);
            self.last_tail_ms = now
                .duration_since(started)
                .as_millis()
                .min(u64::MAX as u128) as u64;
        } else if input.incomplete == 0 {
            if let Some(started) = self.tail_started_at.take() {
                self.last_tail_ms = now
                    .duration_since(started)
                    .as_millis()
                    .min(u64::MAX as u128) as u64;
            }
        } else {
            self.tail_started_at = None;
            self.last_tail_ms = 0;
        }
    }
    /// 任务结束前补算最后一段未满周期的新增字节吞吐，避免首包延迟较高的短任务峰值落为 0。
    fn record_final_segment(&mut self, written: u64, last_sample: Option<(Instant, u64)>) {
        let Some(current_peak) = self.peak_speed else {
            return;
        };
        let Some((last_time, last_written)) = last_sample else {
            return;
        };
        let delta = written.saturating_sub(last_written);
        if delta > 0 {
            let tail_speed = (delta as f64 / last_time.elapsed().as_secs_f64().max(0.001)) as u64;
            self.peak_speed = Some(current_peak.max(tail_speed));
        }
    }
    /// 聚合本轮耗时、吞吐、请求池、写入器与发布阶段指标，生成脱敏的性能摘要快照。
    fn snapshot(
        &self,
        written: u64,
        limiter: Option<TaskLimiterMetrics>,
        writer: Option<WriterMetrics>,
        range_rates: Vec<(usize, u64)>,
        finalize_ms: u64,
    ) -> TaskMetrics {
        let elapsed = self.started_at.elapsed();
        let elapsed_ms = elapsed.as_millis().min(u64::MAX as u128) as u64;
        let delta_bytes = written.saturating_sub(self.initial_written);
        let avg_speed = if elapsed_ms > 0 {
            (delta_bytes as f64 / elapsed.as_secs_f64().max(0.001)) as u64
        } else {
            0
        };
        let avg_active_connections = if self.active_samples > 0 {
            self.active_sum as f64 / self.active_samples as f64
        } else {
            0.0
        };
        let tail_ms = self.tail_started_at.map_or(self.last_tail_ms, |t| {
            t.elapsed().as_millis().min(u64::MAX as u128) as u64
        });
        let peak_speed = self.peak_speed.map(|p| p.max(avg_speed));
        let lim = limiter.unwrap_or_default();
        let wr = writer.unwrap_or_default();
        TaskMetrics {
            elapsed_ms,
            avg_speed,
            peak_speed,
            avg_active_connections,
            peak_active_connections: self.peak_active.max(lim.peak_connections),
            current_window: lim.current_window,
            effective_cap: lim.effective_cap,
            error_events: lim.error_events,
            status_429: lim.status_429,
            status_503: lim.status_503,
            disk_pressure_events: lim.disk_pressure_events,
            slow_reconnects: lim.slow_reconnects,
            ttfb_avg_ms: lim.ttfb_total_ms.checked_div(lim.ttfb_count).unwrap_or(0),
            ttfb_max_ms: lim.ttfb_max_ms,
            write_io_avg_us: wr.write_io_us.checked_div(wr.write_count).unwrap_or(0),
            write_io_max_us: wr.write_io_max_us,
            slow_write_count: wr.slow_write_count,
            queue_wait_avg_us: wr.queue_wait_us.checked_div(wr.write_count).unwrap_or(0),
            queue_wait_max_us: wr.queue_wait_max_us,
            sync_blocked_writes: wr.sync_blocked_writes,
            sync_count: wr.sync_count,
            sync_avg_us: wr.sync_total_us.checked_div(wr.sync_count).unwrap_or(0),
            sync_max_us: wr.sync_max_us,
            steal_count: wr.steal_count,
            steal_bytes: wr.steal_bytes,
            tail_ms,
            finalize_ms,
            rate_limited: lim.rate_limited,
            adjustments: lim.adjustments,
            range_rates,
        }
    }
}

struct Activity {
    _slot: Option<super::scheduling::Slot>,
    operation: u64,
    phase: Phase,
    cancel: CancellationToken,
    pause: bool,
    action: Option<Reply<()>>,
    pauses: Vec<Reply<()>>,
    plan: Option<std::sync::Arc<dyn opentdm_engine::transfer::RangedPlan>>,
    writer: Option<WriterClient>,
    tracker: Option<RunMetricsTracker>,
    sample: Option<(std::time::Instant, u64)>,
    progress: Option<watch::Receiver<WriteSnapshot>>,
    held: Option<Held>,
}
struct Held {
    run: PreparedDownload,
    report: RunReport,
}
struct Entry {
    view: TaskView,
    operation: u64,
    activity: Option<Activity>,
    metrics: Option<TaskMetrics>,
}
struct Submission {
    fingerprint: [u8; 32],
    replies: Vec<Reply<AddResult>>,
    cancel: CancellationToken,
}
enum QueueAction {
    Resume,
    Retry,
    Renew(RenewRequest),
}

enum PrepareJob {
    Add(ValidatedAdd, CancellationToken),
    Verify(String, u64, Option<RenewRequest>, CancellationToken),
    Start(String, u64, i64, u8, CancellationToken),
}
enum Prepared {
    Add(String, Result<Box<ProbedAdd>>),
    Verify(String, u64, Result<Option<Box<metadata::SourceChange>>>),
    Start(String, u64, Result<Box<PreparedDownload>>),
}
struct Finished {
    id: String,
    operation: u64,
    held: Held,
}
pub(super) struct Actor {
    resources: Resources,
    limiter: RequestLimiter,
    turns: u64,
    entries: BTreeMap<String, Entry>,
    queue: VecDeque<String>,
    submissions: HashMap<String, Submission>,
    waiting: VecDeque<PrepareJob>,
    preparing: FuturesUnordered<BoxFuture<'static, Prepared>>,
    running: FuturesUnordered<BoxFuture<'static, Finished>>,
    revisions: watch::Sender<u64>,
    revision: u64,
    dropped: CancellationToken,
    dropping: bool,
    closing: bool,
    close_failed: bool,
    stop_reply: Option<Reply<()>>,
    batch_waits: FuturesUnordered<BoxFuture<'static, BatchEvent>>,
    batch_adds: HashMap<[u8; 32], Vec<Reply<BatchAddResult>>>,
    control_batches: usize,
    sweep_cancelled: bool,
    files: FileJobs,
}
impl Actor {
    /// 服务启动只从已接受的 V2 元数据恢复投影，不执行任何来源探测或文件写入。
    pub async fn restore(
        resources: Resources,
        limiter: RequestLimiter,
        revisions: watch::Sender<u64>,
        dropped: CancellationToken,
    ) -> Result<Self> {
        let config = resources.metadata.scheduling(None)?.resolve().await?;
        Self::apply_limits(&resources, &limiter, config);
        resources.metadata.recover_task_states()?.resolve().await?;
        // An unavailable wallet keeps orphan markers until the next attempt; unrelated tasks can start.
        let _ = resources.metadata.reap_unused_ftp_logins()?.resolve().await;
        let mut entries = BTreeMap::new();
        let mut after = String::new();
        loop {
            let rows = resources.metadata.task_summaries(after)?.resolve().await?;
            if rows.is_empty() {
                break;
            }
            after = rows.last().unwrap().id.clone();
            for row in rows {
                entries.insert(
                    row.id.clone(),
                    Entry {
                        view: summary(row),
                        operation: 0,
                        activity: None,
                        metrics: None,
                    },
                );
            }
        }
        let files = FileJobs::restore(&entries);
        Ok(Self {
            turns: 0,
            resources,
            limiter,
            entries,
            queue: VecDeque::new(),
            submissions: HashMap::new(),
            waiting: VecDeque::new(),
            preparing: FuturesUnordered::new(),
            running: FuturesUnordered::new(),
            revisions,
            revision: 1,
            dropped,
            dropping: false,
            closing: false,
            close_failed: false,
            stop_reply: None,
            batch_waits: FuturesUnordered::new(),
            batch_adds: HashMap::new(),
            control_batches: 0,
            sweep_cancelled: false,
            files,
        })
    }
    /// 唯一事件循环裁决操作身份，所有网络／磁盘准备放到受管理 future，期间不持管理锁。
    pub async fn run(mut self, mut commands: tokio::sync::mpsc::Receiver<Command>) -> Result<()> {
        let wake = self.resources.metadata.admission.wake.clone();
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if self.sweep_cancelled {
                self.drain_cancelled_waiting().await;
            }
            self.schedule_files();
            self.schedule();
            if self.closing
                && self.waiting.is_empty()
                && self.preparing.is_empty()
                && self.running.is_empty()
                && self.batch_waits.is_empty()
                && self.files.idle()
            {
                let held = self.pending_save();
                let blocked = held > 0 || self.close_failed;
                if !blocked || self.dropping {
                    if let Some(reply) = self.stop_reply.take() {
                        reply.send(if !blocked {
                            Ok(())
                        } else {
                            Err(ServiceError::new(ErrorCode::SaveFailed))
                        });
                    }
                    return if !blocked {
                        Ok(())
                    } else {
                        Err(ServiceError::new(ErrorCode::SaveFailed))
                    };
                }
                if let Some(reply) = self.stop_reply.take() {
                    reply.send(Err(ServiceError::new(ErrorCode::SaveFailed)));
                }
            }
            tokio::select! {
                _=self.dropped.cancelled(),if !self.dropping=>{self.dropping=true;self.close(None).await;}
                command=commands.recv()=>{if let Some(command)=command{self.command(command).await;}else{self.dropping=true;self.close(None).await;}}
                prepared=self.preparing.next(),if !self.preparing.is_empty()=>{if let Some(prepared)=prepared{self.prepared(prepared).await;}}
                finished=self.running.next(),if !self.running.is_empty()=>{if let Some(finished)=finished{self.finished(finished).await;}}
                batch=self.batch_waits.next(),if !self.batch_waits.is_empty()=>{if let Some(batch)=batch{self.finish_batch(batch);}}
                event=self.files.running.next(),if !self.files.running.is_empty()=>{if let Some(event)=event{self.file_finished(event).await;}}
                _=wake.notified()=>{}
                _=tick.tick(),if self.active()>0=>{self.observe_progress().await;}
            }
        }
    }
    /// 等待四路准备的任务也必须可立即取消；否则后排暂停会被前排慢探测无限挡住。
    async fn drain_cancelled_waiting(&mut self) {
        self.sweep_cancelled = false;
        let mut retained = VecDeque::new();
        let jobs = std::mem::take(&mut self.waiting);
        for job in jobs {
            let cancel = match &job {
                PrepareJob::Add(_, cancel)
                | PrepareJob::Verify(_, _, _, cancel)
                | PrepareJob::Start(_, _, _, _, cancel) => cancel,
            };
            if !cancel.is_cancelled() {
                retained.push_back(job);
                continue;
            }
            // 从未进入准备的工作没有文件／网络责任，直接经原结果入口解除操作并答复所有等待者。
            let error = Err(ServiceError::new(ErrorCode::Cancelled));
            let event = match job {
                PrepareJob::Add(input, _) => {
                    Prepared::Add(input.key, Err(ServiceError::new(ErrorCode::Cancelled)))
                }
                PrepareJob::Verify(id, operation, _, _) => Prepared::Verify(id, operation, error),
                PrepareJob::Start(id, operation, _, _, _) => {
                    Prepared::Start(id, operation, Err(ServiceError::new(ErrorCode::Cancelled)))
                }
            };
            self.prepared(event).await;
        }
        self.waiting = retained;
    }
    fn apply_limits(resources: &Resources, limiter: &RequestLimiter, config: super::Scheduling) {
        let limits = opentdm_engine::http::limit::Limits {
            automatic: config.automatic,
            host: config.host,
            service: config.service,
            account: config.account,
            task: config.per_task,
            mechanical: config.mechanical,
        };
        limiter.configure(limits);
        resources.ftp_pool.configure(limits);
    }
    async fn scheduling(&mut self, update: Option<super::Scheduling>) -> Result<super::Scheduling> {
        if self.closing {
            return Err(ServiceError::new(ErrorCode::Closed));
        }
        if update.is_none() {
            return Ok(self.resources.metadata.admission.config());
        }
        let config = self
            .resources
            .metadata
            .scheduling(update)?
            .resolve()
            .await?;
        Self::apply_limits(&self.resources, &self.limiter, config);
        Ok(config)
    }
    /// 每四轮给最早入队者一次机会。准备、运行与保存失败共用同一任务槽。
    fn schedule(&mut self) {
        while !self.closing && !self.queue.is_empty() {
            let admission = &self.resources.metadata.admission;
            let available = admission.available();
            if !available.contains(&true) {
                break;
            }
            self.queue.retain(|id| {
                self.entries
                    .get(id)
                    .is_some_and(|entry| entry.view.state == "queued" && entry.activity.is_none())
            });
            let fifo = self.turns % 4 == 3;
            let next = self
                .queue
                .iter()
                .enumerate()
                .filter_map(|(index, id)| {
                    let view = &self.entries[id].view;
                    let rank = if fifo { 0 } else { 2 - view.priority };
                    available[view.protocol as usize].then_some((rank, index, view.protocol))
                })
                .min_by_key(|(rank, _, _)| *rank);
            let Some((_, index, protocol)) = next else {
                break;
            };
            let Some(slot) = admission.reserve(protocol) else {
                continue;
            };
            self.turns = self.turns.wrapping_add(1);
            let id = self.queue.remove(index).unwrap();
            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            if entry.view.state != "queued" || entry.activity.is_some() {
                continue;
            }
            entry.operation += 1;
            let operation = entry.operation;
            let cancel = CancellationToken::new();
            entry.view.operation = Some(Operation::Preparing);
            let connections = entry.view.connections.min(admission.config().per_task);
            entry.view.running_connections = Some(connections);
            entry.activity = Some(Activity {
                operation,
                _slot: Some(slot),
                phase: Phase::Starting,
                cancel: cancel.clone(),
                pause: false,
                action: None,
                pauses: Vec::new(),
                plan: None,
                writer: None,
                tracker: None,
                sample: None,
                progress: None,
                held: None,
            });
            self.waiting.push_back(PrepareJob::Start(
                id,
                operation,
                entry.view.generation as i64,
                connections,
                cancel,
            ));
            self.changed();
        }
        while self.preparing.len() < 4 {
            let Some(job) = self.waiting.pop_front() else {
                break;
            };
            let resources = self.resources.clone();
            self.preparing.push(
                async move {
                    match job {
                        PrepareJob::Add(input, cancel) => {
                            let key = input.key.clone();
                            Prepared::Add(
                                key,
                                prepare::probe_add(input, resources, cancel)
                                    .await
                                    .map(Box::new),
                            )
                        }
                        PrepareJob::Verify(id, operation, renewal, cancel) => {
                            let result =
                                prepare::verify_task(id.clone(), renewal, resources, cancel).await;
                            Prepared::Verify(id, operation, result)
                        }
                        PrepareJob::Start(id, operation, generation, connections, cancel) => {
                            let result = prepare::start_task(
                                id.clone(),
                                generation,
                                connections,
                                resources,
                                cancel,
                            )
                            .await;
                            Prepared::Start(id, operation, result.map(Box::new))
                        }
                    }
                }
                .boxed(),
            );
        }
    }
    /// 命令回执是明确的业务结果；失败不通过空列表或成功占位掩盖。
    async fn command(&mut self, command: Command) {
        match command {
            Command::AddBatch(input, reply) => self.add_batch(input, reply).await,
            Command::ControlBatch(input, reply) => self.control_batch(input, reply).await,
            Command::Cloud(input, reply) => self.add_validated(*input, reply).await,
            Command::Add(input, reply) => self.add(input, reply).await,
            Command::Pause(id, reply) => self.pause(&id, reply).await,
            Command::Resume(id, retry, reply) => self.resume(id, retry, reply),
            Command::Renew(request, reply) => {
                self.verify_for_queue(request.id.clone(), QueueAction::Renew(request), reply);
            }
            Command::Scheduling(update, reply) => reply.send(self.scheduling(update).await),
            Command::Connections(id, value, priority, reply) => {
                let result = self.connections(&id, value, priority).await;
                reply.send(result);
            }
            Command::List(reply) => reply.send(Ok(TaskSnapshot {
                revision: self.revision,
                tasks: self
                    .entries
                    .values()
                    .map(|entry| entry.view.clone())
                    .collect(),
            })),
            Command::Details(id, reply) => {
                let result = self.details(&id).await;
                reply.send(result);
            }
            Command::Resources(reply) => reply.send(Ok(ResourceSnapshot {
                active: self.active(),
                preparing: self.preparing.len(),
                submitting: self.submissions.len(),
                queued: self.queue.len(),
                pending_save: self.pending_save(),
                http: self.limiter.snapshot(),
                buffers: self.resources.budget.snapshot(),
            })),
            Command::Completion(id, reply) => {
                let result = self.completion(&id).await;
                reply.send(result);
            }
            Command::Stop(reply) => self.close(Some(reply)).await,
        }
    }
    /// 并发同提交共享一次准备；先查询持久索引，已接收／已删除请求不会重新探测或创建文件。
    async fn add(&mut self, input: AddRequest, reply: Reply<AddResult>) {
        let input = match prepare::validate(input) {
            Ok(input) => input,
            Err(error) => {
                reply.send(Err(error));
                return;
            }
        };
        self.add_validated(input, reply).await;
    }
    async fn add_validated(&mut self, input: ValidatedAdd, reply: Reply<AddResult>) {
        if let Some(existing) = self.submissions.get_mut(&input.key) {
            if existing.fingerprint == input.fingerprint {
                existing.replies.push(reply);
            } else {
                reply.send(Err(ServiceError::new(ErrorCode::IdentityConflict)));
            }
            return;
        }
        let previous = match self
            .resources
            .metadata
            .lookup_submission(input.key.clone(), input.fingerprint)
        {
            Ok(query) => query.resolve().await,
            Err(error) => Err(error),
        };
        match previous {
            Ok(Some(result)) => {
                reply.send(acceptance(result));
                return;
            }
            Err(error) => {
                reply.send(Err(error.into()));
                return;
            }
            Ok(None) => {}
        }
        // 退出期间也先确认持久回执；否则已接收提交重放会被错误解释成“没有创建”。
        if self.closing {
            reply.send(Err(ServiceError::new(ErrorCode::Closed)));
            return;
        }
        let cancel = CancellationToken::new();
        self.submissions.insert(
            input.key.clone(),
            Submission {
                fingerprint: input.fingerprint,
                replies: vec![reply],
                cancel: cancel.clone(),
            },
        );
        self.waiting.push_back(PrepareJob::Add(input, cancel));
    }
    fn resume(&mut self, id: String, retry: bool, reply: Reply<()>) {
        let action = if retry {
            QueueAction::Retry
        } else {
            QueueAction::Resume
        };
        self.verify_for_queue(id, action, reply);
    }
    /// 继续、重试与换链共用四路准备额度、取消令牌及删除屏障。
    fn verify_for_queue(&mut self, id: String, action: QueueAction, reply: Reply<()>) {
        if self.closing {
            reply.send(Err(ServiceError::new(ErrorCode::Closed)));
            return;
        }
        let Some(entry) = self.entries.get_mut(&id) else {
            reply.send(Err(ServiceError::new(ErrorCode::NotFound)));
            return;
        };
        let state = entry.view.state.as_str();
        if matches!(action, QueueAction::Retry)
            && state == "finalizing"
            && entry.view.error.is_some()
        {
            self.retry_publication(id, reply);
            return;
        }
        let allowed = match &action {
            QueueAction::Resume => state == "paused",
            QueueAction::Retry => state == "failed",
            QueueAction::Renew(request) => {
                matches!(state, "paused" | "failed")
                    && entry.view.plain_http
                    && request.generation == entry.view.generation
            }
        };
        if entry.activity.is_some() || !allowed {
            reply.send(Err(ServiceError::new(ErrorCode::InvalidState)));
            return;
        }
        let renewal = match action {
            QueueAction::Renew(request) => Some(request),
            _ => None,
        };
        entry.operation += 1;
        let operation = entry.operation;
        let cancel = CancellationToken::new();
        entry.view.operation = Some(Operation::Preparing);
        entry.activity = Some(Activity {
            operation,
            _slot: None,
            phase: Phase::Verifying {
                renewal: renewal.is_some(),
            },
            cancel: cancel.clone(),
            pause: false,
            action: Some(reply),
            pauses: Vec::new(),
            plan: None,
            writer: None,
            tracker: None,
            sample: None,
            progress: None,
            held: None,
        });
        self.waiting
            .push_back(PrepareJob::Verify(id, operation, renewal, cancel));
        self.changed();
    }
    /// 暂停准备／运行都先取消生产；只有实际保存与终态提交成功后才答复等待者。
    async fn pause(&mut self, id: &str, reply: Reply<()>) {
        let Some(entry) = self.entries.get_mut(id) else {
            reply.send(Err(ServiceError::new(ErrorCode::NotFound)));
            return;
        };
        if let Some(activity) = &mut entry.activity {
            self.sweep_cancelled = true;
            activity.pause = true;
            activity.cancel.cancel();
            activity.pauses.push(reply);
            entry.view.operation = Some(Operation::Saving);
            if let Some(held) = activity.held.take() {
                let operation = activity.operation;
                self.retry_save(id.to_owned(), operation, held);
            }
            self.changed();
            return;
        }
        if entry.view.state == "paused" {
            reply.send(Ok(()));
            return;
        }
        if entry.view.state != "queued"
            && !(entry.view.state == "downloading"
                && entry.view.error == Some(ErrorCode::SaveFailed))
        {
            reply.send(Err(ServiceError::new(ErrorCode::InvalidState)));
            return;
        }
        self.queue.retain(|queued| queued != id);
        let result = self.persist_current(id, "paused", None).await.map(|_| ());
        if result.is_err() {
            self.entries.get_mut(id).unwrap().view.error = Some(ErrorCode::SaveFailed);
        }
        reply.send(result);
    }
    /// 连接偏好写库后才更新投影，本轮实际配置由 begin_execution 固定。
    async fn connections(&mut self, id: &str, value: u8, priority: Option<u8>) -> Result<()> {
        if self.closing {
            return Err(ServiceError::new(ErrorCode::Closed));
        }
        let cloud = self
            .entries
            .get(id)
            .is_some_and(|e| e.view.provider.is_some());
        if priority.is_some_and(|p| p > 2) || !(1..=if cloud { 48 } else { 32 }).contains(&value) {
            return Err(ServiceError {
                code: ErrorCode::InvalidInput,
                field: Some("connections"),
            });
        }
        self.resources
            .metadata
            .set_task_connections(id.to_owned(), value, priority)?
            .resolve()
            .await?;
        let view = &mut self
            .entries
            .get_mut(id)
            .ok_or(ServiceError::new(ErrorCode::NotFound))?
            .view;
        view.connections = value;
        if let Some(priority) = priority {
            view.priority = priority;
            self.limiter.priority(id, priority);
            self.resources.ftp_pool.priority(id, priority);
        }
        self.changed();
        Ok(())
    }
    /// 详情只查询一个任务的区间，保持与当前列表相同的 revision。
    async fn details(&self, id: &str) -> Result<TaskDetails> {
        let entry = self
            .entries
            .get(id)
            .ok_or(ServiceError::new(ErrorCode::NotFound))?;
        let task = entry.view.clone();
        let metrics = entry.metrics.clone();
        let ranges = self
            .resources
            .metadata
            .read_ranges(id.to_owned())?
            .resolve()
            .await?;
        Ok(TaskDetails {
            revision: self.revision,
            task,
            ranges,
            metrics,
        })
    }
    /// 完成候选保留工作身份并要求 finalizing；此票不执行物理发布，也不把满字节改成 completed。
    async fn completion(&self, id: &str) -> Result<CompletionCandidate> {
        let row = self
            .resources
            .metadata
            .task_row(id.to_owned())?
            .resolve()
            .await?;
        if row.state != "finalizing" || row.saved != row.total {
            return Err(ServiceError::new(ErrorCode::InvalidState));
        }
        let runtime = row
            .runtime
            .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?;
        Ok(CompletionCandidate {
            id: row.id,
            generation: row.generation as u64,
            directory: runtime.directory.into(),
            work: runtime
                .work
                .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?,
            source_identity: row.source_identity,
        })
    }
    /// 只有匹配操作身份的准备结果能推进状态，迟到结果不得复活已暂停或被替换的操作。
    async fn prepared(&mut self, event: Prepared) {
        match event {
            Prepared::Add(key, result) => {
                self.accept_prepared(key, result.map(|value| *value)).await
            }
            Prepared::Verify(id, operation, result) => self.verified(id, operation, result).await,
            Prepared::Start(id, operation, result) => {
                self.started(id, operation, result.map(|value| *value))
                    .await
            }
        }
    }
    /// 目标预约与接收在同一事务落盘后才发 ID；回执丢失只影响调用者，不撤销任务。
    async fn accept_prepared(&mut self, key: String, result: Result<ProbedAdd>) {
        let Some(submission) = self.submissions.remove(&key) else {
            return;
        };
        let result = if self.closing {
            Err(ServiceError::new(ErrorCode::Closed))
        } else {
            match result {
                Err(error) => Err(error),
                Ok(prepared) => {
                    let input = prepared.input;
                    let task_id = format!("t{}", uuid::Uuid::new_v4().simple());
                    let login = prepared.source.login();
                    let has_login = login.is_some();
                    let saved = match login {
                        None => Ok(()),
                        Some((user, secret)) => match self.resources.metadata.save_ftp_login(
                            task_id.clone(),
                            user,
                            secret,
                        ) {
                            Ok(pending) => pending.resolve().await,
                            Err(error) => Err(error),
                        },
                    };
                    let registration = metadata::Registration {
                        cloud: input.cloud.map(|binding| *binding),
                        hls_segments: match &prepared.source {
                            super::prepare::Origin::Hls(source) => Some(source.segment_lengths()),
                            _ => None,
                        },
                        submission: metadata::Submission {
                            key: input.key,
                            fingerprint: input.fingerprint,
                            task_id,
                            source_identity: prepared.source.identity_digest(),
                            source_locator: prepared.source.locator(&input.url),
                            target_path: input
                                .directory
                                .join(&prepared.filename)
                                .to_string_lossy()
                                .into_owned(),
                            connections: input.connections,
                        },
                        directory: input.directory.to_string_lossy().into_owned(),
                        filename: prepared.filename,
                        target_key: prepared.target_key,
                        directory_identity: prepared.target.identity().clone(),
                        total: prepared.source.size(),
                    };
                    let received = match saved
                        .and_then(|_| self.resources.metadata.register_task(registration))
                    {
                        Ok(pending) => match pending.resolve().await {
                            Ok((accepted, task)) => {
                                // 接收事务直接返回已提交投影，不能在提交后的第二次读取失败时丢失调度登记。
                                if let Some(row) = task {
                                    if !self.entries.contains_key(&row.id) {
                                        if row.state == "queued" {
                                            self.queue.push_back(row.id.clone());
                                        }
                                        self.entries.insert(
                                            row.id.clone(),
                                            Entry {
                                                view: TaskView {
                                                    resumable: Some(prepared.source.can_resume()),
                                                    ..view(&row)
                                                },
                                                operation: 0,
                                                activity: None,
                                                metrics: None,
                                            },
                                        );
                                        self.changed();
                                    }
                                }
                                acceptance(accepted)
                            }
                            Err(error) => Err(error.into()),
                        },
                        Err(error) => Err(error.into()),
                    };
                    // 接收失败或命中已有重复提交时，本次临时 task_id 未入 tasks 表，立即清理孤儿凭据。
                    if has_login
                        && !matches!(
                            received,
                            Ok(AddResult {
                                duplicate: false,
                                ..
                            })
                        )
                    {
                        if let Ok(pending) = self.resources.metadata.reap_unused_ftp_logins() {
                            let _ = pending.resolve().await;
                        }
                    }
                    received
                }
            }
        };
        for (index, reply) in submission.replies.into_iter().enumerate() {
            let mut receipt = result.clone();
            if index > 0 {
                if let Ok(accepted) = &mut receipt {
                    accepted.duplicate = true;
                }
            }
            reply.send(receipt);
        }
    }
    /// 验证成功只入队；准备期间被暂停时，取消继续回执但确认任务仍可靠暂停。
    async fn verified(
        &mut self,
        id: String,
        operation: u64,
        result: Result<Option<Box<metadata::SourceChange>>>,
    ) {
        let Some(mut activity) = self.take_activity(&id, operation) else {
            return;
        };
        if self.files.removing.contains_key(&id) {
            self.release_removal(&id, activity.action.take(), &mut activity.pauses);
            return;
        }
        let pause = activity.pause || self.closing;
        let outcome = if pause {
            // 只读恢复尚未改变持久暂停或失败事实；取消准备无需覆盖原状态与诊断，更不能因新保存故障伪称失去旧断点。
            if matches!(self.entries[&id].view.state.as_str(), "paused" | "failed") {
                self.entries.get_mut(&id).unwrap().view.operation = None;
                Ok(())
            } else {
                let saved = self.persist_current(&id, "paused", None).await.map(|_| ());
                if saved.is_err() && self.closing {
                    self.close_failed = true;
                    if let Some(entry) = self.entries.get_mut(&id) {
                        entry.view.operation = None;
                    }
                }
                saved
            }
        } else {
            let queued = match result {
                Ok(Some(change)) => self.commit_renewal(*change).await,
                Ok(None) => self.persist_current(&id, "queued", None).await.map(|_| ()),
                Err(error) => Err(error),
            };
            match &queued {
                Ok(()) => self.queue.push_back(id.clone()),
                Err(error) => {
                    if let Some(entry) = self.entries.get_mut(&id) {
                        entry.view.operation = None;
                        // 候选地址的错误由换链窗口展示，原任务继续显示自己的诊断。
                        if matches!(activity.phase, Phase::Verifying { renewal: false }) {
                            entry.view.error = Some(error.code);
                        }
                    }
                }
            }
            queued
        };
        if let Some(reply) = activity.action.take() {
            reply.send(if pause {
                Err(ServiceError::new(ErrorCode::Cancelled))
            } else {
                outcome.clone()
            });
        }
        for reply in activity.pauses {
            reply.send(outcome.clone());
        }
        self.changed();
    }
    /// 只在准备结果通过操作代次和取消检查后才交给元数据线程。
    async fn commit_renewal(&mut self, change: metadata::SourceChange) -> Result<()> {
        let resumable = change.source.can_resume();
        let row = self
            .resources
            .metadata
            .renew_source(change)?
            .resolve()
            .await?;
        self.replace_view(&row);
        if let Some(entry) = self.entries.get_mut(&row.id) {
            entry.view.resumable = Some(resumable);
        }
        Ok(())
    }
    /// 真正运行前重新核对来源与文件，准备阶段占用同一个活动槽位，不能在此额外扩容。
    async fn started(&mut self, id: String, operation: u64, result: Result<PreparedDownload>) {
        if result.is_err() || self.files.removing.contains_key(&id) {
            self.limiter.finish(&id);
            self.resources.ftp_pool.finish(&id);
        }
        let Some(mut activity) = self.take_activity(&id, operation) else {
            return;
        };
        if self.files.removing.contains_key(&id) {
            // 创建／绑定已结束，尚未生产正文；关闭独占写者后才允许删除。
            if let Ok(mut run) = result {
                drop(run.finish_io().await);
            }
            self.release_removal(&id, activity.action.take(), &mut activity.pauses);
            return;
        }
        match result {
            Ok(mut run) => {
                if let Ok(row) = self.row(&id).await {
                    self.replace_view(&row);
                }
                activity.phase = Phase::Running;
                activity.plan = Some(run.observed_plan());
                let progress = run.watch_written();
                let initial_written = progress.borrow().written;
                let started_at = Instant::now();
                activity.writer = Some(run.writer_client());
                activity.tracker = Some(RunMetricsTracker::new(initial_written));
                // 使用启动时刻与初始已写字节作为首次采样基线，避免只经历一次采样的短任务峰值落为 0。
                activity.sample = Some((started_at, initial_written));
                activity.progress = Some(progress);
                let cancel = activity.cancel.clone();
                if activity.pause || self.closing {
                    cancel.cancel();
                }
                self.entries.get_mut(&id).unwrap().activity = Some(activity);
                let identity = id.clone();
                self.running.push(
                    async move {
                        let report = run.run(&cancel).await;
                        Finished {
                            id: identity,
                            operation,
                            held: Held { run, report },
                        }
                    }
                    .boxed(),
                );
            }
            Err(error) => {
                let pause = activity.pause || self.closing;
                let outcome = self
                    .persist_current(
                        &id,
                        if pause { "paused" } else { "failed" },
                        if pause { None } else { Some(error.code) },
                    )
                    .await
                    .map(|_| ());
                for reply in activity.pauses {
                    reply.send(outcome.clone());
                }
                if outcome.is_err() {
                    // 创建或准备后的状态保存失败仍显示真实持久状态，后续暂停可重试，不丢创建责任。
                    if let Ok(row) = self.row(&id).await {
                        self.replace_view(&row);
                    }
                    let entry = self.entries.get_mut(&id).unwrap();
                    entry.view.error = Some(ErrorCode::SaveFailed);
                    entry.view.operation = Some(Operation::Saving);
                    if self.closing {
                        self.close_failed = true;
                    }
                }
            }
        }
        self.changed();
    }
    /// 停止结果先核对保存，再提交 paused／failed／finalizing；保存失败保留运行器和文件锁。
    async fn finished(&mut self, event: Finished) {
        let Some(mut activity) = self.take_activity(&event.id, event.operation) else {
            self.limiter.finish(&event.id);
            self.resources.ftp_pool.finish(&event.id);
            return;
        };
        let mut held = event.held;
        // 在请求池清理任务反馈前采集最终内存性能摘要。
        if let Some(entry) = self.entries.get_mut(&event.id) {
            if let Some(tracker) = activity.tracker.as_mut() {
                let pool = if matches!(entry.view.protocol, super::scheduling::Protocol::Ftp) {
                    &self.resources.ftp_pool
                } else {
                    &self.limiter
                };
                let written = activity
                    .progress
                    .as_ref()
                    .map_or(entry.view.written_bytes, |p| p.borrow().written);
                tracker.record_final_segment(written, activity.sample);
                let writer_metrics = activity.writer.as_ref().map(WriterClient::metrics);
                let finalize_ms = entry.metrics.as_ref().map_or(0, |m| m.finalize_ms);
                entry.metrics = Some(tracker.snapshot(
                    written,
                    pool.task_metrics(&event.id),
                    writer_metrics,
                    Vec::new(),
                    finalize_ms,
                ));
            }
        }
        self.limiter.finish(&event.id);
        self.resources.ftp_pool.finish(&event.id);
        if self.files.removing.contains_key(&event.id) {
            // 删除代次拒绝本轮最后的检查点是预期结果，但实际写线程必须先退出。
            drop(held.run.finish_io().await);
            self.release_removal(&event.id, activity.action.take(), &mut activity.pauses);
            return;
        }
        let fatal_write = matches!(
            &held.report.transfer,
            Err(RunError::Writer(opentdm_engine::writer::Error::Write(_)))
        );
        if held.report.saved.is_err() && !fatal_write {
            self.hold_failed_save(&event.id, activity, held);
            return;
        }
        let pause = activity.pause || self.closing;
        let failure = held
            .report
            .transfer
            .as_ref()
            .err()
            .map(|error| prepare::run_error(error.clone()).code);
        // 将失败发生瞬间的引擎事实与同次状态事务保存；后续重试不反向改写历史次数。
        if !pause {
            if let (Err(RunError::Http(error)), Some(code)) = (&held.report.transfer, failure) {
                self.entries.get_mut(&event.id).unwrap().view.diagnostic = Some(
                    FailureFacts::capture(error, held.run.observed_plan().as_ref(), code),
                );
            }
        }
        let state = if fatal_write {
            "failed"
        } else if pause {
            "paused"
        } else if failure.is_some() {
            "failed"
        } else {
            "finalizing"
        };
        let result = self
            .persist_current(
                &event.id,
                state,
                if fatal_write {
                    Some(ErrorCode::FileFailed)
                } else if pause {
                    None
                } else {
                    failure
                },
            )
            .await;
        if result.is_err() {
            self.hold_failed_save(&event.id, activity, held);
            return;
        }
        // 状态代次已提升，旧证明不能再提交；再等待写线程退出释放工作句柄，才发暂停成功回执。
        let closed = held
            .run
            .finish_io()
            .await
            .map(|_| ())
            .map_err(prepare::run_error);
        for reply in activity.pauses.drain(..) {
            reply.send(if fatal_write {
                Err(ServiceError::new(ErrorCode::FileFailed))
            } else {
                closed.clone()
            });
        }
        if let Err(error) = closed {
            self.entries.get_mut(&event.id).unwrap().view.error = Some(error.code);
        } else if state == "finalizing" {
            self.files.queue.push_back((event.id, false));
        }
        self.changed();
    }
    /// 失败保存仍占活动槽位，避免反复失败创建无限写者；用户再次暂停或停止会重试保存。
    fn hold_failed_save(&mut self, id: &str, mut activity: Activity, held: Held) {
        for reply in activity.pauses.drain(..) {
            reply.send(Err(ServiceError::new(ErrorCode::SaveFailed)));
        }
        activity.phase = Phase::Saving;
        activity.held = Some(held);
        let entry = self.entries.get_mut(id).unwrap();
        entry.view.operation = Some(Operation::Saving);
        entry.view.error = Some(ErrorCode::SaveFailed);
        entry.activity = Some(activity);
        self.changed();
    }
    /// 保存重试只调用已停止运行器，不重新探测、联网或另建任务。
    fn retry_save(&mut self, id: String, operation: u64, mut held: Held) {
        self.running.push(
            async move {
                held.report.saved = held.run.retry_save().await;
                Finished {
                    id,
                    operation,
                    held,
                }
            }
            .boxed(),
        );
    }
    /// 关闭入口先停止补位并取消准备／网络，保存失败返回错误且保留服务，不提供强退回执。
    async fn close(&mut self, reply: Option<Reply<()>>) {
        if self.stop_reply.is_some() {
            if let Some(reply) = reply {
                reply.send(Err(ServiceError::new(ErrorCode::Busy)));
            }
            return;
        }
        self.stop_reply = reply;
        self.closing = true;
        self.sweep_cancelled = true;
        self.close_failed = false;
        // 退出也重试曾失败的文件终态事务。失败时保留服务与实例锁，下一次确认可以再保存。
        let pending_files: Vec<_> = self
            .entries
            .values()
            .filter(|e| e.view.error == Some(ErrorCode::SaveFailed))
            .map(|e| (e.view.id.clone(), e.view.state.clone()))
            .collect();
        for (id, state) in pending_files {
            let reply = Reply::callback(|_| {});
            if state == "finalizing" {
                self.retry_publication(id, reply);
            } else if state == "removing" {
                self.remove(&id, reply).await;
            }
        }
        for submission in self.submissions.values() {
            submission.cancel.cancel();
        }
        let ids: Vec<_> = self.entries.keys().cloned().collect();
        let mut retries = Vec::new();
        for id in ids {
            let entry = self.entries.get_mut(&id).unwrap();
            if let Some(activity) = &mut entry.activity {
                activity.pause = true;
                activity.cancel.cancel();
                if let Some(held) = activity.held.take() {
                    retries.push((id.clone(), activity.operation, held));
                }
            } else if entry.view.state == "downloading"
                && self.persist_current(&id, "paused", None).await.is_err()
            {
                self.close_failed = true;
                self.entries.get_mut(&id).unwrap().view.error = Some(ErrorCode::SaveFailed);
            }
        }
        // 排队任务尚无写入所有者，统一事务即可冻结补位；实际运行者仍逐项等待保存结果。
        let paused = match self.resources.metadata.pause_queued_tasks() {
            Ok(pending) => pending.resolve().await,
            Err(error) => Err(error),
        };
        match paused {
            Ok(rows) => {
                for (id, generation) in rows {
                    if let Some(entry) = self.entries.get_mut(&id) {
                        if entry.activity.is_none() {
                            entry.view.state = "paused".into();
                            entry.view.generation = generation;
                            entry.view.operation = None;
                            entry.view.running_connections = None;
                        }
                    }
                }
            }
            Err(_) => {
                self.close_failed = true;
                for entry in self
                    .entries
                    .values_mut()
                    .filter(|entry| entry.view.state == "queued")
                {
                    entry.view.error = Some(ErrorCode::SaveFailed);
                }
            }
        }
        self.queue.clear();
        for (id, operation, held) in retries {
            self.retry_save(id, operation, held);
        }
        self.changed();
    }
    /// 操作身份不符时只丢弃迟到结果，不改当前任务；正常流程保留 activity 到所有真实工作结束。
    fn take_activity(&mut self, id: &str, operation: u64) -> Option<Activity> {
        let entry = self.entries.get_mut(id)?;
        if entry.activity.as_ref()?.operation != operation {
            return None;
        }
        entry.activity.take()
    }
    /// 内部读取仍通过元数据单写者，不向调度器暴露 SQLite 连接。
    async fn row(&self, id: &str) -> Result<TaskRow> {
        Ok(self
            .resources
            .metadata
            .task_row(id.to_owned())?
            .resolve()
            .await?)
    }
    /// 停止后的运行代次可能已因完整重下更新，提交终态时重新读取当前持久代次。
    async fn persist_current(
        &mut self,
        id: &str,
        state: &'static str,
        error: Option<ErrorCode>,
    ) -> Result<TaskRow> {
        let row = self.row(id).await?;
        self.transition(id, row.generation, state, error).await
    }
    /// 只有事务成功才替换内存状态，保存失败不把任务投影为已暂停或完成。
    async fn transition(
        &mut self,
        id: &str,
        generation: i64,
        state: &'static str,
        error: Option<ErrorCode>,
    ) -> Result<TaskRow> {
        let row = self
            .resources
            .metadata
            .transition_task(Transition {
                id: id.into(),
                generation,
                state,
                error: self
                    .entries
                    .get(id)
                    .and_then(|e| e.view.diagnostic.as_ref())
                    .filter(|f| Some(f.0) == error)
                    .map(|f| serde_json::to_string(f).expect("固定诊断字段"))
                    .or_else(|| stored_error(error)),
            })?
            .resolve()
            .await?;
        self.replace_view(&row);
        self.changed();
        Ok(row)
    }
    /// 持久状态更新保留下一轮偏好，但不沿用旧的瞬时进度或过期操作提示。
    fn replace_view(&mut self, row: &TaskRow) {
        if let Some(entry) = self.entries.get_mut(&row.id) {
            let resumable = entry.view.resumable;
            entry.view = view(row);
            entry.view.resumable = resumable;
        }
    }
    /// 仅活动时采样写者状态；空闲没有常驻轮询或无意义 revision 增长。
    async fn observe_progress(&mut self) {
        let mut changed = false;
        let ids: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry
                    .activity
                    .as_ref()
                    .is_some_and(|activity| activity.progress.is_some())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let durable = match self.resources.metadata.read_task_progress(id.clone()) {
                Ok(pending) => pending.resolve().await.ok(),
                Err(_) => None,
            };
            let entry = self.entries.get_mut(&id).unwrap();
            // 同一个采样窗口观察写盘速度和真实区间槽，静止传输也要将旧速度降到零。
            if let Some(activity) = entry.activity.as_mut() {
                if let (Some(plan), Some(progress)) = (&activity.plan, &activity.progress) {
                    let activities = plan.range_activity();
                    let chunks: Vec<_> = activities.iter().map(|(state, _)| *state).collect();
                    let mut backoff = (0, 0, 0, 0);
                    for (_, retry) in activities {
                        if let Some(retry) = retry {
                            backoff.0 += 1;
                            backoff.1 = retry.attempts + 1;
                            backoff.2 = retry.attempt_limit;
                            backoff.3 = retry.next_wait.as_secs();
                        }
                    }
                    changed |= entry.view.chunks != chunks || entry.view.backoff != backoff;
                    let pool = if matches!(entry.view.protocol, super::scheduling::Protocol::Ftp) {
                        &self.resources.ftp_pool
                    } else {
                        &self.limiter
                    };
                    let reserved = chunks.iter().filter(|s| **s == "transferring").count() as u8;
                    // FTP、HLS 的区间预约覆盖整个工作期，包括等待协议池的时间。
                    let working = match entry.view.protocol {
                        super::scheduling::Protocol::Ftp | super::scheduling::Protocol::Hls => {
                            reserved.min(pool.task_transfers(&id))
                        }
                        _ => reserved,
                    };
                    let waiting = reserved - working
                        + chunks.iter().filter(|s| **s == "waitingResource").count() as u8;
                    entry.view.chunks = chunks;
                    entry.view.backoff = backoff;
                    let resumable = plan.resumable();
                    let written = progress.borrow().written;
                    let now = std::time::Instant::now();
                    let speed =
                        activity
                            .sample
                            .replace((now, written))
                            .map_or(0, |(time, prior)| {
                                (written.saturating_sub(prior) as f64
                                    / now.duration_since(time).as_secs_f64().max(0.001))
                                    as u64
                            });
                    changed |= (
                        entry.view.working,
                        entry.view.waiting,
                        entry.view.speed,
                        entry.view.resumable,
                    ) != (working, waiting, speed, Some(resumable));
                    let incomplete_ranges = activity
                        .writer
                        .as_ref()
                        .map_or(0, |w| w.incomplete_ranges().min(u8::MAX as usize) as u8);
                    let rate_limit_bps =
                        u64::from(self.resources.metadata.admission.rate()).saturating_mul(1024);
                    pool.sample_with(
                        &id,
                        SampleContext {
                            speed,
                            retrying_ranges: backoff.0,
                            incomplete_ranges,
                            rate_limit_bps,
                        },
                    );
                    if let Some(tracker) = activity.tracker.as_mut() {
                        let lim = pool.task_metrics(&id);
                        let current_window = lim.as_ref().map_or(working, |m| m.current_window);
                        let total_ranges = plan.ranges().len().min(u8::MAX as usize) as u8;
                        let can_split = plan.can_steal()
                            && activity.writer.as_ref().is_some_and(|w| {
                                w.active_range_rates().iter().any(|&(_, rem, _)| {
                                    rem >= opentdm_engine::writer::MIN_STEAL_REMAINING
                                })
                            });
                        tracker.sample(TrackerSample {
                            speed,
                            working,
                            incomplete: incomplete_ranges,
                            total_ranges,
                            window: current_window,
                            resumable,
                            can_split,
                        });
                        let writer_metrics = activity.writer.as_ref().map(WriterClient::metrics);
                        let range_rates = activity
                            .writer
                            .as_ref()
                            .map(|w| {
                                w.active_range_rates()
                                    .into_iter()
                                    .map(|(idx, _, rate)| (idx, rate.unwrap_or(0.0) as u64))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let finalize_ms = entry.metrics.as_ref().map_or(0, |m| m.finalize_ms);
                        entry.metrics = Some(tracker.snapshot(
                            written,
                            lim,
                            writer_metrics,
                            range_rates,
                            finalize_ms,
                        ));
                    }
                    entry.view.working = working;
                    entry.view.waiting = waiting;
                    entry.view.speed = speed;
                    entry.view.resumable = Some(resumable);
                }
            }
            if let Some(progress) = entry
                .activity
                .as_ref()
                .and_then(|activity| activity.progress.as_ref())
            {
                let current = progress.borrow();
                // 失效事务先于写者代次更新，短暂窗口不能把旧响应字节显示成新代次有效进度。
                let (generation, saved) =
                    durable.unwrap_or((entry.view.generation, entry.view.saved_bytes));
                let written = if current.generation < generation {
                    saved
                } else {
                    current.written
                };
                let generation = generation
                    .max(current.generation)
                    .max(entry.view.generation);
                if entry.view.written_bytes != written
                    || entry.view.saved_bytes != saved
                    || entry.view.generation != generation
                {
                    entry.view.written_bytes = written;
                    entry.view.saved_bytes = saved;
                    entry.view.generation = generation;
                    changed = true;
                }
            }
        }
        if changed {
            self.changed();
        }
    }
    /// 活动槽位包括开始准备和保存失败责任，不包括普通新增／恢复的只读准备。
    fn active(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| {
                entry
                    .activity
                    .as_ref()
                    .is_some_and(|activity| !matches!(activity.phase, Phase::Verifying { .. }))
            })
            .count()
    }
    /// 只有保留运行器等待保存重试的任务计为 pending_save。
    fn pending_save(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| {
                entry
                    .activity
                    .as_ref()
                    .is_some_and(|activity| activity.held.is_some())
            })
            .count()
    }
    /// 主动读取和 watch 使用同一版本序列，终态也立即发布，具体 UI 推送节流由桌面层接入。
    fn changed(&mut self) {
        self.revision = self.revision.checked_add(1).expect("任务版本未耗尽");
        self.revisions.send_replace(self.revision);
    }
}
/// 已删除提交不能恢复任务；已接收的重复请求只确认原 ID，不触发新调度。
fn acceptance(result: Acceptance) -> Result<AddResult> {
    match result {
        Acceptance::Accepted(id) => Ok(AddResult {
            id,
            duplicate: false,
        }),
        Acceptance::Existing(id) => Ok(AddResult {
            id,
            duplicate: true,
        }),
        Acceptance::Deleted(_) => Err(ServiceError::new(ErrorCode::Deleted)),
    }
}

#[cfg(test)]
mod metrics_tests {
    use super::*;

    /// 不可拆分/单区间任务及全分段在传的少分段任务不得误计为尾部；短任务未采样前峰值应为 None。
    #[test]
    fn tail_timer_waits_until_unsplittable_and_resets_when_filled() {
        let mut tracker = RunMetricsTracker::new(0);
        // 首次采样前结束的极短任务，peak_speed 应为 None（暂无样本）。
        let instant = tracker.snapshot(1_048_576, None, None, Vec::new(), 0);
        assert_eq!(instant.peak_speed, None);

        // 不可续传单区间 HTTP：全程不计尾部。
        tracker.sample(TrackerSample {
            speed: 5_000_000,
            working: 1,
            incomplete: 1,
            total_ranges: 1,
            window: 6,
            resumable: false,
            can_split: false,
        });
        assert_eq!(tracker.snapshot(100, None, None, Vec::new(), 0).tail_ms, 0);

        // 仅 2 分段 HLS：两段均未完成时不计尾部，完成后剩 1 段才开始计尾部。
        let mut hls = RunMetricsTracker::new(0);
        hls.sample(TrackerSample {
            speed: 2_000_000,
            working: 2,
            incomplete: 2,
            total_ranges: 2,
            window: 6,
            resumable: true,
            can_split: false,
        });
        assert_eq!(hls.snapshot(100, None, None, Vec::new(), 0).tail_ms, 0);
        hls.sample(TrackerSample {
            speed: 1_000_000,
            working: 1,
            incomplete: 1,
            total_ranges: 2,
            window: 6,
            resumable: true,
            can_split: false,
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(hls.snapshot(200, None, None, Vec::new(), 0).tail_ms >= 15);

        // HTTP 升窗 24 -> 32 且仍有可拆分空间时不得误启尾部；补齐区间后清零。
        let mut http = RunMetricsTracker::new(0);
        http.sample(TrackerSample {
            speed: 10_000_000,
            working: 24,
            incomplete: 24,
            total_ranges: 24,
            window: 32,
            resumable: true,
            can_split: true,
        });
        assert_eq!(http.snapshot(100, None, None, Vec::new(), 0).tail_ms, 0);
        http.sample(TrackerSample {
            speed: 5_000_000,
            working: 2,
            incomplete: 2,
            total_ranges: 24,
            window: 32,
            resumable: true,
            can_split: false,
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(http.snapshot(200, None, None, Vec::new(), 0).tail_ms >= 15);
        http.sample(TrackerSample {
            speed: 12_000_000,
            working: 32,
            incomplete: 32,
            total_ranges: 32,
            window: 32,
            resumable: true,
            can_split: false,
        });
        assert_eq!(http.snapshot(300, None, None, Vec::new(), 0).tail_ms, 0);
        assert_eq!(
            http.snapshot(300, None, None, Vec::new(), 0).peak_speed,
            Some(12_000_000)
        );

        // 首包延迟导致首次采样速度为 0、随后在下次采样前写完 1 MiB 结束：补算最后一段有效吞吐，峰值不得为 0。
        let mut slow_ttfb = RunMetricsTracker::new(0);
        slow_ttfb.sample(TrackerSample {
            speed: 0,
            working: 1,
            incomplete: 1,
            total_ranges: 1,
            window: 6,
            resumable: true,
            can_split: false,
        });
        let last_sample_time = Instant::now() - std::time::Duration::from_millis(200);
        slow_ttfb.record_final_segment(1_048_576, Some((last_sample_time, 0)));
        let summary = slow_ttfb.snapshot(1_048_576, None, None, Vec::new(), 0);
        assert!(summary
            .peak_speed
            .is_some_and(|p| p >= summary.avg_speed && p > 0));
    }
}
