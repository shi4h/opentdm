//! 普通下载的可靠接收、唯一调度器及单项／批量控制；不执行最终文件发布。
mod actor;
mod batch;
mod convert;
mod disposition;
pub(crate) mod prepare;
pub(crate) mod scheduling;
pub use scheduling::Scheduling;
mod service;
mod shutdown;
pub use shutdown::{Application, SourceWork};
mod types;
pub use batch::{
    BatchAddRequest, BatchAddResult, BatchControlRequest, BatchControlResult, BatchItem,
    BatchItemResult, ControlAction, ControlItemResult,
};
pub use service::{TaskClient, TaskService};
pub use types::*;

#[cfg(test)]
mod tests;
