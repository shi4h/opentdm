use std::{fmt, io};

pub type Result<T> = std::result::Result<T, Error>;
pub const MAX_FILE_SIZE: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    OpenDirectory,
    Inspect,
    Create,
    Reopen,
    Resize,
    Read,
    Write,
    Sync,
    Publish,
    Remove,
}

/// 失败只保留阶段和系统数值码，避免把用户路径、来源和凭据带入通用日志。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    InvalidPath,
    InvalidName,
    InvalidRecord,
    UnsupportedLocation,
    UnsupportedFileSystem,
    ReparsePoint,
    IdentityMismatch,
    MultipleLinks,
    TargetExists,
    InvalidState,
    Bounds,
    NotSynced,
    Unavailable {
        operation: Operation,
        code: i32,
    },
    Io {
        operation: Operation,
        kind: io::ErrorKind,
        code: Option<i32>,
    },
}
impl fmt::Display for Error {
    /// 应用层据类别提供操作提示；错误不包含原始路径或未经控制的系统字符串。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "工作文件操作失败：{self:?}")
    }
}
impl std::error::Error for Error {}

/// 将设备失联与普通 I/O 错误区分，调用者只能停止并保留记录，不能自动换目录。
pub(super) fn io_error(operation: Operation, error: io::Error) -> Error {
    match error.raw_os_error() {
        Some(code @ (21 | 55 | 433 | 1117 | 1167)) => Error::Unavailable { operation, code },
        _ => Error::Io {
            operation,
            kind: error.kind(),
            code: error.raw_os_error(),
        },
    }
}

/// 同一卷的 128 位文件 ID 加创建时间；它不是内容摘要，不能单独证明已完成下载。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectIdentity {
    pub volume_serial: u64,
    pub file_id: [u8; 16],
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryIdentity {
    pub volume_guid: String,
    pub object: ObjectIdentity,
}

/// 来源是应用持久登记，不接受前端直接提供；恢复时再次核验目录、文件和生成名称。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkRecord {
    pub task_id: String,
    pub generation: u64,
    pub directory: DirectoryIdentity,
    pub file: ObjectIdentity,
    pub work_name: String,
    pub final_name: String,
    pub expected_size: u64,
}

pub struct CreateWork {
    pub task_id: String,
    pub generation: u64,
    pub final_name: String,
    pub expected_size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkState {
    Working,
    Published,
    Removed,
}

/// 只代表底层改名已成功，不代表 SQLite 完成事务或可信摘要校验已经提交。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedFile {
    pub directory: DirectoryIdentity,
    pub file: ObjectIdentity,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    pub guid: String,
    pub file_system: String,
    pub drive_type: u32,
}

/// 文件名只允许单组件，拒绝流、设备名和 Windows 会折叠的末尾点／空格。
pub(super) fn validate_name(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_uppercase();
    let numbered_device = ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    if name.is_empty()
        || name.encode_utf16().count() > 255
        || matches!(name, "." | "..")
        || name.ends_with(['.', ' '])
        || name.chars().any(|c| c < ' ' || "<>:\"/\\|?*".contains(c))
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || numbered_device
    {
        return Err(Error::InvalidName);
    }
    Ok(())
}

/// 工作名只能来自有效任务身份和运行代次，既有同名文件只能报冲突，不能接管。
pub(super) fn work_name(task: &str, generation: u64) -> Result<String> {
    if task.is_empty()
        || task.len() > 128
        || !task
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || generation == 0
        || generation > MAX_FILE_SIZE
    {
        return Err(Error::InvalidRecord);
    }
    Ok(format!(".opentdm-{task}-{generation}.partial"))
}

/// 最终名字不进入内部工作命名空间，防止成功发布仍能被旧工作路径再次认领。
pub(super) fn validate_final_name(name: &str) -> Result<()> {
    validate_name(name)?;
    if name.to_ascii_lowercase().starts_with(".opentdm-") {
        return Err(Error::InvalidName);
    }
    Ok(())
}

/// 分类与系统查询分开，以便对缺少实物设备的分支进行明确的受控覆盖。
pub(super) fn classify_volume(info: &VolumeInfo) -> Result<()> {
    if !matches!(info.drive_type, 2 | 3) {
        return Err(Error::UnsupportedLocation);
    }
    if info.file_system != "NTFS" {
        return Err(Error::UnsupportedFileSystem);
    }
    Ok(())
}
