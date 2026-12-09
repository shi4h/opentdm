//! 平台文件对象实现；两个平台向上提供同一组接口，上层不含平台分支。
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub(super) use unix::*;
#[cfg(windows)]
pub(super) use windows::*;
