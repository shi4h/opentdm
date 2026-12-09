//! 下载引擎边界；HTTP 来源与流式传输不依赖桌面、数据库或工作文件平台封装。

pub mod ftp;
pub mod bt;
pub mod hls;
pub mod http;
pub mod transfer;
pub mod writer;

/// 桌面宿主在任务服务成功启动后开放下载操作。
pub const DOWNLOADS_READY: bool = true;
