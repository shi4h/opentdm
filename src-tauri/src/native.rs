//! 原生能力按平台实现，对外保持同一组函数；不暴露任意 Shell 命令。
#[cfg(not(windows))]
#[path = "native/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "native/windows.rs"]
mod platform;

pub use platform::*;
