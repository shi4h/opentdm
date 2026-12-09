//! 应用持有服务与数据库，统一负责用户确认后的停止顺序和实例锁寿命。
use super::{types::*, TaskClient, TaskService};
use crate::metadata::MetadataStore;
use futures_util::{future::BoxFuture, FutureExt};
use opentdm_engine::http::CancellationToken;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// 来源工作必须持有此登记直到网络和实际 I/O 结束，退出方通过额度归还确认完成。
pub struct SourceWork {
    _permit: OwnedSemaphorePermit,
    pub cancellation: CancellationToken,
}
pub struct Application {
    service: Option<TaskService>,
    stopping: Option<BoxFuture<'static, (TaskService, Result<()>)>>,
    client: TaskClient,
    store: Option<MetadataStore>,
    cancel: CancellationToken,
    source_slots: Arc<Semaphore>,
}
impl Application {
    /// 桌面定位只接受任务身份，核验已发布对象后返回登记路径，不接收外部命令或文件参数。
    pub fn completed_path(
        &self,
        id: String,
    ) -> impl std::future::Future<Output = Result<PathBuf>> + Send + 'static {
        let pending = self.credentials().and_then(|c| Ok(c.task_row(id)?));
        async move {
            let row = pending?.resolve().await?;
            if row.state != "completed" {
                return Err(ServiceError::new(ErrorCode::InvalidState));
            }
            tokio::task::spawn_blocking(move || {
                let runtime = row
                    .runtime
                    .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?;
                let dir =
                    crate::files::TargetDirectory::open(std::path::Path::new(&runtime.directory))
                        .map_err(super::prepare::file_error)?;
                let record = runtime
                    .work
                    .ok_or(ServiceError::new(ErrorCode::RecoveryUnavailable))?;
                let _file = dir
                    .published_reader(&record)
                    .map_err(super::prepare::file_error)?;
                Ok(PathBuf::from(runtime.directory).join(record.final_name))
            })
            .await
            .map_err(|_| ServiceError::new(ErrorCode::Internal))?
        }
    }
    /// 打开同一数据根的服务与实例锁，启动出错时按所有权逆序释放资源。
    // 启动时尚无任务回执。保留开库错误类别，避免把未知库、占用和路径问题都显示为保存失败。
    pub fn open(root: PathBuf) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let store = MetadataStore::open(root)?;
        let service = TaskService::open(store.client())?;
        Ok(Self {
            client: service.client(),
            service: Some(service),
            stopping: None,
            store: Some(store),
            cancel: CancellationToken::new(),
            source_slots: Arc::new(Semaphore::new(4)),
        })
    }
    /// 退出确认后停止接收凭据操作，关闭数据库前将已接收的请求排空。
    fn credentials(&self) -> Result<crate::metadata::MetadataClient> {
        if self.cancel.is_cancelled() {
            return Err(ServiceError::new(ErrorCode::Closed));
        }
        Ok(self
            .store
            .as_ref()
            .ok_or(ServiceError::new(ErrorCode::Closed))?
            .client())
    }
    /// BT 服务共用同一数据库客户端；确认退出后不再提供。
    pub fn metadata(&self) -> Result<crate::metadata::MetadataClient> {
        self.credentials()
    }
    /// 凭据面板仅显示可读取状态，账号权限由下载响应判定。
    pub fn hf_token_status(
        &self,
    ) -> impl std::future::Future<Output = Result<bool>> + Send + 'static {
        let pending = self.credentials().and_then(|c| Ok(c.hf_token_status()?));
        async move { Ok(pending?.resolve().await?) }
    }
    /// 保存和替换使用同一原子操作，失败的下载由用户手动重试。
    pub fn save_hf_token(
        &self,
        token: String,
    ) -> impl std::future::Future<Output = Result<()>> + Send + 'static {
        let pending = self.credentials().and_then(|c| Ok(c.save_hf_token(token)?));
        async move { Ok(pending?.resolve().await?) }
    }
    /// 删除当前空间的凭据，重复清除仍可得到成功回执。
    pub fn clear_hf_token(&self) -> impl std::future::Future<Output = Result<()>> + Send + 'static {
        let pending = self.credentials().and_then(|c| Ok(c.clear_hf_token()?));
        async move { Ok(pending?.resolve().await?) }
    }
    /// 窗口可以在确认期间继续使用原客户端，真正停止由显式确认触发。
    pub fn client(&self) -> TaskClient {
        self.client.clone()
    }
    /// 给外部来源刷新登记有界责任，确认退出后禁止再启动新刷新。
    pub fn source_work(&self) -> Result<SourceWork> {
        if self.cancel.is_cancelled() {
            return Err(ServiceError::new(ErrorCode::Closed));
        }
        let permit = self
            .source_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ServiceError::new(ErrorCode::Busy))?;
        Ok(SourceWork {
            _permit: permit,
            cancellation: self.cancel.child_token(),
        })
    }
    /// 拒绝退出保留原任务。超时保留停止 future、数据库与锁，再次确认可继续等待或重试保存。
    pub async fn shutdown(&mut self, confirmed: bool, timeout: Duration) -> Result<bool> {
        if !confirmed && !self.cancel.is_cancelled() {
            return Ok(false);
        }
        if self.store.is_none() {
            return Ok(true);
        }
        self.cancel.cancel();
        // 停止信号和回执保存在应用中，超时不会丢弃进行中的真实停止操作。
        if self.stopping.is_none() {
            let mut service = self.service.take().expect("拥有任务服务");
            self.stopping = Some(
                async move {
                    let result = service.stop().await;
                    (service, result)
                }
                .boxed(),
            );
        }
        let until = tokio::time::Instant::now() + timeout;
        let (service, result) = tokio::time::timeout_at(until, self.stopping.as_mut().unwrap())
            .await
            .map_err(|_| ServiceError::new(ErrorCode::StillStopping))?;
        self.stopping = None;
        self.service = Some(service);
        result?;
        // 最后一份来源责任释放后才关闭 SQLite 并释放实例锁。
        let _all = tokio::time::timeout_at(until, self.source_slots.acquire_many(4))
            .await
            .map_err(|_| ServiceError::new(ErrorCode::StillStopping))?
            .map_err(|_| ServiceError::new(ErrorCode::Closed))?;
        self.store.as_mut().unwrap().stop()?;
        self.store.take();
        Ok(true)
    }
}
