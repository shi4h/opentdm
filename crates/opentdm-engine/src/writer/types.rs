use crate::http::{ByteRange, MAX_BYTES};
use std::{fmt, io};

pub type Result<T> = std::result::Result<T, Error>;
pub const QUEUE_CAPACITY: usize = 32;
pub const CHECKPOINT_BYTES: u64 = 4 * 1024 * 1024;
pub const CHECKPOINT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    InvalidPlan,
    InvalidBuffer,
    StaleGeneration,
    InvalidRange,
    OutOfOrder,
    Bounds,
    Closed,
    Cancelled,
    IdentityMismatch,
    Write(IoFailure),
    Sync(IoFailure),
    Inspect(IoFailure),
    ThreadFailed,
    ResultUnknown,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoFailure {
    pub kind: io::ErrorKind,
    pub code: Option<i32>,
}
impl From<io::Error> for IoFailure {
    /// 只保留系统类别和数值码，平台错误文本可能包含用户路径，不跨层传播。
    fn from(error: io::Error) -> Self {
        Self {
            kind: error.kind(),
            code: error.raw_os_error(),
        }
    }
}
impl fmt::Display for Error {
    /// 结构化磁盘阶段保持独立，不能被网络重试器识别成来源断流。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "写入协调失败：{self:?}")
    }
}
impl std::error::Error for Error {}

/// 唯一写入目标由专用线程持有；实现必须完成全部偏移写入、真实同步，并保留身份检查。
pub trait WriteTarget: Send + 'static {
    /// 返回已登记对象的稳定身份键，不得按可变路径重新认领另一对象。
    fn identity(&self) -> &str;
    /// 返回实际长度用于拒绝不足以覆盖已保存区间的文件，不从长度推导有效内容。
    fn actual_length(&mut self) -> std::result::Result<u64, IoFailure>;
    /// 同步完成所有输入字节或明确失败；短写由平台适配器循环处理。
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> std::result::Result<(), IoFailure>;
    /// 可选的有界读取，调用方已根据本线程的写入账本裁剪长度。
    fn read_at(
        &mut self,
        _offset: u64,
        _bytes: &mut [u8],
    ) -> std::result::Result<usize, IoFailure> {
        Err(io::Error::from(io::ErrorKind::Unsupported).into())
    }
    /// 只在操作系统确认文件同步后返回成功，不能用内存状态替代。
    fn sync_all(&mut self) -> std::result::Result<(), IoFailure>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeProgress {
    pub range: ByteRange,
    pub written: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterPlan {
    pub task_id: String,
    pub generation: u64,
    pub source_identity: [u8; 32],
    pub file_identity: String,
    pub total_size: u64,
    pub ranges: Vec<RangeProgress>,
}
impl WriterPlan {
    /// 恢复计划必须来自已核验数据库；布局覆盖全文件，最多 48 个非空且不重叠区间，序号顺序可因拆分而不同于文件顺序。
    pub(super) fn validate(&self) -> Result<()> {
        if self.task_id.is_empty()
            || self.task_id.len() > 128
            || !self
                .task_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || self.generation == 0
            || self.generation > MAX_BYTES
            || self.file_identity.is_empty()
            || self.file_identity.len() > 256
            || self.total_size > MAX_BYTES
            || self.ranges.len() > 48
        {
            return Err(Error::InvalidPlan);
        }
        // 序号是账本身份，拆分只追加；覆盖校验按起点排序，因此序号顺序不必等于文件顺序。
        let mut sorted: Vec<_> = self.ranges.iter().collect();
        sorted.sort_by_key(|progress| progress.range.start);
        let mut end = 0;
        for progress in sorted {
            if progress.range.start != end
                || progress.range.end <= end
                || progress.range.end > self.total_size
                || progress.written > progress.range.end - progress.range.start
            {
                return Err(Error::InvalidPlan);
            }
            end = progress.range.end;
        }
        if end != self.total_size {
            return Err(Error::InvalidPlan);
        }
        Ok(())
    }
}

/// 只有协调者成功执行实际文件同步后才能构造；外部只能读取或克隆不可变证明。
#[derive(Debug, Clone)]
pub struct SyncProof {
    pub(super) plan: WriterPlan,
    pub(super) sequence: u64,
}
impl SyncProof {
    /// 快照包含源、文件、代次和完整区间，数据库须逐项匹配后才能确认已保存。
    pub fn plan(&self) -> &WriterPlan {
        &self.plan
    }
    /// 序号区分同一写入者的同步屏障，不代替持久运行代次。
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteAck {
    pub generation: u64,
    pub range: usize,
    pub written: u64,
    pub total_written: u64,
    /// 本次写请求在队列中等待的时间（含可能被同步操作阻塞的时间）。
    pub queue_wait: std::time::Duration,
    /// 写线程执行实际磁盘写入 `write_at` 的耗时。
    pub write_io: std::time::Duration,
    /// 本次排队期间是否经历了检查点 `sync_all` 操作。
    pub blocked_by_sync: bool,
}
/// 写入协调者内存诊断统计，不包含文件路径、来源地址或敏感内容。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriterMetrics {
    pub write_count: u64,
    pub write_io_us: u64,
    pub write_io_max_us: u64,
    pub slow_write_count: u64,
    pub queue_wait_us: u64,
    pub queue_wait_max_us: u64,
    pub sync_blocked_writes: u64,
    pub sync_count: u64,
    pub sync_total_us: u64,
    pub sync_max_us: u64,
    /// 连续耗时达到严重阈值（>= 250ms）的独立同步批次数，遇正常同步即清零。
    pub consecutive_slow_syncs: u64,
    pub steal_count: u64,
    pub steal_bytes: u64,
}
#[derive(Debug, Clone)]
pub struct WriteSnapshot {
    pub generation: u64,
    pub written: u64,
    pub last_error: Option<Error>,
}

/// 窃取最小剩余量：受害区间未写字节不足此值不拆分，拆后两段各约 256 KiB 以上。
pub const MIN_STEAL_REMAINING: u64 = 512 * 1024;

pub struct ResetRange {
    pub expected_generation: u64,
    pub new_generation: u64,
    pub range: usize,
}
