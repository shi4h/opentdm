use super::*;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use tokio::sync::Semaphore;

/// 同一计划的 worker 共用本轮槽位；区间集合只因工作窃取“拆分”而增长，总数不超过 48。
struct RangeObserver {
    quota: Arc<AtomicBool>,
    streaming: Arc<AtomicBool>,
    retry: tokio::sync::watch::Receiver<RetrySnapshot>,
}
struct Slot {
    range: ByteRange,
    limit: Arc<AtomicU64>,
    reserved: Arc<AtomicBool>,
    observer: Option<RangeObserver>,
    backoff: crate::transfer::RangeBackoffSlot,
}
#[derive(Clone)]
pub struct DownloadPlan {
    engine: HttpEngine,
    source: Source,
    layout: Arc<Mutex<Vec<Slot>>>,
    connections: u8,
    slots: Arc<Semaphore>,
}

pub(super) struct RangeReservation {
    reserved: Arc<AtomicBool>,
}
impl Drop for RangeReservation {
    /// 完成、失败、取消和 future 丢弃均释放区间预约，同一区间不会积累重复等待者。
    fn drop(&mut self) {
        self.reserved.store(false, Ordering::Release);
    }
}
impl DownloadPlan {
    /// 没有可信版本只能实际开一路，不因用户设置 32 就伪造 32 个传输连接。
    pub(super) fn new(
        engine: HttpEngine,
        source: Source,
        connections: u8,
        layout: Vec<ByteRange>,
    ) -> Result<Self> {
        let maximum = if source.cloud.is_some() { 48 } else { 32 };
        if !(1..=maximum).contains(&connections) || !tiles(&layout, source.size) {
            return Err(Error::new(Stage::Input, Failure::InvalidInput));
        }
        if !source.can_resume() && layout.len() > 1 {
            return Err(Error::new(Stage::Input, Failure::InvalidInput));
        }
        let actual = if source.can_resume() { connections } else { 1 };
        let layout = layout
            .into_iter()
            .map(|range| Slot {
                range,
                limit: Arc::new(AtomicU64::new(range.end)),
                reserved: Default::default(),
                observer: None,
                backoff: Default::default(),
            })
            .collect();
        Ok(Self {
            engine,
            source,
            layout: Arc::new(Mutex::new(layout)),
            connections,
            slots: Arc::new(Semaphore::new(actual as usize)),
        })
    }
    fn slots(&self) -> std::sync::MutexGuard<'_, Vec<Slot>> {
        self.layout.lock().expect("读取区间布局")
    }
    /// 恢复能力来自真实探测，不能由本轮连接上限推断。
    pub fn resumable(&self) -> bool {
        self.source.can_resume()
    }
    /// 查询当前轮按逻辑区间排序的实际状态，已释放预约的旧重试观测不会计入活动，
    /// 但跨预算重领期间仍在生效的服务端退避窗口会继续如实暴露为 `retrying`。
    pub fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)> {
        let now = std::time::Instant::now();
        self.slots()
            .iter()
            .map(|slot| {
                if !slot.reserved.load(Ordering::Acquire) {
                    let active_backoff = slot.backoff.lock().expect("读取区间退避状态").and_then(
                        |(snapshot, until)| {
                            let remaining = until.saturating_duration_since(now);
                            if remaining.is_zero() {
                                None
                            } else {
                                let mut live = snapshot;
                                live.next_wait = remaining;
                                Some(live)
                            }
                        },
                    );
                    return match active_backoff {
                        Some(snapshot) => ("retrying", Some(snapshot)),
                        None => ("waiting", None),
                    };
                }
                let Some(observer) = slot.observer.as_ref() else {
                    return ("waitingResource", None);
                };
                if observer.quota.load(Ordering::Acquire) {
                    return ("waitingResource", None);
                }
                let snapshot = *observer.retry.borrow();
                if snapshot.next_wait.is_zero() {
                    ("transferring", None)
                } else {
                    ("retrying", Some(snapshot))
                }
            })
            .collect()
    }
    /// 登记或清除指定区间在跨预算重领期间的服务端退避状态。
    pub fn set_range_backoff(
        &self,
        index: usize,
        backoff: Option<(RetrySnapshot, std::time::Instant)>,
    ) {
        if let Some(slot) = self.slots().get(index) {
            *slot.backoff.lock().expect("写入区间退避状态") = backoff;
        }
    }
    /// 返回指定区间当前尚未到期的退避截止时刻；已到期返回 `None`。
    pub fn range_backoff_deadline(&self, index: usize) -> Option<std::time::Instant> {
        let now = std::time::Instant::now();
        self.slots().get(index).and_then(|slot| {
            slot.backoff
                .lock()
                .expect("读取区间退避状态")
                .and_then(|(_, until)| (until > now).then_some(until))
        })
    }
    /// 实时检查单个区间是否处于退避期，供写入线程执行动态拆分时零分配即时核对。
    pub fn is_range_backing_off(&self, index: usize) -> bool {
        let now = std::time::Instant::now();
        self.slots().get(index).is_some_and(|slot| {
            let has_deadline = slot
                .backoff
                .lock()
                .expect("读取区间退避状态")
                .is_some_and(|(_, until)| until > now);
            if has_deadline {
                return true;
            }
            slot.reserved.load(Ordering::Acquire)
                && slot
                    .observer
                    .as_ref()
                    .is_some_and(|obs| !obs.retry.borrow().next_wait.is_zero())
        })
    }
    /// 返回当前逻辑区间（含已发生的拆分），序号即账本序号，只追加不重排。
    pub fn ranges(&self) -> Vec<ByteRange> {
        self.slots().iter().map(|slot| slot.range).collect()
    }
    /// 返回保存的本轮偏好，实际活动数量还受来源能力及共享总额度约束。
    pub fn connections(&self) -> u8 {
        self.connections
    }
    /// 有空闲槽位且账本仍有拆分空间（普通 HTTP 与网盘均复用 48 区间账本上限，
    /// 将普通任务的 32 路并发上限与 48 区间拆分容量解耦，确保满并发后仍可治理慢连接拖尾）。
    pub fn has_idle_slot(&self) -> bool {
        self.source.can_resume() && self.slots.available_permits() > 0 && self.slots().len() < 48
    }
    /// 写入协调者已拆分账本后同步缩短受害区间并登记新区间，之后受害区间的传输读到新边界即完成。
    pub fn apply_split(&self, split: &crate::transfer::Split) {
        let mut slots = self.slots();
        let victim = &mut slots[split.victim];
        victim.limit.fetch_min(split.boundary, Ordering::AcqRel);
        victim.range.end = split.boundary;
        slots.push(Slot {
            range: ByteRange {
                start: split.boundary,
                end: split.end,
            },
            limit: Arc::new(AtomicU64::new(split.end)),
            reserved: Default::default(),
            observer: None,
            backoff: Default::default(),
        });
    }
    /// 排队等待本轮槽位可取消；槽位持有到区间结束、失败或 Drop，不创建后台 worker。
    pub async fn open_range(
        &self,
        index: usize,
        received_prefix: u64,
        cancel: CancellationToken,
    ) -> Result<Transfer> {
        let (range, limit, reserved, backoff) = {
            let slots = self.slots();
            let slot = slots
                .get(index)
                .ok_or_else(|| Error::new(Stage::Input, Failure::InvalidInput))?;
            (
                slot.range,
                slot.limit.clone(),
                slot.reserved.clone(),
                slot.backoff.clone(),
            )
        };
        // 区间总数有界，因此本轮槽位等待也有界，不能绕过 HTTP 队列上限无限排队。
        reserved
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::new(Stage::Quota, Failure::RangeBusy))?;
        // 仅清理已到期的旧退避；尚未到期的服务端退避截止时刻必须跨重开保留。
        {
            let mut guard = backoff.lock().expect("检查区间退避状态");
            if guard.is_some_and(|(_, until)| until <= std::time::Instant::now()) {
                *guard = None;
            }
        }
        self.slots()[index].observer = None;
        let reservation = RangeReservation { reserved };
        let slot = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::new(Stage::Quota, Failure::Cancelled)),
            slot = self.slots.clone().acquire_owned() => slot.map_err(|_| Error::new(Stage::Quota, Failure::Cancelled))?,
        };
        let mut transfer = self.engine.transfer(
            TransferRequest {
                source: self.source.clone(),
                range,
                received_prefix,
            },
            cancel,
        )?;
        self.slots()[index].observer = Some(RangeObserver {
            retry: transfer.watch_retry(),
            quota: transfer.quota_wait.clone(),
            streaming: transfer.streaming.clone(),
        });
        transfer.backoff = Some(backoff);
        transfer.limit = Some(limit);
        transfer.slot = Some(slot);
        transfer.reservation = Some(reservation);
        Ok(transfer)
    }
}

