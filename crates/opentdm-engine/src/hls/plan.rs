//! HLS 的区间计划：区间由整段构成，每条区间串行拉取其覆盖的分段，区间之间并行，槽位限制本轮并发。
use super::{source::Keys, stream::HlsStream, Segment};
use crate::http::{ByteRange, Error, Failure, HttpEngine, Result, RetrySnapshot, Stage};
use crate::transfer::{RangeStream, RangedPlan, Split};
use futures_util::future::BoxFuture;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

struct Slot {
    range: ByteRange,
    limit: Arc<AtomicU64>,
    reserved: Arc<AtomicBool>,
}

/// 区间预约在完成、失败、取消和 future 丢弃时自动释放。
pub(super) struct Reservation(Arc<AtomicBool>);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct HlsPlan {
    engine: HttpEngine,
    segments: Arc<Vec<Segment>>,
    keys: Keys,
    digest: [u8; 32],
    size: u64,
    layout: Arc<Mutex<Vec<Slot>>>,
    connections: u8,
    slots: Arc<Semaphore>,
}

/// 布局按起点排序后必须无缝覆盖整条字节轴，区间非空且总数不超过 32。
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
    end == size && sorted.len() <= 32
}

impl HlsPlan {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        engine: HttpEngine,
        _locator: String,
        segments: Arc<Vec<Segment>>,
        keys: Keys,
        digest: [u8; 32],
        size: u64,
        connections: u8,
        layout: Vec<ByteRange>,
    ) -> Result<Self> {
        if !(1..=32).contains(&connections) || !tiles(&layout, size) {
            return Err(Error::new(Stage::Input, Failure::InvalidInput));
        }
        let layout = layout
            .into_iter()
            .map(|range| Slot {
                range,
                limit: Arc::new(AtomicU64::new(range.end)),
                reserved: Default::default(),
            })
            .collect();
        Ok(Self {
            engine,
            segments,
            keys,
            digest,
            size,
            layout: Arc::new(Mutex::new(layout)),
            connections,
            slots: Arc::new(Semaphore::new(connections as usize)),
        })
    }
    fn slots(&self) -> std::sync::MutexGuard<'_, Vec<Slot>> {
        self.layout.lock().expect("读取区间布局")
    }
}

impl RangedPlan for HlsPlan {
    fn size(&self) -> u64 {
        self.size
    }
    fn identity_digest(&self) -> [u8; 32] {
        self.digest
    }
    fn resumable(&self) -> bool {
        self.segments
            .iter()
            .all(|segment| segment.version.is_some())
    }
    fn ranges(&self) -> Vec<ByteRange> {
        self.slots().iter().map(|slot| slot.range).collect()
    }
    fn can_steal(&self) -> bool {
        false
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
        });
    }
    fn playback(&self, urgent: bool) {
        self.engine.limiter().playback(urgent);
    }
    fn write_pressure(&self) {
        self.engine.limiter().pressure();
    }
    fn connections(&self) -> u8 {
        self.connections
    }
    fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)> {
        self.slots()
            .iter()
            .map(|slot| {
                if slot.reserved.load(Ordering::Acquire) {
                    ("transferring", None)
                } else {
                    ("waiting", None)
                }
            })
            .collect()
    }
    fn open_range(
        &self,
        index: usize,
        received_prefix: u64,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Box<dyn RangeStream>>> {
        Box::pin(async move {
            let (range, limit, reserved) = {
                let slots = self.slots();
                let slot = slots
                    .get(index)
                    .ok_or_else(|| Error::new(Stage::Input, Failure::InvalidInput))?;
                (slot.range, slot.limit.clone(), slot.reserved.clone())
            };
            reserved
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| Error::new(Stage::Quota, Failure::RangeBusy))?;
            let reservation = Reservation(reserved);
            let permit = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::new(Stage::Quota, Failure::Cancelled)),
                permit = self.slots.clone().acquire_owned() => permit
                    .map_err(|_| Error::new(Stage::Quota, Failure::Cancelled))?,
            };
            if !self.resumable()
                && (received_prefix != 0 || range.start != 0 || range.end != self.size)
            {
                return Err(Error::new(Stage::Input, Failure::InvalidInput));
            }
            if received_prefix > range.end - range.start {
                return Err(Error::new(Stage::Input, Failure::InvalidInput));
            }
            let stream = HlsStream::new(
                self.engine.clone(),
                self.segments.clone(),
                self.keys.clone(),
                range,
                received_prefix,
                limit,
                permit,
                reservation,
                cancel,
            );
            Ok(Box::new(stream) as Box<dyn RangeStream>)
        })
    }
}
