use crate::{files::WorkRecord, metadata};
use opentdm_engine::{
    http::limit::{QuotaSnapshot, WindowAdjustment},
    writer::BufferSnapshot,
};
use std::{fmt, path::PathBuf};

pub type Result<T> = std::result::Result<T, ServiceError>;
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ErrorCode {
    InvalidInput,
    NotReady,
    Busy,
    Closed,
    ResultUnknown,
    StillStopping,
    NotFound,
    InvalidState,
    IdentityConflict,
    Capacity,
    Deleted,
    TargetConflict,
    TargetUnavailable,
    RecoveryUnavailable,
    SourceChanged,
    SourceSizeMismatch,
    CredentialUnavailable,
    InvalidToken,
    TokenRequired,
    Forbidden,
    GatedRepo,
    DataDenied,
    AddressExpired,
    HfNotFound,
    InvalidMetadata,
    HashMismatch,
    DiskSpace,
    CloudConsent,
    CloudDirect,
    CloudSpace,
    CloudLogin,
    Network,
    FileFailed,
    SaveFailed,
    Cancelled,
    Internal,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub code: ErrorCode,
    pub field: Option<&'static str>,
}
impl ServiceError {
    /// 回执只含固定类别和字段名，不拼接原 URL、签名、凭据或底层错误文本。
    pub(crate) fn new(code: ErrorCode) -> Self {
        Self { code, field: None }
    }
}
impl fmt::Display for ServiceError {
    /// 中文前缀与稳定错误码供桌面映射，不依赖解析原始系统消息。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "任务操作失败：{:?}", self.code)
    }
}
impl std::error::Error for ServiceError {}
impl From<metadata::Error> for ServiceError {
    /// 接收冲突、名额及未知提交结果保持可区分，不能统一当作“未接收”。
    fn from(error: metadata::Error) -> Self {
        Self::new(match error {
            metadata::Error::CredentialUnavailable => ErrorCode::CredentialUnavailable,
            metadata::Error::InvalidInput => ErrorCode::InvalidInput,
            metadata::Error::Capacity => ErrorCode::Capacity,
            metadata::Error::IdentityConflict => ErrorCode::IdentityConflict,
            metadata::Error::TargetConflict => ErrorCode::TargetConflict,
            metadata::Error::RecoveryUnavailable => ErrorCode::RecoveryUnavailable,
            metadata::Error::NotFound => ErrorCode::NotFound,
            metadata::Error::InvalidState | metadata::Error::StaleGeneration => {
                ErrorCode::InvalidState
            }
            metadata::Error::Busy | metadata::Error::AlreadyRunning => ErrorCode::Busy,
            metadata::Error::Closed => ErrorCode::Closed,
            metadata::Error::ResultUnknown => ErrorCode::ResultUnknown,
            _ => ErrorCode::SaveFailed,
        })
    }
}
#[derive(serde::Deserialize)]
pub struct AddRequest {
    pub submission: String,
    pub url: String,
    pub directory: PathBuf,
    pub filename: Option<String>,
    pub connections: Option<u8>,
}
/// 绑定打开对话框时看到的代次，防止旧确认覆盖后来保存的进度。
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewRequest {
    pub id: String,
    pub generation: u64,
    pub url: String,
    pub restart: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddResult {
    pub id: String,
    pub duplicate: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Preparing,
    Saving,
    Waiting,
}
/// HLS 任务完成后的转封装结果；原 TS 在任何结果下都保留。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conversion {
    Converted,
    Failed,
}
#[derive(Debug, Clone)]
pub struct TaskView {
    pub priority: u8,
    pub(crate) protocol: super::scheduling::Protocol,
    pub provider: Option<crate::metadata::cloud::Provider>,
    pub group: Option<String>,
    pub plain_http: bool,
    pub conversion: Option<Conversion>,
    pub chunks: Vec<&'static str>,
    pub backoff: (u8, u8, u8, u64),
    pub diagnostic: Option<FailureFacts>,
    pub directory: String,
    pub resumable: Option<bool>,
    pub speed: u64,
    pub working: u8,
    pub waiting: u8,
    pub id: String,
    pub filename: String,
    pub state: String,
    pub generation: u64,
    pub connections: u8,
    pub running_connections: Option<u8>,
    pub total_bytes: u64,
    pub saved_bytes: u64,
    pub written_bytes: u64,
    pub operation: Option<Operation>,
    pub error: Option<ErrorCode>,
}
#[derive(Debug, Clone)]
pub struct TaskSnapshot {
    pub revision: u64,
    pub tasks: Vec<TaskView>,
}
/// 任务级内存性能诊断摘要；不包含 URL、路径、认证头或原始响应体。
#[derive(Debug, Clone, Default)]
pub struct TaskMetrics {
    pub elapsed_ms: u64,
    pub avg_speed: u64,
    /// 周期采样取得的峰值速度；任务在首个采样周期前结束时为 `None`（暂无样本）。
    pub peak_speed: Option<u64>,
    pub avg_active_connections: f64,
    pub peak_active_connections: u8,
    pub current_window: u8,
    pub effective_cap: u8,
    pub error_events: u64,
    pub status_429: u64,
    pub status_503: u64,
    pub disk_pressure_events: u64,
    pub slow_reconnects: u64,
    pub ttfb_avg_ms: u64,
    pub ttfb_max_ms: u64,
    pub write_io_avg_us: u64,
    pub write_io_max_us: u64,
    pub slow_write_count: u64,
    pub queue_wait_avg_us: u64,
    pub queue_wait_max_us: u64,
    pub sync_blocked_writes: u64,
    pub sync_count: u64,
    pub sync_avg_us: u64,
    pub sync_max_us: u64,
    pub steal_count: u64,
    pub steal_bytes: u64,
    pub tail_ms: u64,
    pub finalize_ms: u64,
    pub rate_limited: bool,
    pub adjustments: Vec<WindowAdjustment>,
    pub range_rates: Vec<(usize, u64)>,
}

