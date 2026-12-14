//! 应用服务入口；启动配置与事务元数据独立于 Tauri，下载调度在后续票中接入。

mod data_root;
pub mod bt;
pub mod download;
pub mod files;
pub mod metadata;
pub mod media;
mod startup;
pub mod tasks;

pub use data_root::prepare_runtime_directory;
pub use startup::{resolve_data_directory, LaunchOptions};

/// 返回真实能力状态，供桌面层展示未就绪；没有接收任务或创建下载的副作用。
pub fn downloads_ready() -> bool {
    opentdm_engine::DOWNLOADS_READY
}
