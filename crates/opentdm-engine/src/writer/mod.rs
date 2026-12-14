//! 有界单写入者与文件同步证明；不包含数据库连接，调用方必须在证明之后提交持久事务。
mod actor;
mod budget;
mod types;
pub use actor::{ReadBlock, StealRequest, WriteRequest, Writer, WriterClient};
pub use budget::*;
pub use types::*;

#[cfg(test)]
mod tests;