#[derive(Debug, Clone)]
pub struct TaskDetails {
    pub revision: u64,
    pub task: TaskView,
    pub ranges: Vec<metadata::RangeRecord>,
    pub metrics: Option<TaskMetrics>,
}
#[derive(Debug, Clone)]
pub struct ResourceSnapshot {
    pub active: usize,
    pub preparing: usize,
    pub submitting: usize,
    pub queued: usize,
    pub pending_save: usize,
    pub http: QuotaSnapshot,
    pub buffers: BufferSnapshot,
}
/// 仅交给后续发布协调器；内容齐备不等于已校验摘要或已发布，不能显示 completed。
pub struct CompletionCandidate {
    pub id: String,
    pub generation: u64,
    pub directory: PathBuf,
    pub work: WorkRecord,
    pub source_identity: [u8; 32],
}

/// 轻量投影主动丢弃内部来源、认证和工作记录，旧 V2 任务缺恢复信息也保留原状态。
pub(crate) fn view(row: &metadata::TaskRow) -> TaskView {
    let runtime = row.runtime.as_ref();
    TaskView {
        priority: row.priority,
        protocol: super::scheduling::Protocol::of(&row.source_locator),
        provider: metadata::cloud::Binding::provider(&row.source_locator),
        group: metadata::cloud::Binding::group(&row.source_locator),
        plain_http: runtime.is_some() && metadata::plain_http(&row.source_locator),
        conversion: None,
        chunks: Vec::new(),
        backoff: (0, 0, 0, 0),
        diagnostic: runtime
            .and_then(|r| r.error.as_deref())
            .and_then(decode_facts),
        directory: runtime.map(|r| r.directory.clone()).unwrap_or_default(),
        resumable: None,
        speed: 0,
        working: 0,
        waiting: 0,
        id: row.id.clone(),
        filename: runtime.map_or_else(|| row.id.clone(), |runtime| runtime.filename.clone()),
        state: row.state.clone(),
        generation: row.generation as u64,
        connections: row.connections,
        running_connections: runtime.and_then(|runtime| runtime.running_connections),
        total_bytes: row.total,
        saved_bytes: row.saved,
        written_bytes: row.saved,
        operation: (row.state == "queued").then_some(Operation::Waiting),
        error: runtime
            .and_then(|runtime| runtime.error.as_ref())
            .and_then(|raw| decode_code(raw))
            .or_else(|| runtime.is_none().then_some(ErrorCode::RecoveryUnavailable)),
    }
}
/// 错误码持久化只保存受控枚举；数据库失败时内存错误仍须保留，不能伪造写入成功。
pub(crate) fn stored_error(error: Option<ErrorCode>) -> Option<String> {
    error.map(|code| serde_json::to_string(&code).expect("枚举编码有效"))
}

