use super::*;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use tokio::sync::Semaphore;

/// 同一计划的 worker 共用本轮槽位；区间集合只因工作窃取“拆分”而增长，总数不超过 48。
struct RangeObserver {
    quota: Arc<AtomicBool>,
    retry: tokio::sync::watch::Receiver<RetrySnapshot>,
}
struct Slot {
    range: ByteRange,
    limit: Arc<AtomicU64>,
    reserved: Arc<AtomicBool>,
    observer: Option<RangeObserver>,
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
    /// 查询当前轮按逻辑区间排序的实际状态，已释放预约的旧重试观测不会计入活动。
    pub fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)> {
        self.slots()
            .iter()
            .map(|slot| {
                if !slot.reserved.load(Ordering::Acquire) {
                    return ("waiting", None);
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
    /// 返回当前逻辑区间（含已发生的拆分），序号即账本序号，只追加不重排。
    pub fn ranges(&self) -> Vec<ByteRange> {
        self.slots().iter().map(|slot| slot.range).collect()
    }
    /// 返回保存的本轮偏好，实际活动数量还受来源能力及共享总额度约束。
    pub fn connections(&self) -> u8 {
        self.connections
    }
    /// 有空闲槽位说明没有区间在排队，此时窃取不会与排队区间争抢连接。
    pub fn has_idle_slot(&self) -> bool {
        self.source.can_resume()
            && self.slots.available_permits() > 0
            && (self.source.cloud.is_some() || self.slots().len() < 32)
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
        });
    }
    /// 排队等待本轮槽位可取消；槽位持有到区间结束、失败或 Drop，不创建后台 worker。
    pub async fn open_range(
        &self,
        index: usize,
        received_prefix: u64,
        cancel: CancellationToken,
    ) -> Result<Transfer> {
        let (range, limit, reserved) = {
            let slots = self.slots();
            let slot = slots
                .get(index)
                .ok_or_else(|| Error::new(Stage::Input, Failure::InvalidInput))?;
            (slot.range, slot.limit.clone(), slot.reserved.clone())
        };
        // 区间总数有界，因此本轮槽位等待也有界，不能绕过 HTTP 队列上限无限排队。
        reserved
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::new(Stage::Quota, Failure::RangeBusy))?;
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
        });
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
    fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)> {
        DownloadPlan::range_activity(self)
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
