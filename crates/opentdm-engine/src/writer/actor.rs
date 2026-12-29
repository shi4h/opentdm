use super::*;
use crate::http::CancellationToken;
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch, OwnedSemaphorePermit, Semaphore};

/// 在写入线程内、与写入严格排序地执行拆分；`can_split` 在实际挑选受害区间时实时核对（如排除正处于退避期的区间），
/// `apply` 在账本修改后立即缩短受害传输的末端。
pub struct StealRequest {
    pub min_remaining: u64,
    pub can_split: Box<dyn Fn(usize) -> bool + Send>,
    pub apply: Box<dyn FnOnce(&crate::transfer::Split) + Send>,
}
pub struct WriteRequest {
    pub generation: u64,
    pub range: usize,
    pub offset: u64,
    pub buffer: BufferLease,
}
/// 读取已写入的连续字节，同时定位前方第一个未写入的区间。
pub struct ReadBlock {
    pub bytes: Vec<u8>,
    pub next_gap: Option<(usize, u64)>,
}
enum Command {
    Read(u64, u64, usize, oneshot::Sender<Result<ReadBlock>>),
    Write {
        request: WriteRequest,
        enqueued_at: Instant,
        enqueued_sync_epoch: u64,
        reply: oneshot::Sender<Result<WriteAck>>,
    },
    Sync(oneshot::Sender<Result<SyncProof>>),
    Reset(ResetRange, oneshot::Sender<Result<()>>),
    Steal(
        StealRequest,
        oneshot::Sender<Result<Option<crate::transfer::Split>>>,
    ),
    Shutdown,
}
struct Envelope {
    command: Command,
    _slot: Option<OwnedSemaphorePermit>,
}
struct Gate {
    accepting: bool,
    shutdown: bool,
}
/// 供异步上层无阻塞读取的写入诊断和活跃区间速率快照。
#[derive(Default)]
struct SharedTelemetry {
    metrics: WriterMetrics,
    /// 每个区间的 `(remaining_bytes, recent_rate_bps, last_write_at)`，已完成区间 `remaining == 0`。
    ranges: Vec<(u64, Option<f64>, Option<Instant>)>,
}
#[derive(Clone)]
pub struct WriterClient {
    sender: SyncSender<Envelope>,
    slots: Arc<Semaphore>,
    gate: Arc<Mutex<Gate>>,
    budget: BufferBudget,
    status: watch::Receiver<WriteSnapshot>,
    sync_epoch: Arc<AtomicU64>,
    telemetry: Arc<Mutex<SharedTelemetry>>,
}
pub struct Writer<T: WriteTarget> {
    client: WriterClient,
    worker: Option<std::thread::JoinHandle<T>>,
    done: watch::Receiver<bool>,
}

