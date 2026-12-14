//! 独立 V2 元数据：专用线程独占 SQLite，通过有界业务命令访问，不向调用者暴露连接。
mod bt;
pub mod cloud;
mod credentials;
mod database;
mod disposition;
mod lifecycle;
mod transactions;
mod types;
pub use bt::*;
pub(crate) use lifecycle::*;
pub use types::*;

use rusqlite::Connection;
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, SyncSender, TrySendError},
    thread::{self, JoinHandle},
};
use tokio::sync::oneshot;

type Job = Box<dyn FnOnce(&mut Connection, &Path) + Send>;
enum Command {
    Execute(Job),
    Shutdown(mpsc::SyncSender<Result<()>>),
}

/// 已入队请求的结果。丢弃等待者不会撤销事务，结果丢失必须按原身份查询或重试。
pub struct Pending<T>(oneshot::Receiver<Result<T>>);
impl<T> Pending<T> {
    /// 异步服务等待结果，不占用 UI 或执行器线程；通道断开不能推断事务未提交。
    pub async fn resolve(self) -> Result<T> {
        self.0.await.map_err(|_| Error::ResultUnknown)?
    }

    /// 仅供同步启动、测试和专用线程使用，禁止在 UI 回调或异步运行时中调用。
    pub fn blocking_wait(self) -> Result<T> {
        self.0.blocking_recv().map_err(|_| Error::ResultUnknown)?
    }
}

#[derive(Clone)]
pub struct MetadataClient {
    pub(crate) media: crate::media::Registry,
    pub(crate) admission: crate::tasks::scheduling::Admission,
    sender: SyncSender<Command>,
    cloud_operations: std::sync::Arc<tokio::sync::Mutex<()>>,
    service_claim: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub struct MetadataStore {
    client: MetadataClient,
    worker: Option<JoinHandle<Result<()>>>,
    info: DatabaseInfo,
}

impl MetadataStore {
    /// 启动期同步打开数据根和单写者；拿到实例锁并完成身份／配置核验后才允许显示窗口。
    pub fn open(directory: PathBuf) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (ready, startup) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("opentdm-metadata".into())
            .spawn(move || {
                // 锁在连接之前创建、之后释放；异常退出由系统释放，绝不通过删除锁文件“解锁”。
                let lock = match crate::data_root::lock_root(&directory) {
                    Ok(lock) => lock,
                    Err(error) => {
                        let _ = ready.send(Err(error.clone()));
                        return Err(error);
                    }
                };
                let (mut connection, info) = match database::open(&directory) {
                    Ok(opened) => opened,
                    Err(error) => {
                        let _ = ready.send(Err(error.clone()));
                        return Err(error);
                    }
                };
                if ready.send(Ok(info)).is_err() {
                    return Err(Error::Closed);
                }
                // 所有业务 SQL 和备份由这一个线程执行；下载内容的网络、文件同步和哈希在任务线程执行。
                while let Ok(command) = receiver.recv() {
                    match command {
                        Command::Execute(job) => job(&mut connection, &directory),
                        Command::Shutdown(reply) => match connection.close() {
                            Ok(()) => {
                                let _ = reply.send(Ok(()));
                                break;
                            }
                            Err((retained, error)) => {
                                // SQLite 关闭失败时归还连接；单写者继续持锁供同一应用重试。
                                connection = retained;
                                let _ = reply.send(Err(error.into()));
                            }
                        },
                    }
                }
                // 正常关闭已获 SQLite 确认，线程退出时最后释放实例锁。
                drop(lock);
                Ok(())
            })?;
        match startup.recv().map_err(|_| Error::Closed)? {
            Ok(info) => Ok(Self {
                client: MetadataClient {
                    media: Default::default(),
                    admission: Default::default(),
                    sender,
                    cloud_operations: Default::default(),
                    service_claim: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                },
                worker: Some(worker),
                info,
            }),
            Err(error) => {
                let _ = worker.join();
                Err(error)
            }
        }
    }

    /// 客户端可克隆，但每个实例仍共用同一有界队列和数据库连接。
    pub fn client(&self) -> MetadataClient {
        self.client.clone()
    }