/// 布局按起点排序后必须无缝覆盖整个来源，且区间非空、总数不超过 48。
pub(super) fn tiles(layout: &[ByteRange], size: u64) -> bool {
    let mut sorted = layout.to_vec();
    sorted.sort_by_key(|range| range.start);
    let mut end = 0;
    for range in &sorted {
        if range.start != end || range.end <= end {
            return false;
        }
        end = range.end;
    }
    end == size && sorted.len() <= 48
}

impl crate::transfer::RangedPlan for DownloadPlan {
    fn size(&self) -> u64 {
        self.source.size()
    }
    fn identity_digest(&self) -> [u8; 32] {
        self.source.identity_digest()
    }
    fn resumable(&self) -> bool {
        DownloadPlan::resumable(self)
    }
    fn ranges(&self) -> Vec<ByteRange> {
        DownloadPlan::ranges(self)
    }
    fn can_steal(&self) -> bool {
        self.has_idle_slot()
    }
    fn apply_split(&self, split: &crate::transfer::Split) {
        DownloadPlan::apply_split(self, split)
    }
    fn playback(&self, urgent: bool) {
        self.engine.limiter().playback(urgent);
    }
    fn write_pressure(&self) {
        self.engine.limiter().pressure();
    }
    fn connections(&self) -> u8 {
        DownloadPlan::connections(self)
    }
    fn effective_concurrency(&self) -> usize {
        let cap = if self.source.can_resume() {
            self.connections as usize
        } else {
            1
        };
        match self.engine.limiter().effective_window() {
            Some(window) => cap.min(window).max(1),
            None => cap.max(1),
        }
    }
    fn range_limit(&self) -> usize {
        48
    }
    fn record_slow_reconnect(&self) {
        self.engine.limiter().record_slow_reconnect();
    }
    fn limiter_metrics(&self) -> Option<crate::http::limit::TaskLimiterMetrics> {
        self.engine.limiter().scoped_metrics()
    }
    fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)> {
        DownloadPlan::range_activity(self)
    }
    fn set_range_backoff(
        &self,
        index: usize,
        backoff: Option<(RetrySnapshot, std::time::Instant)>,
    ) {
        DownloadPlan::set_range_backoff(self, index, backoff);
    }
    fn range_backoff_deadline(&self, index: usize) -> Option<std::time::Instant> {
        DownloadPlan::range_backoff_deadline(self, index)
    }
    fn is_range_backing_off(&self, index: usize) -> bool {
        DownloadPlan::is_range_backing_off(self, index)
    }
    fn is_range_streaming(&self, index: usize) -> bool {
        self.slots().get(index).is_some_and(|slot| {
            slot.reserved.load(Ordering::Acquire)
                && slot
                    .observer
                    .as_ref()
                    .is_some_and(|obs| obs.streaming.load(Ordering::Acquire))
        })
    }
    fn open_range(
        &self,
        index: usize,
        received_prefix: u64,
        cancel: CancellationToken,
    ) -> futures_util::future::BoxFuture<'_, Result<Box<dyn crate::transfer::RangeStream>>> {
        Box::pin(async move {
            let transfer = DownloadPlan::open_range(self, index, received_prefix, cancel).await?;
            Ok(Box::new(transfer) as Box<dyn crate::transfer::RangeStream>)
        })
    }
}
