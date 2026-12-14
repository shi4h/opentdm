use super::*;
use crate::http::CancellationToken;
use std::sync::{
    mpsc::{self, SyncSender},
    Arc, Mutex,
};
use tokio::sync::{oneshot, watch, OwnedSemaphorePermit, Semaphore};

/// 在写入线程内、与写入严格排序地执行拆分；`apply` 在账本修改后立即缩短受害传输的末端。
pub struct StealRequest {
    pub min_remaining: u64,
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
    Write(WriteRequest, oneshot::Sender<Result<WriteAck>>),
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
#[derive(Clone)]
pub struct WriterClient {
    sender: SyncSender<Envelope>,
    slots: Arc<Semaphore>,
    gate: Arc<Mutex<Gate>>,
    budget: BufferBudget,
    status: watch::Receiver<WriteSnapshot>,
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
        let worker_gate = gate.clone();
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
            self.sender
                .try_send(Envelope {
                    command: Command::Write(request, reply),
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
}
/// 区间自首次确认写入起的平均速率，只用于按剩余时间挑选与切分窃取对象，不进入持久账本。
#[derive(Default, Clone, Copy)]
struct Pace {
    since: Option<std::time::Instant>,
    bytes: u64,
}
impl Pace {
    fn record(&mut self, length: u64) {
        match self.since {
            None => self.since = Some(std::time::Instant::now()),
            Some(_) => self.bytes += length,
        }
    }
    /// 观察不足半秒不给速率，避免连接建立抖动决定拆分比例。
    fn rate(&self) -> Option<f64> {
        let elapsed = self.since?.elapsed().as_secs_f64();
        (elapsed >= 0.5 && self.bytes > 0).then(|| self.bytes as f64 / elapsed)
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
        Command::Write(request, reply) => {
            let result = write(target, state, request);
            if let Err(error @ Error::Write(_)) = &result {
                state.fatal = Some(error.clone());
                gate.lock().unwrap().accepting = false;
            }
            let _ = reply.send(result);
        }
        Command::Sync(reply) => {
            let result = sync(target, state);
            if result.is_err() {
                gate.lock().unwrap().accepting = false;
            }
            let _ = reply.send(result);
        }
        Command::Reset(request, reply) => {
            let result = reset(state, request);
            let _ = reply.send(result);
        }
        Command::Steal(request, reply) => {
            let _ = reply.send(steal(state, request));
        }
        Command::Shutdown => {}
    }
}
/// 只改内存账本与传输末端；数据库拆分事务由调用方在同一保存闸门内提交，失败即任务级错误。
/// 受害区间取预计剩余时间最长者（未测得速率按其他区间中位数估计，停滞者最优先）；
/// 边界按速度比例分配：慢区间只保留与其速度相称的部分，其余交给新连接，速度未知时对半。
fn steal(state: &mut State, request: StealRequest) -> Result<Option<crate::transfer::Split>> {
    if let Some(error) = &state.fatal {
        return Err(error.clone());
    }
    if state.plan.ranges.len() >= 48 {
        return Ok(None);
    }
    let remaining =
        |progress: &RangeProgress| progress.range.end - progress.range.start - progress.written;
    let mut known: Vec<f64> = state.pace.iter().filter_map(Pace::rate).collect();
    known.sort_by(f64::total_cmp);
    let median = known.get(known.len() / 2).copied();
    let rate_of = |index: usize| state.pace[index].rate().or(median);
    let Some((victim, _)) = state
        .plan
        .ranges
        .iter()
        .enumerate()
        .filter(|(_, progress)| remaining(progress) >= request.min_remaining)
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
    let peer_rate = state
        .pace
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != victim)
        .filter_map(|(_, pace)| pace.rate())
        .max_by(f64::total_cmp);
    let share = match (victim_rate, peer_rate) {
        (Some(slow), Some(fast)) => (slow / (slow + fast)).clamp(0.05, 0.95),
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
    target
        .write_at(request.offset, request.buffer.bytes())
        .map_err(Error::Write)?;
    progress.written += length;
    let written = progress.written;
    state.pace[request.range].record(length);
    Ok(WriteAck {
        generation: state.plan.generation,
        range: request.range,
        written,
        total_written: total(&state.plan),
    })
}
/// 文件同步成功之后才快照全部区间；证明无法从预设长度或未确认的写入生成。
fn sync<T: WriteTarget>(target: &mut T, state: &mut State) -> Result<SyncProof> {
    if let Some(error) = &state.fatal {
        return Err(error.clone());
    }
    target.sync_all().map_err(Error::Sync)?;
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