impl<T: WriteTarget> Writer<T> {
    /// 固定一个专用线程独占目标；启动核验在该线程执行，文件长度绝不提升传入保存量。
    pub fn start(mut target: T, plan: WriterPlan, budget: BufferBudget) -> Result<Self> {
        plan.validate()?;
        if target.identity() != plan.file_identity {
            return Err(Error::IdentityMismatch);
        }
        let (sender, receiver) = mpsc::sync_channel::<Envelope>(QUEUE_CAPACITY + 1);
        let gate = Arc::new(Mutex::new(Gate {
            accepting: true,
            shutdown: false,
        }));
        let (status, observed) = watch::channel(WriteSnapshot {
            generation: plan.generation,
            written: total(&plan),
            last_error: None,
        });
        let (ready, startup) = mpsc::sync_channel(1);
        let (finished, done) = watch::channel(false);
        let sync_epoch = Arc::new(AtomicU64::new(0));
        let telemetry = Arc::new(Mutex::new(SharedTelemetry {
            metrics: WriterMetrics::default(),
            ranges: plan
                .ranges
                .iter()
                .map(|r| (r.range.end - r.range.start - r.written, None, None))
                .collect(),
        }));
        let worker_gate = gate.clone();
        let worker_sync_epoch = sync_epoch.clone();
        let worker_telemetry = telemetry.clone();
        let worker = std::thread::Builder::new()
            .name("opentdm-writer".into())
            .spawn(move || {
                let required = plan
                    .ranges
                    .iter()
                    .filter(|r| r.written > 0)
                    .map(|r| r.range.start + r.written)
                    .max()
                    .unwrap_or(0);
                let checked = target
                    .actual_length()
                    .map_err(Error::Inspect)
                    .and_then(|length| {
                        if length < required || length > plan.total_size {
                            Err(Error::Bounds)
                        } else {
                            Ok(())
                        }
                    });
                if ready.send(checked.clone()).is_ok() && checked.is_ok() {
                    let mut state = State {
                        pace: vec![Pace::default(); plan.ranges.len()],
                        plan,
                        sequence: 0,
                        fatal: None,
                        metrics: WriterMetrics::default(),
                        sync_epoch: worker_sync_epoch,
                        telemetry: worker_telemetry,
                    };
                    while let Ok(envelope) = receiver.recv() {
                        if matches!(envelope.command, Command::Shutdown) {
                            break;
                        }
                        let reading = matches!(envelope.command, Command::Read(..));
                        handle(&mut target, &mut state, envelope.command, &worker_gate);
                        if reading {
                            continue;
                        }
                        status.send_replace(WriteSnapshot {
                            generation: state.plan.generation,
                            written: total(&state.plan),
                            last_error: state.fatal.clone(),
                        });
                    }
                }
                finished.send_replace(true);
                target
            })
            .map_err(|_| Error::ThreadFailed)?;
        // 启动核验异常时也回收线程，不能因启动通道关闭就丢弃 JoinHandle。
        let checked = match startup.recv() {
            Ok(checked) => checked,
            Err(_) => {
                let _ = worker.join();
                return Err(Error::ThreadFailed);
            }
        };
        if let Err(error) = checked {
            let _ = worker.join();
            return Err(error);
        }
        Ok(Self {
            client: WriterClient {
                sender,
                slots: Arc::new(Semaphore::new(QUEUE_CAPACITY)),
                gate,
                budget,
                status: observed,
                sync_epoch,
                telemetry,
            },
            worker: Some(worker),
            done,
        })
    }
    /// 客户端只持队列和预算，不持有文件句柄或可伪造同步证明的构造器。
    pub fn client(&self) -> WriterClient {
        self.client.clone()
    }
    /// 拒绝新写入后，FIFO 同步屏障等待此前实际写入完成；同步失败仍保留写者以便重试保存。
    pub async fn seal_and_sync(&self) -> Result<SyncProof> {
        self.client.seal();
        self.client.checkpoint().await
    }
    /// 显式等待线程及所有已接受 I/O 结束，再归还唯一文件所有权；本方法本身不声明已保存。
    pub async fn finish_io(&mut self) -> Result<T> {
        self.request_shutdown();
        while !*self.done.borrow() {
            self.done.changed().await.map_err(|_| Error::ThreadFailed)?;
        }
        self.worker
            .take()
            .ok_or(Error::Closed)?
            .join()
            .map_err(|_| Error::ThreadFailed)
    }
    /// 额外保留的一个队列位置只供终止屏障使用，即使数据队列满也不会阻塞发送结束标记。
    fn request_shutdown(&self) {
        let mut gate = self.client.gate.lock().unwrap();
        if !gate.shutdown {
            gate.accepting = false;
            gate.shutdown = true;
            let _ = self.client.sender.try_send(Envelope {
                command: Command::Shutdown,
                _slot: None,
            });
        }
    }
}
impl<T: WriteTarget> Drop for Writer<T> {
    /// 异常丢弃也不能让磁盘线程脱离所有者；正常调用应先异步 finish_io，避免在 UI 中阻塞。
    fn drop(&mut self) {
        self.request_shutdown();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl WriterClient {
    /// 获取与写入队列共享的缓冲预算，调用者必须在读取响应之前申请租约。
    pub fn budget(&self) -> BufferBudget {
        self.budget.clone()
    }
    /// 只发布实际完成的写入统计，不把网络接收或仅同步但未提交的内容算作已保存。
    pub fn watch_written(&self) -> watch::Receiver<WriteSnapshot> {
        self.status.clone()
    }
    /// 封闭数据入口；已入队写入仍会完成，控制屏障和保存重试继续可用。
    pub fn seal(&self) {
        self.gate.lock().unwrap().accepting = false;
    }
    /// 读取写入线程累计的性能诊断指标，不进入磁盘队列、不阻塞网络或 UI。
    pub fn metrics(&self) -> WriterMetrics {
        self.telemetry.lock().unwrap().metrics.clone()
    }
    /// 返回所有尚未写完区间的 `(range_index, remaining_bytes, recent_rate_bps)`。
    pub fn active_range_rates(&self) -> Vec<(usize, u64, Option<f64>)> {
        self.telemetry
            .lock()
            .unwrap()
            .ranges
            .iter()
            .enumerate()
            .filter_map(|(index, (remaining, rate, _))| {
                (*remaining > 0).then_some((index, *remaining, *rate))
            })
            .collect()
    }
    /// 检查除 `exclude` 外是否存在尚未完成且近期（`max_age` 内）实际写入过新字节的同伴区间，
    /// 排除已完成区间、仅收到响应头但 0 字节写入以及已过期的历史速率缓存。
    pub fn has_recent_peer_progress(&self, exclude: usize, max_age: Duration) -> bool {
        let now = Instant::now();
        self.telemetry
            .lock()
            .unwrap()
            .ranges
            .iter()
            .enumerate()
            .any(|(index, &(remaining, _, last_write))| {
                index != exclude
                    && remaining > 0
                    && last_write.is_some_and(|t| now.saturating_duration_since(t) <= max_age)
            })
    }
    /// 返回尚未写完的区间总数。
    pub fn incomplete_ranges(&self) -> usize {
        self.telemetry
            .lock()
            .unwrap()
            .ranges
            .iter()
            .filter(|(remaining, _, _)| *remaining > 0)
            .count()
    }
    /// 是否已有至少一个未完成区间采集到有效近期速率（>= 0.5s）。
    pub fn has_measured_active_range(&self) -> bool {
        self.telemetry
            .lock()
            .unwrap()
            .ranges
            .iter()
            .any(|(remaining, rate, _)| *remaining > 0 && rate.is_some())
    }
    /// 数据发送的额度等待可取消；一旦接受必须等待真实写入 ACK，不能靠取消 future 伪装停止。
    pub async fn write(
        &self,
        request: WriteRequest,
        cancel: &CancellationToken,
    ) -> Result<WriteAck> {
        if !self.budget.owns(&request.buffer) || request.buffer.bytes().is_empty() {
            return Err(Error::InvalidBuffer);
        }
        let slot = tokio::select! {biased;_=cancel.cancelled()=>return Err(Error::Cancelled),slot=self.slots.clone().acquire_owned()=>slot.map_err(|_|Error::Closed)?};
        let (reply, result) = oneshot::channel();
        {
            let gate = self.gate.lock().unwrap();
            if !gate.accepting || gate.shutdown {
                return Err(Error::Closed);
            }
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let enqueued_at = Instant::now();
            let enqueued_sync_epoch = self.sync_epoch.load(Ordering::Acquire);
            self.sender
                .try_send(Envelope {
                    command: Command::Write {
                        request,
                        enqueued_at,
                        enqueued_sync_epoch,
                        reply,
                    },
                    _slot: Some(slot),
                })
                .map_err(|_| Error::Closed)?;
        }
        result.await.map_err(|_| Error::ResultUnknown)?
    }
    /// 读取与写入同队列，按读取时的代次与区间进度裁剪请求。
    pub async fn read_written(
        &self,
        generation: u64,
        offset: u64,
        length: usize,
    ) -> Result<ReadBlock> {
        if !(1..=crate::http::BUFFER_SIZE).contains(&length) {
            return Err(Error::Bounds);
        }
        let (reply, result) = oneshot::channel();
        self.control(Command::Read(generation, offset, length, reply))
            .await?;
        result.await.map_err(|_| Error::Closed)?
    }
    /// 同步命令与写入同队列，成功证明恰好涵盖此前已完成的数据，不持 SQL 事务等待磁盘。
    pub async fn checkpoint(&self) -> Result<SyncProof> {
        let (reply, result) = oneshot::channel();
        self.control(Command::Sync(reply)).await?;
        result.await.map_err(|_| Error::ResultUnknown)?
    }
    /// 调用方须先持久化范围失效和新代次；只回退指定账本前缀，不截断任何物理内容。
    pub async fn reset_after_invalidation(&self, request: ResetRange) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.control(Command::Reset(request, reply)).await?;
        result.await.map_err(|_| Error::ResultUnknown)?
    }
    /// 选未写字节最多的区间，在其剩余部分中点（对齐 4 KiB）处拆分，新区间追加为最后序号；
    /// 边界至少领先已写前缀一个缓冲，使受害传输已读取或已排队的数据不会越界。
    pub async fn steal(&self, request: StealRequest) -> Result<Option<crate::transfer::Split>> {
        let (reply, result) = oneshot::channel();
        self.control(Command::Steal(request, reply)).await?;
        result.await.map_err(|_| Error::ResultUnknown)?
    }
    /// 控制消息也受同一条数上限约束，结束标记发出后不能再插入迟到同步或重置。
    async fn control(&self, command: Command) -> Result<()> {
        let slot = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Closed)?;
        let gate = self.gate.lock().unwrap();
        if gate.shutdown {
            return Err(Error::Closed);
        }
        self.sender
            .try_send(Envelope {
                command,
                _slot: Some(slot),
            })
            .map_err(|_| Error::Closed)
    }
}
struct State {
    plan: WriterPlan,
    sequence: u64,
    fatal: Option<Error>,
    pace: Vec<Pace>,
    metrics: WriterMetrics,
    sync_epoch: Arc<AtomicU64>,
    telemetry: Arc<Mutex<SharedTelemetry>>,
}
impl State {
    fn publish_telemetry(&self) {
        let now = Instant::now();
        let mut shared = self.telemetry.lock().unwrap();
        shared.metrics = self.metrics.clone();
        shared.ranges.clear();
        shared.ranges.extend(
            self.plan
                .ranges
                .iter()
                .enumerate()
                .map(|(index, progress)| {
                    let rem = progress.range.end - progress.range.start - progress.written;
                    let rate = (rem > 0).then(|| self.pace[index].rate_at(now)).flatten();
                    (rem, rate, self.pace[index].last_write)
                }),
        );
    }
}

