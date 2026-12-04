use super::FileTarget;
use crate::{
    files::WorkFile,
    metadata::{self, InvalidateRange, MetadataClient, SyncedCheckpoint},
};
use futures_util::{future::BoxFuture, stream::FuturesUnordered, FutureExt, StreamExt};
use opentdm_engine::{
    http::{self, CancellationToken, DownloadPlan, HttpEngine, Source, StreamEvent},
    writer::{
        self, BufferBudget, ResetRange, WriteRequest, Writer, WriterClient, WriterPlan,
        CHECKPOINT_BYTES, CHECKPOINT_INTERVAL,
    },
};
use std::{fmt, sync::Arc};
use tokio::sync::Mutex;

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
    pub source: Source,
    pub http: HttpEngine,
    pub metadata: MetadataClient,
    pub budget: BufferBudget,
    pub connections: u8,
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
    download: DownloadPlan,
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
            || plan.total_size != request.source.size()
            || plan.source_identity != request.source.identity_digest()
            || plan.ranges.iter().map(|r| r.range).collect::<Vec<_>>() != request.source.ranges()
        {
            return Err(RunError::InvalidPlan);
        }
        let resumable = request.source.can_resume();
        let download = request.http.plan(request.source, request.connections)?;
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
        let mut workers = FuturesUnordered::new();
        for index in 0..self.plan.ranges.len() {
            workers.push(drive(Drive {
                download: self.download.clone(),
                index,
                plan: self.plan.clone(),
                client: self.client.clone(),
                metadata: self.metadata.clone(),
                gate: self.gate.clone(),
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
    pub(crate) fn observed_plan(&self) -> opentdm_engine::http::DownloadPlan {
        self.download.clone()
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
struct Drive {
    download: DownloadPlan,
    index: usize,
    plan: WriterPlan,
    client: WriterClient,
    metadata: MetadataClient,
    gate: Arc<Mutex<()>>,
    cancel: CancellationToken,
    resumable: bool,
}

/// 每个区间最多持有一个计费缓冲，收到写入 ACK 后再拉取下一段，磁盘错误直接终止网络。
async fn drive(context: Drive) -> Result<(), RunError> {
    let prefix = if context.resumable {
        context.plan.ranges[context.index].written
    } else {
        0
    };
    let mut transfer = context
        .download
        .open_range(context.index, prefix, context.cancel.clone())
        .await?;
    let mut generation = context.plan.generation;
    let budget = context.client.budget();
    loop {
        let mut buffer = budget.acquire(&context.cancel).await?;
        match transfer.next(buffer.bytes_mut()).await? {
            StreamEvent::Data { offset, length } => {
                buffer.set_length(length)?;
                context
                    .client
                    .write(
                        WriteRequest {
                            generation,
                            range: context.index,
                            offset,
                            buffer,
                        },
                        &context.cancel,
                    )
                    .await?;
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
                        range: context.index,
                    })?
                    .resolve()
                    .await? as u64;
                context
                    .client
                    .reset_after_invalidation(ResetRange {
                        expected_generation: generation,
                        new_generation: next,
                        range: context.index,
                    })
                    .await?;
                generation = next;
                transfer.acknowledge_restart()?;
            }
            StreamEvent::Complete => return Ok(()),
        }
    }
}
