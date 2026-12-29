//! FTP 的区间计划：与 HTTP 计划共用 `RangedPlan` 契约；每条区间独占一条控制连接，槽位限制本轮并发。
use super::{
    session::Facts,
    stream::{FtpStream, FtpStreamParams},
    Location,
};
use crate::http::limit::RequestLimiter;
use crate::http::{ByteRange, Error, Failure, Result, RetrySnapshot, Stage, INITIAL_RANGES};
use crate::transfer::{RangeStream, RangedPlan, Split};
use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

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

/// 区间预约在完成、失败、取消和 future 丢弃时自动释放。
pub(super) struct Reservation(Arc<AtomicBool>);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct FtpPlan {
    location: Arc<Location>,
    facts: Facts,
    locator: String,
    layout: Arc<Mutex<Vec<Slot>>>,
    connections: u8,
    slots: Arc<Semaphore>,
    limiter: RequestLimiter,
}

/// 不可续传来源只开一路整文件区间；可续传来源切成至多 16 个初始区间。
pub(super) fn identity(locator: &str, facts: &Facts) -> [u8; 32] {
    let mut hash = Sha256::new();
    for value in [
        locator.as_bytes(),
        facts.modified.as_deref().unwrap_or("").as_bytes(),
    ] {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value);
    }
    hash.update(facts.size.to_le_bytes());
    hash.update([u8::from(facts.resumable)]);
    hash.finalize().into()
}

/// 不可续传来源只开一路整文件区间；可续传来源切成至多 16 个初始区间。
pub fn initial_layout(facts: &Facts) -> Vec<ByteRange> {
    let count = if facts.resumable {
        facts.size.min(INITIAL_RANGES)
    } else {
        u64::from(facts.size > 0)
    };
    let mut start = 0;
    (0..count)
        .map(|index| {
            let length = facts.size / count + u64::from(index < facts.size % count);
            let range = ByteRange {
                start,
                end: start + length,
            };
            start += length;
            range
        })
        .collect()
}

/// 布局按起点排序后必须无缝覆盖整个来源，区间非空且总数不超过 48（与 R20 账本容量一致）。
fn tiles(layout: &[ByteRange], size: u64) -> bool {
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

impl FtpPlan {
    /// `locator` 必须是已脱敏地址；身份摘要绑定地址、大小、修改时间与续传能力，不含账号。
    pub fn new(
        location: Location,
        locator: String,
        facts: Facts,
        connections: u8,
        layout: Vec<ByteRange>,
        limiter: RequestLimiter,
    ) -> Result<Self> {
        let invalid = || Error::new(Stage::Input, Failure::InvalidInput);
        if !(1..=32).contains(&connections)
            || !tiles(&layout, facts.size)
            || (!facts.resumable && layout.len() > 1)
        {
            return Err(invalid());
        }
        let actual = if facts.resumable { connections } else { 1 };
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
            location: Arc::new(location),
            facts,
            locator,
            layout: Arc::new(Mutex::new(layout)),
            connections,
            slots: Arc::new(Semaphore::new(actual as usize)),
            limiter,
        })
    }
    fn slots(&self) -> std::sync::MutexGuard<'_, Vec<Slot>> {
        self.layout.lock().expect("读取区间布局")
    }
}