    /// 返回启动实际回读值，供报告核对；不包含任务内容和运行路径。
    pub fn info(&self) -> &DatabaseInfo {
        &self.info
    }

    /// 先处理排在关闭之前的请求，再关闭连接并释放锁；调用方必须先停止业务生产者。
    pub fn close(mut self) -> Result<()> {
        self.stop()
    }

    /// 同步收尾只用于应用已经停止接收工作的阶段，后续下载退出协议仍由 V2-09 负责。
    pub(crate) fn stop(&mut self) -> Result<()> {
        if self.worker.is_some() {
            let (reply, receipt) = mpsc::sync_channel(1);
            self.client
                .sender
                .send(Command::Shutdown(reply))
                .map_err(|_| Error::Closed)?;
            receipt.recv().map_err(|_| Error::ResultUnknown)??;
            let worker = self.worker.take().unwrap();
            worker.join().map_err(|_| Error::ResultUnknown)??;
        }
        Ok(())
    }
}

impl Drop for MetadataStore {
    /// 即使窗口构建失败也等待数据库线程退出，不能让线程脱离锁的所有者继续写入。
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl MetadataClient {
    /// 仅测试终态事务失败，核对停止不能忽略尚未保存的排队／暂停状态。
    #[cfg(test)]
    pub(crate) fn reject_test_states(&self, reject: bool) -> Result<Pending<()>> {
        self.enqueue(move |connection,_|{connection.execute_batch(if reject{"CREATE TEMP TRIGGER reject_state BEFORE UPDATE OF state ON tasks BEGIN SELECT RAISE(ABORT,'test state fault'); END;"}else{"DROP TRIGGER reject_state;"})?;Ok(())})
    }
    /// 一个元数据实例只能拥有一个调度器，重复启动不会各自开放三个活动槽位。
    pub(crate) fn claim_service(&self) -> Result<ServiceLease> {
        self.service_claim
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map_err(|_| Error::AlreadyRunning)?;
        Ok(ServiceLease(self.service_claim.clone()))
    }
    /// 仅测试创建临时连接触发器，验证提交失败仍保留原检查点；生产构建没有该入口。
    #[cfg(test)]
    pub(crate) fn reject_test_writes(&self, reject: bool) -> Result<Pending<()>> {
        self.enqueue(move |connection,_|{connection.execute_batch(if reject{"CREATE TEMP TRIGGER reject_progress BEFORE UPDATE OF saved ON ranges BEGIN SELECT RAISE(ABORT,'test fault'); END;"}else{"DROP TRIGGER reject_progress;"})?;Ok(())})
    }
    /// 入队前完成验证，队列满即明确拒绝；不为等待入队创建无界任务或缓冲。
    pub(crate) fn enqueue<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection, &Path) -> Result<T> + Send + 'static,
    ) -> Result<Pending<T>> {
        let (reply, result) = oneshot::channel();
        let command = Command::Execute(Box::new(move |connection, root| {
            // 即使接收端已取消也执行已接受命令，幂等身份用于消除未知结果。
            let _ = reply.send(operation(connection, root));
        }));
        self.sender.try_send(command).map_err(|error| match error {
            TrySendError::Full(_) => Error::Busy,
            TrySendError::Disconnected(_) => Error::Closed,
        })?;
        Ok(Pending(result))
    }

    /// 接收一项提交并保存暂停记录；本层不会联网、启动下载或读取 V1 数据。
    pub fn accept(&self, input: Submission) -> Result<Pending<Acceptance>> {
        if !types::valid_id(&input.key)
            || !types::valid_id(&input.task_id)
            || !types::valid_text(&input.source_locator, 8192)
            || !types::valid_text(&input.target_path, 32768)
            || !(1..=48).contains(&input.connections)
            || (input.connections > 32 && !input.source_locator.starts_with("cloud-v1:"))
        {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::accept(connection, input))
    }

    /// 登记完整且连续的半开区间计划；只允许零保存量，不能伪造文件同步证明。
    pub fn begin_run(&self, plan: RunPlan) -> Result<Pending<i64>> {
        if !types::valid_id(&plan.task_id)
            || !(0..=MAX_INTEGER).contains(&plan.expected_generation)
            || !(0..=MAX_INTEGER).contains(&plan.total_bytes)
            || !types::valid_text(&plan.work_identity, 256)
            || plan.ranges.len() > 48
        {
            return Err(Error::InvalidInput);
        }
        let mut end = 0;
        // 全覆盖布局避免范围间空洞；零字节任务采用空区间集合。
        for range in &plan.ranges {
            if range.start != end
                || range.end <= range.start
                || range.end > plan.total_bytes
                || range.saved != 0
            {
                return Err(Error::InvalidInput);
            }
            end = range.end;
        }
        if end != plan.total_bytes {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::begin_run(connection, plan))
    }

    /// 只有真实文件同步证明可进入检查点通道；传入数字或网络接收量不能替代证明。
    pub fn commit_checkpoint(&self, proof: SyncedCheckpoint) -> Result<Pending<()>> {
        if !types::valid_id(&proof.task_id)
            || !types::valid_text(&proof.work_identity, 256)
            || proof.saved_prefixes.len() > 48
        {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::checkpoint(connection, proof))
    }

    /// 读取单任务的持久写入计划，恢复只使用已提交范围，不根据工作文件长度追加进度。
    pub fn read_writer_plan(
        &self,
        id: String,
    ) -> Result<Pending<opentdm_engine::writer::WriterPlan>> {
        if !types::valid_id(&id) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::writer_plan(connection, &id))
    }

    /// 完整重下或区间回退先提交失效事实，提交失败时禁止覆盖旧内容，其他区间保存量不变。
    pub fn invalidate_range(&self, input: InvalidateRange) -> Result<Pending<i64>> {
        if !types::valid_id(&input.task_id)
            || !types::valid_text(&input.work_identity, 256)
            || input.range >= 48
        {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::invalidate_range(connection, input))
    }

    /// 工作窃取的拆分事务；成功后新布局才可出现在检查点中，失败由调用方作任务级错误处理。
    pub fn split_range(&self, input: SplitRange) -> Result<Pending<()>> {
        if !types::valid_id(&input.task_id)
            || !types::valid_text(&input.work_identity, 256)
            || input.victim >= 48
        {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::split_range(connection, input))
    }

    /// 持久化删除责任，不执行物理删除；返回代次供后续停止写入和清理协议关联。
    pub fn begin_delete(&self, version: TaskVersion) -> Result<Pending<DeleteResult>> {
        if !types::valid_id(&version.task_id) || !(0..=MAX_INTEGER).contains(&version.generation) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::begin_delete(connection, version))
    }

    /// 只能凭文件生命周期层的完成证明释放名额，UI 不能直接调用数字版本结束删除。
    pub fn finish_delete(&self, proof: CleanupCompleted) -> Result<Pending<()>> {
        if !types::valid_id(&proof.version.task_id) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, root| {
            let v = &proof.version;
            let pending: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM ftp_logins f JOIN intents i ON i.task_id=f.task_id JOIN tasks t ON t.id=i.task_id WHERE f.task_id=?1 AND i.kind='delete' AND i.generation=?2 AND t.generation=?2 AND t.state='removing')", rusqlite::params![v.task_id,v.generation], |r| r.get(0))?;
            if pending { credentials::ftp::erase(connection, root, &v.task_id)?; }
            transactions::finish_delete(connection, proof)
        })
    }

    /// 使用任务 ID 游标分页；空游标表示第一页，单页最多 PAGE_SIZE 条。
    pub fn list_tasks(&self, after: String) -> Result<Pending<Vec<TaskRecord>>> {
        if !after.is_empty() && !types::valid_id(&after) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::list(connection, &after))
    }

    /// 单任务详情最多 48 个区间，不提供全库范围或回执导出接口。
    pub fn read_ranges(&self, id: String) -> Result<Pending<Vec<RangeRecord>>> {
        if !types::valid_id(&id) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, _| transactions::read_ranges(connection, &id))
    }

    /// 显式生成数据根内一致元数据快照，不覆盖同名备份；没有新增桌面备份产品功能。
    pub fn backup_metadata(&self, label: String) -> Result<Pending<()>> {
        if !types::valid_id(&label) {
            return Err(Error::InvalidInput);
        }
        self.enqueue(move |connection, root| transactions::backup(connection, root, &label))
    }
}

#[cfg(test)]
mod tests;
