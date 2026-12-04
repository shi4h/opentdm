//! 批次登记与回执汇总属于唯一调度器；每批只有一个汇总 future，子项复用既有准备队列。
use super::*;
use std::collections::HashSet;
use tokio::sync::mpsc;

pub(super) enum BatchEvent {
    Add([u8; 32], Result<BatchAddResult>),
    Control(Reply<BatchControlResult>, Result<BatchControlResult>),
}

/// 每项恰好一个回执，通道容量等于已验证目标数；缺回执或执行未知使整批走未知通道。
async fn collect<T>(
    mut receiver: mpsc::Receiver<(usize, Result<T>)>,
    count: usize,
) -> Result<Vec<Result<T>>> {
    let mut rows: Vec<_> = (0..count).map(|_| None).collect();
    for _ in 0..count {
        let (index, result) = receiver
            .recv()
            .await
            .ok_or(ServiceError::new(ErrorCode::ResultUnknown))?;
        // 输入位置由调度器捕获；异常重复绝不能覆盖先前已确认的另一项结果。
        if index >= count || rows[index].is_some() {
            return Err(ServiceError::new(ErrorCode::ResultUnknown));
        }
        // 已有部分副作用时不能把未知项编码为确定拒绝，否则前端可能允许更换输入重发。
        if result
            .as_ref()
            .is_err_and(|error| error.code == ErrorCode::ResultUnknown)
        {
            return Err(ServiceError::new(ErrorCode::ResultUnknown));
        }
        rows[index] = Some(result);
    }
    Ok(rows.into_iter().map(Option::unwrap).collect())
}
/// 封装子项索引，只有固定容量通道接收结果；调用者关闭表单不取消这些回执所有者。
fn item_reply<T: Send + 'static>(
    sender: &mpsc::Sender<(usize, Result<T>)>,
    index: usize,
) -> Reply<T> {
    let sender = sender.clone();
    Reply::callback(move |result| {
        let _ = sender.try_send((index, result));
    })
}
impl Actor {
    /// 完整信封验证后才注册批次；最多四份不同新增快照，重复快照共用原工作与最终回执。
    pub(super) async fn add_batch(
        &mut self,
        mut input: BatchAddRequest,
        reply: Reply<BatchAddResult>,
    ) {
        let fingerprint = match input.validate() {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                reply.send(Ok(BatchAddResult::rejected(error)));
                return;
            }
        };
        // 相同快照的重复确认不占第二批执行额度，回执等待者仍受普通 64 个入口约束。
        if let Some(replies) = self.batch_adds.get_mut(&fingerprint) {
            replies.push(reply);
            return;
        }
        if self.batch_adds.len() >= 4 {
            reply.send(Ok(BatchAddResult::rejected(ServiceError::new(
                ErrorCode::Busy,
            ))));
            return;
        }
        // 注册先于子项准备，因此即使用户立即关闭表单，退出仍能找到整批责任。
        self.batch_adds.insert(fingerprint, vec![reply]);
        let (sender, receiver) = mpsc::channel(input.items.len());
        for (index, item) in input.items.iter().enumerate() {
            let reply = item_reply(&sender, index);
            match input.input(item) {
                Ok(request) => self.add(request, reply).await,
                Err(error) => reply.send(Err(error)),
            }
        }
        drop(sender);
        // 汇总保持请求位置；原行号只由前端 key 关联，子集请求的 index 从零重新开始。
        self.batch_waits.push(
            async move {
                let results = collect(receiver, input.items.len()).await;
                // 单项提交回执未知时，整组保留原 key 重放；已接收项由持久幂等索引取回。
                let result = results.and_then(|results| {
                    if results.iter().any(|r| {
                        r.as_ref()
                            .is_err_and(|e| e.code == ErrorCode::ResultUnknown)
                    }) {
                        return Err(ServiceError::new(ErrorCode::ResultUnknown));
                    }
                    let mut batch = BatchAddResult::default();
                    for (index, (item, result)) in input.items.into_iter().zip(results).enumerate()
                    {
                        let mut row = BatchItemResult {
                            key: item.key,
                            index,
                            ..BatchItemResult::default()
                        };
                        // 部分成功只累计各自事实，单项失败不能撤销已提交任务。
                        match result {
                            Ok(accepted) => {
                                row.id = accepted.id;
                                batch.accepted += 1;
                            }
                            Err(error) => {
                                row.field = error.field.unwrap_or("form").into();
                                row.error = error.to_string();
                                batch.rejected += 1;
                            }
                        }
                        // 输出顺序固定为请求顺序，与实际探测完成顺序无关。
                        batch.items.push(row);
                    }
                    Ok(batch)
                });
                BatchEvent::Add(fingerprint, result)
            }
            .boxed(),
        );
    }
    /// 控制集合进入事件循环后一次登记，继续／重试的后续等待项也立即持有 Activity 操作身份。
    pub(super) async fn control_batch(
        &mut self,
        input: BatchControlRequest,
        reply: Reply<BatchControlResult>,
    ) {
        // 所有整体拒绝先于暂停／恢复，删除未就绪不能产生任何任务状态副作用。
        let rejection = input.validate().err().or_else(|| {
            if self.closing {
                Some(ServiceError::new(ErrorCode::Closed))
            } else if self.control_batches >= 4 {
                Some(ServiceError::new(ErrorCode::Busy))
            } else {
                None
            }
        });
        if let Some(error) = rejection {
            reply.send(Ok(BatchControlResult::rejected(error)));
            return;
        }
        self.control_batches += 1;
        let (sender, receiver) = mpsc::channel(input.ids.len());
        if input.action == ControlAction::Remove {
            // 服务一次收到固定集合，任务释放槽位前先登记整组删除操作。
            for (index, id) in input.ids.iter().enumerate() {
                self.remove(id, item_reply(&sender, index)).await;
            }
        } else if input.action == ControlAction::Pause {
            self.pause_batch(&input.ids, &sender).await;
        } else {
            // 此循环不等待网络且不进入 schedule，任何单项或其他批次都不能插入认领同一任务。
            for (index, id) in input.ids.iter().enumerate() {
                self.resume(
                    id.clone(),
                    input.action == ControlAction::Retry,
                    item_reply(&sender, index),
                );
            }
        }
        drop(sender);
        // 汇总属于服务跟踪集合，停止要等它发出全部真实保存结果后才能返回。
        self.batch_waits.push(
            async move {
                let result = collect(receiver, input.ids.len()).await.map(|results| {
                    let items = input
                        .ids
                        .into_iter()
                        .zip(results)
                        .map(|(id, result)| match result {
                            Ok(()) => ControlItemResult {
                                id,
                                notice: match input.action {
                                    ControlAction::Pause => "任务已暂停，断点已保存。",
                                    ControlAction::Remove => "任务已移除，最终文件保留。",
                                    _ => "来源与目标已核对，任务已排队。",
                                }
                                .into(),
                                error: String::new(),
                            },
                            Err(error) => ControlItemResult {
                                id,
                                error: error.to_string(),
                                notice: String::new(),
                            },
                        })
                        .collect();
                    BatchControlResult {
                        items,
                        error: String::new(),
                    }
                });
                BatchEvent::Control(reply, result)
            }
            .boxed(),
        );
    }
    /// 整组先移出补位队列并取消全部活动，再提交排队状态；事件循环期间不会启动任何被选队列项。
    async fn pause_batch(&mut self, ids: &[String], sender: &mpsc::Sender<(usize, Result<()>)>) {
        let mut queued = HashSet::new();
        for id in ids {
            if let Some(entry) = self.entries.get_mut(id) {
                if let Some(activity) = &mut entry.activity {
                    // 先取消整组生产，不能在逐项等待保存期间继续补位启动同组选中任务。
                    activity.pause = true;
                    activity.cancel.cancel();
                } else if entry.view.state == "queued" {
                    queued.insert(id.clone());
                }
            }
        }
        // 尚未开跑的任务没有磁盘写者，一次数据库事务即可保存暂停意图。
        self.queue.retain(|id| !queued.contains(id));
        let saved = self.save_queued_selection(&queued).await;
        for (index, id) in ids.iter().enumerate() {
            let reply = item_reply(sender, index);
            if queued.contains(id) {
                reply.send(saved.clone());
                continue;
            }
            // 已暂停项按混合状态契约明确“不适用”；正在暂停的活动项共用既有最终保存事实。
            if self
                .entries
                .get(id)
                .is_some_and(|entry| entry.activity.is_none() && entry.view.state == "paused")
            {
                reply.send(Err(ServiceError::new(ErrorCode::InvalidState)));
            } else {
                self.pause(id, reply).await;
            }
        }
    }
    /// 排队集合只做一次持久事务；失败时保留真实 queued 状态及保存错误，不伪报已暂停或自动补位。
    async fn save_queued_selection(&mut self, ids: &HashSet<String>) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let result = match self
            .resources
            .metadata
            .pause_selected_queued(ids.iter().cloned().collect())
        {
            Ok(pending) => pending.resolve().await,
            Err(error) => Err(error),
        };
        match result {
            Ok(rows) => {
                for (id, generation) in rows {
                    // 仅提交成功的代次能进入列表；失败分支保持原有持久状态。
                    let entry = self.entries.get_mut(&id).unwrap();
                    entry.view.state = "paused".into();
                    entry.view.generation = generation;
                    entry.view.operation = None;
                    entry.view.running_connections = None;
                    entry.view.error = None;
                }
                self.changed();
                Ok(())
            }
            Err(error) => {
                for id in ids {
                    self.entries.get_mut(id).unwrap().view.error = Some(ErrorCode::SaveFailed);
                }
                self.changed();
                Err(error.into())
            }
        }
    }
    /// 汇总也在服务退出跟踪内；完整回执发出后才释放批次额度，响应丢失不改变已提交结果。
    pub(super) fn finish_batch(&mut self, event: BatchEvent) {
        match event {
            BatchEvent::Add(fingerprint, mut result) => {
                if let Ok(batch) = &mut result {
                    for item in &mut batch.items {
                        if let Some(entry) = self.entries.get(&item.id) {
                            item.filename = entry.view.filename.clone();
                        }
                    }
                }
                // 文件名取已接收任务投影，不回显原 URL 或底层探测错误。
                if let Some(replies) = self.batch_adds.remove(&fingerprint) {
                    for reply in replies {
                        reply.send(result.clone());
                    }
                }
            }
            BatchEvent::Control(reply, result) => {
                self.control_batches -= 1;
                reply.send(result);
            }
        }
    }
}