/// 滑动窗口速率（最近 5 秒，10 × 500ms 分桶），仅反映近期写入表现，不进入持久账本。
const PACE_BUCKETS: usize = 10;
const PACE_BUCKET_MS: u64 = 500;
const PACE_WINDOW_SECS: f64 = (PACE_BUCKETS as u64 * PACE_BUCKET_MS) as f64 / 1000.0;

#[derive(Clone, Copy)]
struct Pace {
    since: Option<Instant>,
    last_write: Option<Instant>,
    buckets: [(u64, u64); PACE_BUCKETS],
}
impl Default for Pace {
    fn default() -> Self {
        Self {
            since: None,
            last_write: None,
            buckets: [(u64::MAX, 0); PACE_BUCKETS],
        }
    }
}
impl Pace {
    fn record(&mut self, length: u64, now: Instant) {
        self.last_write = Some(now);
        let origin = match self.since {
            None => {
                self.since = Some(now);
                // 首次确认写入作为时间起点，不将建连之前的空等计入第一批吞吐。
                return;
            }
            Some(origin) => origin,
        };
        let slot = now.duration_since(origin).as_millis() as u64 / PACE_BUCKET_MS;
        let idx = (slot as usize) % PACE_BUCKETS;
        if self.buckets[idx].0 == slot {
            self.buckets[idx].1 = self.buckets[idx].1.saturating_add(length);
        } else {
            self.buckets[idx] = (slot, length);
        }
    }
    /// 观察不足半秒不给速率，避免连接建立抖动决定拆分比例；超过 5 秒只统计近 5 秒窗口。
    fn rate_at(&self, now: Instant) -> Option<f64> {
        let origin = self.since?;
        let elapsed = now.duration_since(origin).as_secs_f64();
        if elapsed < 0.5 {
            return None;
        }
        let current_slot = now.duration_since(origin).as_millis() as u64 / PACE_BUCKET_MS;
        let min_slot = current_slot.saturating_sub(PACE_BUCKETS as u64 - 1);
        let bytes: u64 = self
            .buckets
            .iter()
            .filter_map(|&(slot, count)| {
                (slot != u64::MAX && slot >= min_slot && slot <= current_slot).then_some(count)
            })
            .sum();
        let window = elapsed.min(PACE_WINDOW_SECS);
        Some(bytes as f64 / window)
    }
}