impl RangedPlan for FtpPlan {
    fn size(&self) -> u64 {
        self.facts.size
    }
    fn identity_digest(&self) -> [u8; 32] {
        identity(&self.locator, &self.facts)
    }
    fn resumable(&self) -> bool {
        self.facts.resumable
    }
    fn ranges(&self) -> Vec<ByteRange> {
        self.slots().iter().map(|slot| slot.range).collect()
    }
    fn can_steal(&self) -> bool {
        if self.slots().len() >= 48 {
            return false;
        }
        self.facts.resumable && self.slots.available_permits() > 0
    }
    fn apply_split(&self, split: &Split) {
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
    fn playback(&self, urgent: bool) {
        self.limiter.playback(urgent);
    }
    fn write_pressure(&self) {
        self.limiter.pressure();
    }
    fn connections(&self) -> u8 {
        self.connections
    }
    fn effective_concurrency(&self) -> usize {
        let cap = if self.facts.resumable {
            self.connections as usize
        } else {
            1
        };
        match self.limiter.effective_window() {
            Some(window) => cap.min(window).max(1),
            None => cap.max(1),
        }
    }
    fn range_limit(&self) -> usize {
        48
    }
    fn record_slow_reconnect(&self) {
        self.limiter.record_slow_reconnect();
    }
    fn limiter_metrics(&self) -> Option<crate::http::limit::TaskLimiterMetrics> {
        self.limiter.scoped_metrics()
    }
    fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)> {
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
    fn set_range_backoff(
        &self,
        index: usize,
        backoff: Option<(RetrySnapshot, std::time::Instant)>,
    ) {
        if let Some(slot) = self.slots().get(index) {
            *slot.backoff.lock().expect("写入区间退避状态") = backoff;
        }
    }
    fn range_backoff_deadline(&self, index: usize) -> Option<std::time::Instant> {
        let now = std::time::Instant::now();
        self.slots().get(index).and_then(|slot| {
            slot.backoff
                .lock()
                .expect("读取区间退避状态")
                .and_then(|(_, until)| (until > now).then_some(until))
        })
    }
    fn is_range_backing_off(&self, index: usize) -> bool {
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
    fn is_range_streaming(&self, index: usize) -> bool {
        self.slots().get(index).is_some_and(|slot| {
            slot.reserved.load(Ordering::Acquire)
                && slot
                    .observer
                    .as_ref()
                    .is_some_and(|observer| observer.streaming.load(Ordering::Acquire))
        })
    }
    fn open_range(
        &self,
        index: usize,
        received_prefix: u64,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Box<dyn RangeStream>>> {
        Box::pin(async move {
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
            reserved
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| Error::new(Stage::Quota, Failure::RangeBusy))?;
            {
                let mut guard = backoff.lock().expect("检查区间退避状态");
                if guard.is_some_and(|(_, until)| until <= std::time::Instant::now()) {
                    *guard = None;
                }
            }
            self.slots()[index].observer = None;
            let reservation = Reservation(reserved);
            let permit = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::new(Stage::Quota, Failure::Cancelled)),
                permit = self.slots.clone().acquire_owned() => permit
                    .map_err(|_| Error::new(Stage::Quota, Failure::Cancelled))?,
            };
            if received_prefix > range.end - range.start {
                return Err(Error::new(Stage::Input, Failure::InvalidInput));
            }
            let stream = FtpStream::new(FtpStreamParams {
                location: self.location.clone(),
                range,
                received_prefix,
                resumable: self.facts.resumable,
                limit,
                slot: permit,
                reservation,
                backoff,
                limiter: self.limiter.clone(),
                cancel,
            });
            self.slots()[index].observer = Some(RangeObserver {
                quota: stream.quota_wait(),
                streaming: stream.streaming(),
                retry: stream.watch_retry(),
            });
            Ok(Box::new(stream) as Box<dyn RangeStream>)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FTP 并发上限仍为 32，账本布局与 R20 一致支持最多 48 个区间，拒绝 49 个区间。
    #[test]
    fn ftp_tiles_and_range_limit_support_forty_eight_ranges() {
        let layout_48: Vec<_> = (0..48u64)
            .map(|i| ByteRange {
                start: i * 1024,
                end: (i + 1) * 1024,
            })
            .collect();
        assert!(tiles(&layout_48, 48 * 1024));
        let layout_49: Vec<_> = (0..49u64)
            .map(|i| ByteRange {
                start: i * 1024,
                end: (i + 1) * 1024,
            })
            .collect();
        assert!(!tiles(&layout_49, 49 * 1024));
    }
}
