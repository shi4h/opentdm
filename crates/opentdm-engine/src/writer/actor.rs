use super::*;
use crate::http::CancellationToken;
use std::sync::{
    mpsc::{self, SyncSender},
    Arc, Mutex,
};
use tokio::sync::{oneshot, watch, OwnedSemaphorePermit, Semaphore};

pub struct WriteRequest {
    pub generation: u64,
    pub range: usize,
    pub offset: u64,
    pub buffer: BufferLease,
}
enum Command {
    Write(WriteRequest, oneshot::Sender<Result<WriteAck>>),
    Sync(oneshot::Sender<Result<SyncProof>>),
    Reset(ResetRange, oneshot::Sender<Result<()>>),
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
                        plan,
                        sequence: 0,
                        fatal: None,
                    };
                    while let Ok(envelope) = receiver.recv() {
                        if matches!(envelope.command, Command::Shutdown) {
                            break;
                        }
                        handle(&mut target, &mut state, envelope.command, &worker_gate);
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
}

/// 分开裁决数据、同步和代次重置；写入失败锁存，防止继续修改磁盘后再伪造完整检查点。
fn handle<T: WriteTarget>(target: &mut T, state: &mut State, command: Command, gate: &Mutex<Gate>) {
    match command {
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
        Command::Shutdown => {}
    }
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
    state.plan.generation = request.new_generation;
    Ok(())
}
/// 范围已验证且总长有界，可安全求和为实际写入量。
fn total(plan: &WriterPlan) -> u64 {
    plan.ranges.iter().map(|r| r.written).sum()
}
