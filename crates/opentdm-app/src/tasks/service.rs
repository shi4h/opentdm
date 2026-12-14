use super::{actor::Actor, batch::*, prepare::Resources, types::*, Scheduling};
use crate::metadata::MetadataClient;
use opentdm_engine::{
    http::{limit::RequestLimiter, CancellationToken, HttpEngine},
    writer::BufferBudget,
};
use std::sync::mpsc;
use std::sync::Arc;
use tokio::sync::{oneshot, watch, OwnedSemaphorePermit, Semaphore};

pub(crate) struct Reply<T> {
    deliver: Box<dyn FnOnce(Result<T>) + Send>,
}
impl<T> Reply<T> {
    /// 普通命令持有入口额度直到回执；批次子项由已验证的容量和整批额度约束。
    fn channel(sender: oneshot::Sender<Result<T>>, slot: OwnedSemaphorePermit) -> Self
    where
        T: Send + 'static,
    {
        Self::callback(move |result| {
            let _slot = slot;
            let _ = sender.send(result);
        })
    }
    /// 子项只投递一次固定容量回执，不为每个目标创建异步任务或占用普通命令额度。
    pub(crate) fn callback(deliver: impl FnOnce(Result<T>) + Send + 'static) -> Self {
        Self {
            deliver: Box::new(deliver),
        }
    }
    /// 回执丢失不撤销已接受业务，稳定提交身份负责后续确认。
    pub(crate) fn send(self, result: Result<T>) {
        (self.deliver)(result);
    }
}
pub(crate) enum Command {
    AddBatch(BatchAddRequest, Reply<BatchAddResult>),
    ControlBatch(BatchControlRequest, Reply<BatchControlResult>),
    Cloud(Box<super::prepare::ValidatedAdd>, Reply<AddResult>),
    Add(AddRequest, Reply<AddResult>),
    Pause(String, Reply<()>),
    Resume(String, bool, Reply<()>),
    Renew(RenewRequest, Reply<()>),
    Connections(String, u8, Option<u8>, Reply<()>),
    Scheduling(Option<Scheduling>, Reply<Scheduling>),
    List(Reply<TaskSnapshot>),
    Details(String, Reply<TaskDetails>),
    Resources(Reply<ResourceSnapshot>),
    Completion(String, Reply<CompletionCandidate>),
    Stop(Reply<()>),
}
#[derive(Clone)]
pub struct TaskClient {
    pub cloud: crate::metadata::cloud::CloudService,
    sender: tokio::sync::mpsc::Sender<Command>,
    slots: Arc<Semaphore>,
    stop_slot: Arc<Semaphore>,
    revision: watch::Receiver<u64>,
}
pub struct TaskService {
    client: TaskClient,
    worker: Option<std::thread::JoinHandle<Result<()>>>,
    drop_request: CancellationToken,
    done: watch::Receiver<bool>,
}
impl TaskService {
    /// 取得唯一调度资格并离线恢复状态后才返回；服务运行时属于独立线程，不阻塞调用方的 UI 运行时。
    pub fn open(metadata: MetadataClient) -> Result<Self> {
        let limiter = RequestLimiter::default();
        let http = HttpEngine::new(limiter.clone()).map_err(super::prepare::http_error)?;
        Self::open_with_engine(metadata, limiter, http)
    }
    /// 服务拥有的传输器与诊断共用配额。集成测试仅将 Hub 指向隔离回环端口。
    pub(super) fn open_with_engine(
        metadata: MetadataClient,
        limiter: RequestLimiter,
        http: HttpEngine,
    ) -> Result<Self> {
        let cloud = crate::metadata::cloud::CloudService::desktop(metadata.clone());
        Self::open_with_cloud(metadata, limiter, http, cloud)
    }
    pub(crate) fn open_with_cloud(
        metadata: MetadataClient,
        limiter: RequestLimiter,
        http: HttpEngine,
        cloud: crate::metadata::cloud::CloudService,
    ) -> Result<Self> {
        let lease = metadata.claim_service()?;
        let credentials = metadata.clone();
        // 逐跳读取当前数据空间的小型密文，变更设置不产生调度命令。
        let http = http.with_hf_tokens(std::sync::Arc::new(move || {
            let credentials = credentials.clone();
            Box::pin(async move {
                credentials
                    .hf_token()
                    .map_err(|_| ())?
                    .resolve()
                    .await
                    .map_err(|_| ())
            })
        }));
        let resources = Resources {
            cloud: cloud.clone(),
            metadata,
            http,
            ftp_pool: Default::default(),
            // 每份工作最多占用一个缓冲，排队者也计入，避免持有响应的任务等待排队者归还缓冲。
            budget: BufferBudget::new(6 * 48, opentdm_engine::http::BUFFER_SIZE)
                .map_err(|_| ServiceError::new(ErrorCode::Internal))?,
        };
        let (sender, receiver) = tokio::sync::mpsc::channel(65);
        let (revisions, revision) = watch::channel(1);
        let (finished, done) = watch::channel(false);
        let (ready, startup) = mpsc::sync_channel(1);
        let drop_request = CancellationToken::new();
        let dropped = drop_request.clone();
        let worker = std::thread::Builder::new()
            .name("opentdm-tasks".into())
            .spawn(move || {
                let _lease = lease;
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| ServiceError::new(ErrorCode::Internal));
                let result = match runtime {
                    Ok(runtime) => runtime.block_on(async {
                        match Actor::restore(resources, limiter, revisions, dropped).await {
                            Ok(actor) => {
                                let _ = ready.send(Ok(()));
                                actor.run(receiver).await
                            }
                            Err(error) => {
                                let _ = ready.send(Err(error.clone()));
                                Err(error)
                            }
                        }
                    }),
                    Err(error) => {
                        let _ = ready.send(Err(error.clone()));
                        Err(error)
                    }
                };
                finished.send_replace(true);
                result
            })
            .map_err(|_| ServiceError::new(ErrorCode::Internal))?;
        match startup.recv() {
            Ok(Ok(())) => Ok(Self {
                client: TaskClient {
                    cloud,
                    sender,
                    slots: Arc::new(Semaphore::new(64)),
                    stop_slot: Arc::new(Semaphore::new(1)),
                    revision,
                },
                worker: Some(worker),
                drop_request,
                done,
            }),
            result => {
                let _ = worker.join();
                Err(result
                    .ok()
                    .and_then(|value| value.err())
                    .unwrap_or(ServiceError::new(ErrorCode::Internal)))
            }
        }
    }
    /// 客户端共享同一个命令入口、调度器和资源额度，不创建第二套任务管理状态。
    pub fn client(&self) -> TaskClient {
        self.client.clone()
    }
    /// 内部服务关闭先暂停所有工作并等待保存；失败返回后服务仍在，允许再次保存／停止。
    pub async fn stop(&mut self) -> Result<()> {
        if self.worker.is_none() {
            return Ok(());
        }
        if !*self.done.borrow() {
            self.client.stop_request().await?;
        }
        while !*self.done.borrow() {
            self.done
                .changed()
                .await
                .map_err(|_| ServiceError::new(ErrorCode::Internal))?;
        }
        self.worker
            .take()
            .unwrap()
            .join()
            .map_err(|_| ServiceError::new(ErrorCode::Internal))?
    }
}
impl Drop for TaskService {
    /// 异常丢弃也取消生产并等待真实 I/O 退出；此兜底不回报已保存成功，正常路径须 await stop。
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.drop_request.cancel();
            let _ = worker.join();
        }
    }
}
impl TaskClient {
    /// 请求和挂起回执合计最多 64 个，队列满直接拒绝，不无界积累暂停等待者或新增准备。
    async fn call<T: Send + 'static>(
        &self,
        command: impl FnOnce(Reply<T>) -> Command,
    ) -> Result<T> {
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ServiceError::new(ErrorCode::Busy))?;
        let (sender, result) = oneshot::channel();
        self.sender
            .try_send(command(Reply::channel(sender, slot)))
            .map_err(|error| {
                ServiceError::new(match error {
                    tokio::sync::mpsc::error::TrySendError::Closed(_) => ErrorCode::Closed,
                    _ => ErrorCode::Busy,
                })
            })?;
        result
            .await
            .map_err(|_| ServiceError::new(ErrorCode::ResultUnknown))?
    }
    /// 停止命令有独立预留位置，普通请求和暂停回执占满时仍能取消准备及网络。
    async fn stop_request(&self) -> Result<()> {
        let slot = self
            .stop_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| ServiceError::new(ErrorCode::Busy))?;
        let (sender, result) = oneshot::channel();
        self.sender
            .try_send(Command::Stop(Reply::channel(sender, slot)))
            .map_err(|_| ServiceError::new(ErrorCode::Closed))?;
        result
            .await
            .map_err(|_| ServiceError::new(ErrorCode::ResultUnknown))?
    }
    /// 可靠接收只表示任务已持久登记；重复 key 必须携带相同的规范化输入。
    pub(crate) async fn add_cloud(&self, input: super::prepare::ValidatedAdd) -> Result<AddResult> {
        self.call(|reply| Command::Cloud(Box::new(input), reply))
            .await
    }
    pub async fn add(&self, request: AddRequest) -> Result<AddResult> {
        self.call(|reply| Command::Add(request, reply)).await
    }
    /// 一次冻结整批输入；信封拒绝在结果 error 中，通信未知保留 Result 错误通道。
    pub async fn add_batch(&self, request: BatchAddRequest) -> Result<BatchAddResult> {
        self.call(|reply| Command::AddBatch(request, reply)).await
    }
    /// 固定目标在唯一调度边界一起登记；关闭表单或丢弃 future 不取消已接收的操作。
    pub async fn control_batch(&self, request: BatchControlRequest) -> Result<BatchControlResult> {
        self.call(|reply| Command::ControlBatch(request, reply))
            .await
    }
    /// 暂停成功晚于实际停写、文件同步、检查点和状态提交；保存失败明确返回。
    pub async fn pause(&self, id: String) -> Result<()> {
        self.call(|reply| Command::Pause(id, reply)).await
    }
    /// 继续前重新验证来源与目标，成功只表示已可靠排队。
    pub async fn resume(&self, id: String) -> Result<()> {
        self.call(|reply| Command::Resume(id, false, reply)).await
    }
    /// 失败重试沿用任务 ID 和已保存范围，不重建提交身份、不自动采用变化的新源。
    pub async fn retry(&self, id: String) -> Result<()> {
        self.call(|reply| Command::Resume(id, true, reply)).await
    }
    /// 核验新地址并原子切换到下一轮下载。仅显式确认重下时可放弃原断点。
    pub async fn renew_source(&self, request: RenewRequest) -> Result<()> {
        if request.url.len() > 8192 || request.id.len() > 128 {
            return Err(ServiceError::new(ErrorCode::InvalidInput));
        }
        self.call(|reply| Command::Renew(request, reply)).await
    }
    /// 设置下一轮偏好，正在执行的连接数与逻辑区间不受影响。
    pub async fn set_connections(&self, id: String, connections: u8) -> Result<()> {
        self.set_preferences(id, connections, None).await
    }
    pub async fn scheduling(&self, config: Option<Scheduling>) -> Result<Scheduling> {
        self.call(|reply| Command::Scheduling(config, reply)).await
    }
    pub async fn set_preferences(
        &self,
        id: String,
        connections: u8,
        priority: Option<u8>,
    ) -> Result<()> {
        self.call(|reply| Command::Connections(id, connections, priority, reply))
            .await
    }
    /// 轻量列表与变更通知使用同一 revision，快照不包含原始来源、认证信息和工作记录。
    pub async fn list(&self) -> Result<TaskSnapshot> {
        self.call(Command::List).await
    }
    /// 单任务详情至多 48 个区间，不扫描所有工作文件或全量历史回执。
    pub async fn details(&self, id: String) -> Result<TaskDetails> {
        self.call(|reply| Command::Details(id, reply)).await
    }
    /// 当前实际活动、准备、等待和 HTTP／应用缓冲额度分别报告，不把并发偏好当实际连接。
    pub async fn resources(&self) -> Result<ResourceSnapshot> {
        self.call(Command::Resources).await
    }
    /// 内容齐备后只返回完成处理候选，后续发布器必须检查持久代次和意图，不伪造 completed。
    pub async fn completion_candidate(&self, id: String) -> Result<CompletionCandidate> {
        self.call(|reply| Command::Completion(id, reply)).await
    }
    /// watch 仅保留最新版本；空闲不轮询或产生无变化通知。
    pub fn watch_revision(&self) -> watch::Receiver<u64> {
        self.revision.clone()
    }
}
