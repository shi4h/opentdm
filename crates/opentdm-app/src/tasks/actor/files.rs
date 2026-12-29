//! 发布与清理共用有界文件执行队列，后台只携带任务身份，所有投影与回执仍由调度器裁决。
use super::*;
use crate::metadata::{DeleteResult, TaskVersion};
use std::collections::HashSet;

type FileEvent = (String, bool, u64, Result<Option<Conversion>>);
#[derive(Default)]
pub(super) struct FileJobs {
    pub(super) queue: VecDeque<(String, bool)>,
    pub(super) running: FuturesUnordered<BoxFuture<'static, FileEvent>>,
    publishing: HashSet<String>,
    publish_replies: HashMap<String, Vec<Reply<()>>>,
    after_publish: HashMap<String, Vec<Reply<()>>>,
    pub(super) removing: HashMap<String, Vec<Reply<()>>>,
}
impl FileJobs {
    /// 启动只为待发布记录安排本地核验，删除责任保留到用户明确重试。
    pub(super) fn restore(entries: &BTreeMap<String, Entry>) -> Self {
        let queue = entries
            .values()
            .filter(|e| e.view.state == "finalizing")
            .map(|e| (e.view.id.clone(), false))
            .collect();
        Self {
            queue,
            ..Self::default()
        }
    }
    /// 退出屏障覆盖文件线程、排队发布与已登记的所有删除回执。
    pub(super) fn idle(&self) -> bool {
        self.queue.is_empty() && self.running.is_empty() && self.removing.is_empty()
    }
}
impl Actor {
    /// 最多两个文件操作并行；阻塞摘要计算与 NTFS 操作不占用服务事件线程。
    pub(super) fn schedule_files(&mut self) {
        while self.files.running.len() < 2 {
            let Some((id, remove)) = self.files.queue.pop_front() else {
                break;
            };
            if !remove {
                if self.files.removing.contains_key(&id) {
                    continue;
                }
                self.files.publishing.insert(id.clone());
            }
            let meta = self.resources.metadata.clone();
            let key = id.clone();
            self.files.running.push(
                async move {
                    // 会话取消后已经派发的阻塞读取仍可能持有句柄。
                    let opening = meta.media.files(&key).write_owned().await;
                    let started = std::time::Instant::now();
                    let result = tokio::task::spawn_blocking(move || {
                        let _opening = opening;
                        let row = meta.task_row(key)?.blocking_wait()?;
                        if remove {
                            super::super::disposition::cleanup(&meta, &row).map(|()| None)
                        } else {
                            super::super::disposition::publish(&meta, &row)
                        }
                    })
                    .await
                    .unwrap_or(Err(ServiceError::new(ErrorCode::Internal)));
                    let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                    (id, remove, elapsed_ms, result)
                }
                .boxed(),
            );
        }
    }
    /// 同一任务正在发布时先等发布裁决，重复删除共享实际文件工作与回执。
    pub(super) async fn remove(&mut self, id: &str, reply: Reply<()>) {
        if self.files.publishing.contains(id) {
            self.files
                .after_publish
                .entry(id.into())
                .or_default()
                .push(reply);
            return;
        }
        if let Some(replies) = self.files.removing.get_mut(id) {
            replies.push(reply);
            return;
        }
        let result = self.reserve_delete(id).await;
        let generation = match result {
            Ok(DeleteResult::Deleted) => {
                reply.send(Ok(()));
                return;
            }
            Ok(DeleteResult::Pending(generation)) => generation,
            Err(error) => {
                reply.send(Err(error));
                return;
            }
        };
        // 已提交删除代次。此后任何暂停、重试或迟到写入均不能恢复下载责任。
        self.files.removing.insert(id.into(), vec![reply]);
        if let Some(waiting) = self.files.publish_replies.remove(id) {
            for reply in waiting {
                reply.send(Err(ServiceError::new(ErrorCode::Cancelled)));
            }
        }
        let entry = self.entries.get_mut(id).expect("已登记任务");
        entry.view.state = "removing".into();
        entry.view.generation = generation as u64;
        entry.view.operation = Some(Operation::Saving);
        if let Some(activity) = &mut entry.activity {
            activity.cancel.cancel();
            self.sweep_cancelled = true;
            if let Some(mut held) = activity.held.take() {
                drop(held.run.finish_io().await);
                entry.activity = None;
                self.files.queue.push_back((id.into(), true));
            }
        } else {
            self.files.queue.push_back((id.into(), true));
        }
        self.changed();
    }
    /// 通过持久状态取得最新代次；已删除任务按回执幂等确认。
    async fn reserve_delete(&self, id: &str) -> Result<DeleteResult> {
        let generation = match self.row(id).await {
            Ok(row) => {
                // 缺恢复上下文的旧任务不能猜测工作归属，已完成记录可以仅移除元数据。
                if row.runtime.is_none() && !matches!(row.state.as_str(), "completed" | "removing")
                {
                    return Err(ServiceError::new(ErrorCode::RecoveryUnavailable));
                }
                row.generation
            }
            Err(error) if error.code == ErrorCode::NotFound => 0,
            Err(error) => return Err(error),
        };
        Ok(self
            .resources
            .metadata
            .begin_delete(TaskVersion {
                task_id: id.into(),
                generation,
            })?
            .resolve()
            .await?)
    }
    /// 已经进入 removing 的准备／传输只释放资源；原操作回执不能虚报暂停或恢复成功。
    pub(super) fn release_removal(
        &mut self,
        id: &str,
        action: Option<Reply<()>>,
        pauses: &mut Vec<Reply<()>>,
    ) {
        for reply in action.into_iter().chain(pauses.drain(..)) {
            reply.send(Err(ServiceError::new(ErrorCode::Cancelled)));
        }
        self.files.queue.push_back((id.into(), true));
    }
    /// 发布失败可在原代次重试，重复点击只增加等待者，不重复启动同一文件的操作。
    pub(super) fn retry_publication(&mut self, id: String, reply: Reply<()>) {
        self.files
            .publish_replies
            .entry(id.clone())
            .or_default()
            .push(reply);
        if !self.files.publishing.contains(&id)
            && !self.files.queue.iter().any(|(key, _)| key == &id)
        {
            self.files.queue.push_back((id, false));
        }
    }
    /// 回执晚于真实文件工作结束与元数据提交；失败保留记录和责任供手动重试。
    pub(super) async fn file_finished(&mut self, (id, remove, elapsed_ms, raw): FileEvent) {
        let conversion = raw.as_ref().ok().copied().flatten();
        let result: Result<()> = raw.map(|_| ());
        if self.closing
            && result
                .as_ref()
                .is_err_and(|e| e.code == ErrorCode::SaveFailed)
        {
            self.close_failed = true;
        }
        if remove {
            if result.is_ok() {
                self.entries.remove(&id);
            } else if let Some(entry) = self.entries.get_mut(&id) {
                entry.view.error = result.as_ref().err().map(|e| e.code);
                entry.view.operation = None;
            }
            for reply in self.files.removing.remove(&id).unwrap_or_default() {
                reply.send(result.clone());
            }
        } else {
            self.files.publishing.remove(&id);
            for reply in self.files.publish_replies.remove(&id).unwrap_or_default() {
                reply.send(result.clone());
            }
            if let Some(entry) = self.entries.get_mut(&id) {
                if let Some(metrics) = entry.metrics.as_mut() {
                    metrics.finalize_ms = elapsed_ms;
                }
                if result.is_ok() {
                    entry.view.state = "completed".into();
                    entry.view.conversion = conversion;
                    entry.view.error = None;
                } else {
                    entry.view.error = result.as_ref().err().map(|e| e.code);
                }
            }
            for reply in self.files.after_publish.remove(&id).unwrap_or_default() {
                self.remove(&id, reply).await;
            }
        }
        self.changed();
    }
}
