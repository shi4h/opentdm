use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::Semaphore;

/// 同一计划的 worker 共用本轮槽位，不改动已经确定的最多 32 个逻辑区间。
struct RangeObserver {
    quota: Arc<AtomicBool>,
    retry: tokio::sync::watch::Receiver<RetrySnapshot>,
}
#[derive(Clone)]
pub struct DownloadPlan {
    engine: HttpEngine,
    source: Source,
    ranges: Vec<ByteRange>,
    connections: u8,
    slots: Arc<Semaphore>,
    telemetry: Arc<Vec<std::sync::Mutex<Option<RangeObserver>>>>,
    reserved: Arc<Vec<AtomicBool>>,
}

pub(super) struct RangeReservation {
    reserved: Arc<Vec<AtomicBool>>,
    index: usize,
}
impl Drop for RangeReservation {
    /// 完成、失败、取消和 future 丢弃均释放区间预约，同一区间不会积累重复等待者。
    fn drop(&mut self) {
        self.reserved[self.index].store(false, Ordering::Release);
    }
}
impl DownloadPlan {
    /// 没有可信版本只能实际开一路，不因用户设置 32 就伪造 32 个传输连接。
    pub(super) fn new(engine: HttpEngine, source: Source, connections: u8) -> Result<Self> {
        if !(1..=32).contains(&connections) {
            return Err(Error::new(Stage::Input, Failure::InvalidInput));
        }
        let actual = if source.can_resume() { connections } else { 1 };
        let ranges = source.ranges();
        let reserved = Arc::new((0..ranges.len()).map(|_| AtomicBool::new(false)).collect());
        Ok(Self {
            engine,
            source,
            ranges: ranges.clone(),
            connections,
            slots: Arc::new(Semaphore::new(actual as usize)),
            telemetry: Arc::new((0..ranges.len()).map(|_| Default::default()).collect()),
            reserved,
        })
    }
    /// 恢复能力来自真实探测，不能由本轮连接上限推断。
    pub fn resumable(&self) -> bool {
        self.source.can_resume()
    }
    /// 查询当前轮按逻辑区间排序的实际状态，已释放预约的旧重试观测不会计入活动。
    pub fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)> {
        self.reserved
            .iter()
            .enumerate()
            .map(|(index, reserved)| {
                if !reserved.load(Ordering::Acquire) {
                    return ("waiting", None);
                }
                let reader = self.telemetry[index].lock().expect("读取区间观察器");
                let Some(observer) = reader.as_ref() else {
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
    /// 返回不可变逻辑区间，用于持久登记与后续断点恢复，不受本轮槽位空闲变化影响。
    pub fn ranges(&self) -> &[ByteRange] {
        &self.ranges
    }
    /// 返回保存的本轮偏好，实际活动数量还受来源能力及共享总额度约束。
    pub fn connections(&self) -> u8 {
        self.connections
    }
    /// 排队等待本轮槽位可取消；槽位持有到区间结束、失败或 Drop，不创建后台 worker。
    pub async fn open_range(
        &self,
        index: usize,
        received_prefix: u64,
        cancel: CancellationToken,
    ) -> Result<Transfer> {
        let range = *self
            .ranges
            .get(index)
            .ok_or_else(|| Error::new(Stage::Input, Failure::InvalidInput))?;
        // 最多 32 个区间各预约一次，因此本轮槽位等待也有界，不能绕过 HTTP 队列上限无限排队。
        self.reserved[index]
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::new(Stage::Quota, Failure::RangeBusy))?;
        let reservation = RangeReservation {
            reserved: self.reserved.clone(),
            index,
        };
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
        *self.telemetry[index].lock().expect("登记区间观察器") = Some(RangeObserver {
            retry: transfer.watch_retry(),
            quota: transfer.quota_wait.clone(),
        });
        transfer.slot = Some(slot);
        transfer.reservation = Some(reservation);
        Ok(transfer)
    }
}