/// 历史失败使用精简的固定元组，适配既有 64 字符字段，旧版仅有错误码的记录仍可读取。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FailureFacts(
    pub ErrorCode,
    pub u8,
    pub u8,
    pub u8,
    pub u8,
    pub u64,
    pub u16,
);
impl FailureFacts {
    /// 保存引擎出错当次的区间编号、尝试、上限、时间及 HTTP 状态，不接收服务端文本。
    pub(crate) fn capture(
        error: &opentdm_engine::http::Error,
        plan: &dyn opentdm_engine::transfer::RangedPlan,
        code: ErrorCode,
    ) -> Self {
        use opentdm_engine::http::{Failure, Stage, MAX_ATTEMPTS};
        let stage = match error.stage {
            Stage::Input => 1,
            Stage::Quota => 2,
            Stage::Headers => 3,
            Stage::Body => 4,
            Stage::Retry => 5,
            Stage::Consumer => 6,
        };
        let chunk = error
            .range
            .and_then(|range| plan.ranges().iter().position(|r| *r == range))
            .map_or(0, |i| i as u8 + 1);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self(
            code,
            stage,
            chunk,
            error.attempt,
            MAX_ATTEMPTS,
            now,
            match error.failure {
                Failure::HttpStatus(status) => status,
                _ => 0,
            },
        )
    }
    /// 阶段采用稳定中文名；历史记录或未来未知编号不猜测具体故障位置。
    pub fn stage(&self) -> &'static str {
        match self.1 {
            1 => "输入校验",
            2 => "资源等待",
            3 => "响应头",
            4 => "响应正文",
            5 => "重试退避",
            6 => "写入交接",
            _ => "未记录",
        }
    }
}
/// 仅扩展已知错误格式，旧枚举保留原有业务含义。
fn decode_facts(raw: &str) -> Option<FailureFacts> {
    serde_json::from_str(raw).ok()
}
/// 兼容已有的枚举字符串和带阶段、次数的新失败记录。
fn decode_code(raw: &str) -> Option<ErrorCode> {
    serde_json::from_str(raw)
        .ok()
        .or_else(|| decode_facts(raw).map(|f| f.0))
}
/// 启动分页仅加载显示必需列，不加载原始 URL、工作 JSON 或全部区间对象。
pub(crate) fn summary(row: metadata::TaskSummary) -> TaskView {
    let missing = row.filename.is_none();
    let operation = (row.state == "queued").then_some(Operation::Waiting);
    TaskView {
        priority: row.priority,
        protocol: row.protocol,
        provider: row.provider,
        group: row.group,
        plain_http: !missing && row.plain_http,
        conversion: None,
        chunks: Vec::new(),
        backoff: (0, 0, 0, 0),
        diagnostic: row.error.as_deref().and_then(decode_facts),
        directory: row.directory.unwrap_or_default(),
        resumable: row.range_count.filter(|_| row.total > 1).map(|n| n > 1),
        speed: 0,
        working: 0,
        waiting: 0,
        id: row.id.clone(),
        filename: row.filename.unwrap_or(row.id),
        state: row.state,
        generation: row.generation,
        connections: row.connections,
        running_connections: row.running_connections,
        total_bytes: row.total,
        saved_bytes: row.saved,
        written_bytes: row.saved,
        operation,
        error: row
            .error
            .and_then(|raw| decode_code(&raw))
            .or_else(|| missing.then_some(ErrorCode::RecoveryUnavailable)),
    }
}
