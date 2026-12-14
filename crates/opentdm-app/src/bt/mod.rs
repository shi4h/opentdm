//! BT 应用服务：独立于单文件流水线，只通过 bt_* 元数据与引擎窄封装工作。
mod naming;
mod ownership;
mod service;

pub use naming::{folder_name, relative_path};
pub use service::{BtAdd, BtDeleteReport, BtPreview, BtService, BtSource};

/// 受控错误类别，不携带种子内容或路径文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 种子内容或文件选择无效。
    Source,
    /// 缺少引擎可用的 v1 哈希，重试联网无法修复。
    InvalidMagnet,
    /// 磁力格式已通过，但在等待期限内没有取得元数据。
    MetadataTimeout,
    /// 种子中的名称或文件路径含越界、保留或不可移植的分量。
    UnsafeName,
    /// 目标目录无法固定、同名对象已存在或创建失败。
    Directory,
    /// 引擎拒绝了操作。
    Engine,
    /// 会话额度已由下载、做种或磁力元数据请求占用。
    PeerCapacity,
    TaskCapacity,
    /// 元数据事务失败。
    Metadata(crate::metadata::Error),
}

impl From<crate::metadata::Error> for Error {
    fn from(error: crate::metadata::Error) -> Self {
        Self::Metadata(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests;
