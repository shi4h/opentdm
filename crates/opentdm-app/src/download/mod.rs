//! 已准备任务的传输、单写入者和数据库检查点接线；接收、调度、发布及 UI 暂停回执由后续票负责。
mod run;
mod target;
pub use run::{PreparedDownload, PreparedRequest, RunError, RunReport, SavedCheckpoint};
pub use target::FileTarget;

#[cfg(test)]
mod tests;
