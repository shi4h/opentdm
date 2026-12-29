//! HLS 点播下载：全部分段（含 fMP4 初始化段）按解密后的字节顺序映射到一条逻辑字节轴，
//! 再切成至多 32 个区间，与 HTTP、FTP 共用写入协调者与检查点；工作文件是顺序拼接的 TS／fMP4。
pub mod convert;
mod plan;
pub mod playlist;
pub mod source;
mod stream;

pub use plan::HlsPlan;
pub use source::{is_hls, Source};

use playlist::KeyRef;

/// 一段内容在逻辑字节轴上的位置；`cipher_len` 是网络上的字节数，`plain_len` 是写入文件的字节数。
#[derive(Debug, Clone)]
pub struct Segment {
    pub url: String,
    pub key: Option<KeyRef>,
    pub(crate) version: Option<[u8; 32]>,
    pub cipher_len: u64,
    pub plain_len: u64,
    pub start: u64,
}
impl Segment {
    pub fn end(&self) -> u64 {
        self.start + self.plain_len
    }
}

#[cfg(test)]
mod retry_after_tests;
#[cfg(test)]
mod tests;
