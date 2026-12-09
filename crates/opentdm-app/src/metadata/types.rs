use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;
pub const MAX_TASKS: u32 = 10_000;
pub const QUEUE_CAPACITY: usize = 64;
pub const PAGE_SIZE: usize = 200;
pub const MAX_INTEGER: i64 = 9_007_199_254_740_991;

/// 错误不携带 SQL、URL、目标路径或认证信息，调用层可安全映射为业务提示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    AlreadyRunning,
    CredentialUnavailable,
    UnsafePath,
    InvalidInput,
    UnknownDatabase,
    UnsupportedVersion,
    CorruptDatabase,
    SqliteVersion,
    Configuration,
    Capacity,
    IdentityConflict,
    TargetConflict,
    RecoveryUnavailable,
    NotFound,
    StaleGeneration,
    InvalidState,
    Busy,
    Closed,
    ResultUnknown,
    Io(std::io::ErrorKind),
    Database(i32),
}

impl fmt::Display for Error {
    /// 仅输出受控类别；底层错误文本可能含用户内容，不能沿错误链泄露。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 启动弹窗直接使用此消息，区分占用、格式和位置，便于用户选择正确的数据空间。
        let message = match self {
            Self::AlreadyRunning => "此数据目录已由另一个 OpenTDM V2 实例使用",
            Self::UnknownDatabase => "无法识别此任务数据库，已保留原文件",
            Self::CorruptDatabase => "任务数据库损坏或格式无效，已保留原文件",
            Self::UnsupportedVersion => "此版本无法打开该任务数据库，已保留原文件",
            Self::UnsafePath => "数据目录必须是安全的本地可写目录，请检查路径及目录链接",
            Self::Io(std::io::ErrorKind::PermissionDenied) => "数据目录访问被拒绝，请检查读写权限",
            _ => return write!(formatter, "元数据操作失败：{self:?}"),
        };
        formatter.write_str(message)
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    /// 保留可定位的系统类别而不保留可能包含用户路径的错误文本。
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.kind())
    }
}
impl From<rusqlite::Error> for Error {
    /// SQLite 只保留数值错误码，坏库与非数据库文件可明确区分业务失败。
    fn from(error: rusqlite::Error) -> Self {
        match error {
            rusqlite::Error::SqliteFailure(code, _)
                if matches!(
                    code.code,
                    rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
                ) =>
            {
                Self::CorruptDatabase
            }
            rusqlite::Error::SqliteFailure(code, _) => Self::Database(code.extended_code),
            _ => Self::CorruptDatabase,
        }
    }
}

/// 提交指纹由接收服务根据规范化业务输入计算；本层只保存固定摘要，不写入回执原始 URL。
pub struct Submission {
    pub key: String,
    pub fingerprint: [u8; 32],
    pub task_id: String,
    pub source_identity: [u8; 32],
    pub source_locator: String,
    pub target_path: String,
    pub connections: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acceptance {
    Accepted(String),
    Existing(String),
    Deleted(String),
}

/// 分页投影故意省略来源地址和文件路径，避免诊断或界面误泄露签名参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRecord {
    pub id: String,
    pub state: String,
    pub generation: i64,
    pub total_bytes: Option<i64>,
    pub saved_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeRecord {
    pub start: i64,
    pub end: i64,
    pub saved: i64,
}

pub struct RunPlan {
    pub task_id: String,
    pub expected_generation: i64,
    pub total_bytes: i64,
    pub work_identity: String,
    pub ranges: Vec<RangeRecord>,
}

#[derive(Clone)]
pub struct TaskVersion {
    pub task_id: String,
    pub generation: i64,
}

/// 只能从写入线程的真实同步证明转换，不能让桌面调用者凭数字声明“已同步”。
pub struct SyncedCheckpoint {
    pub(super) task_id: String,
    pub(super) generation: i64,
    pub(super) work_identity: String,
    pub(super) saved_prefixes: Vec<i64>,
    pub(super) source_identity: [u8; 32],
    pub(super) layout: Vec<(i64, i64)>,
}

impl SyncedCheckpoint {
    /// 消费不可伪造的引擎证明，保留源、文件、布局和代次供 SQL 再次核验。
    pub fn from_writer(proof: opentdm_engine::writer::SyncProof) -> Self {
        let plan = proof.plan();
        Self {
            task_id: plan.task_id.clone(),
            generation: plan.generation as i64,
            work_identity: plan.file_identity.clone(),
            saved_prefixes: plan.ranges.iter().map(|r| r.written as i64).collect(),
            source_identity: plan.source_identity,
            layout: plan
                .ranges
                .iter()
                .map(|r| (r.range.start as i64, r.range.end as i64))
                .collect(),
        }
    }
}

/// 覆盖旧前缀前先让该区间的持久断点失效，事务提升整个运行代次以拒绝旧证明。
pub struct InvalidateRange {
    pub task_id: String,
    pub generation: i64,
    pub work_identity: String,
    pub range: usize,
}

/// 工作窃取拆分：受害区间缩到 `boundary`，新区间 `[boundary, end)` 以下一个序号追加，代次不变。
pub struct SplitRange {
    pub task_id: String,
    pub generation: i64,
    pub work_identity: String,
    pub victim: usize,
    pub boundary: i64,
    pub end: i64,
}

/// 清理完成证明同样不开放构造；V2-09 核对文件清理结果后才能结束删除事务。
pub struct CleanupCompleted {
    pub(super) version: TaskVersion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteResult {
    Pending(i64),
    Deleted,
}

#[derive(Debug, Clone)]
pub struct DatabaseInfo {
    pub sqlite_version: String,
    pub sqlite_source_id: String,
    pub schema_version: i64,
    pub journal_mode: String,
    pub synchronous: i64,
    pub foreign_keys: i64,
}

/// 标识和文本均在入队前限长；有界消息条数不能替代消息本身的大小约束。
pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// 空值和内嵌 NUL 不可进入持久字段，防止后续平台接口截断路径。
pub(super) fn valid_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.contains('\0')
}