/// 分开裁决数据、同步和代次重置；写入失败锁存，防止继续修改磁盘后再伪造完整检查点。
fn handle<T: WriteTarget>(target: &mut T, state: &mut State, command: Command, gate: &Mutex<Gate>) {
    match command {
        Command::Read(generation, offset, length, reply) => {
            let result = (|| {
                if state.plan.generation != generation {
                    return Err(Error::StaleGeneration);
                }
                if offset >= state.plan.total_size {
                    return Err(Error::Bounds);
                }
                // 拆分产生的区间按序号追加，按字节位置寻找最近的缺口。
                let next_gap = state
                    .plan
                    .ranges
                    .iter()
                    .enumerate()
                    .filter_map(|(index, progress)| {
                        let first = offset.max(progress.range.start + progress.written);
                        (first < progress.range.end).then_some((index, first - offset))
                    })
                    .min_by_key(|(_, distance)| *distance);
                let available =
                    next_gap.map_or(state.plan.total_size - offset, |(_, distance)| distance);
                let mut bytes = vec![0; available.min(length as u64) as usize];
                if !bytes.is_empty() {
                    let read = target.read_at(offset, &mut bytes).map_err(Error::Inspect)?;
                    if read == 0 {
                        return Err(Error::Bounds);
                    }
                    bytes.truncate(read);
                }
                Ok(ReadBlock { bytes, next_gap })
            })();
            let _ = reply.send(result);
        }
        Command::Write {
            request,
            enqueued_at,
            enqueued_sync_epoch,
            reply,
        } => {
            let result = write(target, state, request, enqueued_at, enqueued_sync_epoch);
            if let Err(error @ Error::Write(_)) = &result {
                state.fatal = Some(error.clone());
                gate.lock().unwrap().accepting = false;
            }
            // 先发布最新遥测再发送回执，保证调用方收到 ACK 后立即查询即可见最新进度与速率。
            state.publish_telemetry();
            let _ = reply.send(result);
        }
        Command::Sync(reply) => {
            let result = sync(target, state);
            if result.is_err() {
                gate.lock().unwrap().accepting = false;
            }
            state.publish_telemetry();
            let _ = reply.send(result);
        }
        Command::Reset(request, reply) => {
            let result = reset(state, request);
            state.publish_telemetry();
            let _ = reply.send(result);
        }
        Command::Steal(request, reply) => {
            let result = steal(state, request);
            state.publish_telemetry();
            let _ = reply.send(result);
        }
        Command::Shutdown => {}
    }
}
/// 只改内存账本与传输末端；数据库拆分事务由调用方在同一保存闸门内提交，失败即任务级错误。
/// 受害区间取预计剩余时间最长者（仅统计未完成活跃区间的近期滑动速率，彻底剔除已完成区间干扰）；
/// 边界按受害区间速率与活跃同伴中位数比例分配：慢区间只保留与其速度相称的部分，其余交给新连接。
fn steal(state: &mut State, request: StealRequest) -> Result<Option<crate::transfer::Split>> {
    if let Some(error) = &state.fatal {
        return Err(error.clone());
    }
    if state.plan.ranges.len() >= 48 {
        return Ok(None);
    }
    let now = Instant::now();
    let remaining =
        |progress: &RangeProgress| progress.range.end - progress.range.start - progress.written;
    let mut active_rates: Vec<(usize, f64)> = state
        .plan
        .ranges
        .iter()
        .enumerate()
        .filter(|(_, progress)| remaining(progress) > 0)
        .filter_map(|(index, _)| {
            state.pace[index]
                .rate_at(now)
                .filter(|rate| *rate > 0.0)
                .map(|rate| (index, rate))
        })
        .collect();
    let mut known: Vec<f64> = active_rates.iter().map(|&(_, rate)| rate).collect();
    known.sort_by(f64::total_cmp);
    let median = known.get(known.len() / 2).copied();
    let rate_of = |index: usize| state.pace[index].rate_at(now).or(median);
    let Some((victim, _)) = state
        .plan
        .ranges
        .iter()
        .enumerate()
        .filter(|(index, progress)| {
            (request.can_split)(*index) && remaining(progress) >= request.min_remaining
        })
        .map(|(index, progress)| {
            let seconds = rate_of(index).map_or(remaining(progress) as f64, |rate| {
                remaining(progress) as f64 / rate.max(1024.0)
            });
            (index, seconds)
        })
        .max_by(|left, right| left.1.total_cmp(&right.1).then(right.0.cmp(&left.0)))
    else {
        return Ok(None);
    };
    let victim_rate = rate_of(victim);
    // 同伴参考速率取其他未完成活跃区间的中位数，避免瞬时极值把切分比例拉偏。
    active_rates.retain(|&(index, _)| index != victim);
    active_rates.sort_by(|a, b| a.1.total_cmp(&b.1));
    let peer_rate = active_rates
        .get(active_rates.len() / 2)
        .map(|&(_, rate)| rate);
    let share = match (victim_rate, peer_rate) {
        (Some(slow), Some(fast)) if slow + fast > 0.0 => (slow / (slow + fast)).clamp(0.10, 0.90),
        _ => 0.5,
    };
    let progress = &mut state.plan.ranges[victim];
    let cursor = progress.range.start + progress.written;
    let keep = (remaining(progress) as f64 * share) as u64;
    let midpoint = cursor + keep;
    let boundary = midpoint - midpoint % 4096;
    if boundary < cursor + crate::http::BUFFER_SIZE as u64 || boundary >= progress.range.end {
        return Ok(None);
    }
    let end = progress.range.end;
    let stolen_bytes = end - boundary;
    progress.range.end = boundary;
    let new_index = state.plan.ranges.len();
    state.pace.push(Pace::default());
    state.plan.ranges.push(RangeProgress {
        range: crate::http::ByteRange {
            start: boundary,
            end,
        },
        written: 0,
    });
    state.metrics.steal_count = state.metrics.steal_count.saturating_add(1);
    state.metrics.steal_bytes = state.metrics.steal_bytes.saturating_add(stolen_bytes);
    let split = crate::transfer::Split {
        victim,
        new_index,
        boundary,
        end,
    };
    (request.apply)(&split);
    Ok(Some(split))
}
/// 在触碰第一个字节之前校验代次、区间、顺序及末端；单区间内只接受连续前缀。
fn write<T: WriteTarget>(
    target: &mut T,
    state: &mut State,
    request: WriteRequest,
    enqueued_at: Instant,
    enqueued_sync_epoch: u64,
) -> Result<WriteAck> {
    if let Some(error) = &state.fatal {
        return Err(error.clone());
    }
    if request.generation != state.plan.generation {
        return Err(Error::StaleGeneration);
    }
    let progress = state
        .plan
        .ranges
        .get_mut(request.range)
        .ok_or(Error::InvalidRange)?;
    if request.offset != progress.range.start + progress.written {
        return Err(Error::OutOfOrder);
    }
    let length = request.buffer.bytes().len() as u64;
    if request
        .offset
        .checked_add(length)
        .is_none_or(|end| end > progress.range.end)
    {
        return Err(Error::Bounds);
    }
    let io_start = Instant::now();
    let queue_wait = io_start.saturating_duration_since(enqueued_at);
    let blocked_by_sync = state.sync_epoch.load(Ordering::Acquire) != enqueued_sync_epoch;
    target
        .write_at(request.offset, request.buffer.bytes())
        .map_err(Error::Write)?;
    let io_end = Instant::now();
    let write_io = io_end.saturating_duration_since(io_start);
    let write_io_us = write_io.as_micros().min(u64::MAX as u128) as u64;
    let queue_wait_us = queue_wait.as_micros().min(u64::MAX as u128) as u64;
    state.metrics.write_count = state.metrics.write_count.saturating_add(1);
    state.metrics.write_io_us = state.metrics.write_io_us.saturating_add(write_io_us);
    state.metrics.write_io_max_us = state.metrics.write_io_max_us.max(write_io_us);
    if write_io >= Duration::from_millis(40) {
        state.metrics.slow_write_count = state.metrics.slow_write_count.saturating_add(1);
    }
    state.metrics.queue_wait_us = state.metrics.queue_wait_us.saturating_add(queue_wait_us);
    state.metrics.queue_wait_max_us = state.metrics.queue_wait_max_us.max(queue_wait_us);
    if blocked_by_sync {
        state.metrics.sync_blocked_writes = state.metrics.sync_blocked_writes.saturating_add(1);
    }
    progress.written += length;
    let written = progress.written;
    state.pace[request.range].record(length, io_end);
    Ok(WriteAck {
        generation: state.plan.generation,
        range: request.range,
        written,
        total_written: total(&state.plan),
        queue_wait,
        write_io,
        blocked_by_sync,
    })
}
/// 文件同步成功之后才快照全部区间；证明无法从预设长度或未确认的写入生成。
fn sync<T: WriteTarget>(target: &mut T, state: &mut State) -> Result<SyncProof> {
    if let Some(error) = &state.fatal {
        return Err(error.clone());
    }
    state.sync_epoch.fetch_add(1, Ordering::AcqRel);
    let started = Instant::now();
    let result = target.sync_all().map_err(Error::Sync);
    let elapsed_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
    state.sync_epoch.fetch_add(1, Ordering::AcqRel);
    state.metrics.sync_count = state.metrics.sync_count.saturating_add(1);
    state.metrics.sync_total_us = state.metrics.sync_total_us.saturating_add(elapsed_us);
    state.metrics.sync_max_us = state.metrics.sync_max_us.max(elapsed_us);
    if elapsed_us >= 250_000 {
        state.metrics.consecutive_slow_syncs =
            state.metrics.consecutive_slow_syncs.saturating_add(1);
    } else {
        state.metrics.consecutive_slow_syncs = 0;
    }
    result?;
    state.sequence = state.sequence.checked_add(1).ok_or(Error::InvalidPlan)?;
    Ok(SyncProof {
        plan: state.plan.clone(),
        sequence: state.sequence,
    })
}
/// 全局代次提升阻止旧写入和旧检查点覆盖新账本，其他区间已写前缀保持原状。
fn reset(state: &mut State, request: ResetRange) -> Result<()> {
    if let Some(error) = &state.fatal {
        return Err(error.clone());
    }
    if request.expected_generation != state.plan.generation
        || request.new_generation != state.plan.generation + 1
        || request.new_generation > crate::http::MAX_BYTES
    {
        return Err(Error::StaleGeneration);
    }
    state
        .plan
        .ranges
        .get_mut(request.range)
        .ok_or(Error::InvalidRange)?
        .written = 0;
    state.pace[request.range] = Pace::default();
    state.plan.generation = request.new_generation;
    Ok(())
}
/// 范围已验证且总长有界，可安全求和为实际写入量。
fn total(plan: &WriterPlan) -> u64 {
    plan.ranges.iter().map(|r| r.written).sum()
}
