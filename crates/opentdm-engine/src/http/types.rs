use reqwest::Url;
use std::{fmt, time::Duration};

pub const MAX_BYTES: u64 = 9_007_199_254_740_991;
pub const BUFFER_SIZE: usize = 64 * 1024;
pub const MAX_ATTEMPTS: u8 = 12;
pub const MAX_NO_PROGRESS: u8 = 3;
pub const WAIT_BUDGET: Duration = Duration::from_secs(600);
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Input,
    Quota,
    Headers,
    Body,
    Retry,
    Consumer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    CredentialUnavailable,
    InvalidToken,
    TokenRequired,
    Forbidden,
    GatedRepo,
    DataDenied,
    AddressExpired,
    HfNotFound,
    InvalidMetadata,
    HashMismatch,
    RangeBusy,
    InvalidInput,
    QueueFull,
    Cancelled,
    Network,
    Timeout,
    HttpStatus(u16),
    InvalidRange,
    InvalidLength,
    Encoding,
    SourceChanged,
    Redirect,
    SizeUnknown,
    ShortRead,
    ExcessBody,
    Framing,
    Unsupported,
    AttemptsExhausted,
    FtpLogin,
    FtpStatus(u16),
    TlsFailed,
    NotRegularFile,
    NoProgress,
    WaitBudget,
    RestartRequired,
    Finished,
}

/// 所有诊断都由固定字段构造，不存 URL、响应体、认证头或底层网络错误文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub range: Option<ByteRange>,
    pub stage: Stage,
    pub failure: Failure,
    pub attempt: u8,
    pub no_progress: u8,
    pub waited: Duration,
    /// 服务端在最后一次失败响应中要求的最早重试延迟；跨预算重领时仍须遵守。
    pub retry_after: Option<Duration>,
}
impl Error {
    /// 初始错误不假造重试统计；传输层会在返回前补上当前区间真实计数。
    pub(crate) fn new(stage: Stage, failure: Failure) -> Self {
        Self {
            range: None,
            stage,
            failure,
            attempt: 0,
            no_progress: 0,
            waited: Duration::ZERO,
            retry_after: None,
        }
    }
}
impl fmt::Display for Error {
    /// 使用固定类别展示错误，绝不将 reqwest 的包含 URL 的错误链传给 UI。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "HTTP 传输失败：{self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Clone)]
pub(super) enum Validator {
    Etag(String),
    Modified(String),
}
impl Validator {
    /// 验证值仅供请求与响应比对，不出现在公开 Debug 或错误字段中。
    pub(super) fn value(&self) -> &str {
        match self {
            Self::Etag(value) | Self::Modified(value) => value,
        }
    }
}

/// 由真实 GET 探测产生，调用者不能伪造可信版本或直接替换签名地址。
#[derive(Clone)]
pub struct Source {
    pub(super) cloud: Option<std::sync::Arc<super::cloud::Session>>,
    pub(super) hf: Option<std::sync::Arc<super::hf::Session>>,
    pub(super) filename: String,
    pub(super) authorization: Option<reqwest::header::HeaderValue>,
    pub(super) url: Url,
    pub(super) size: u64,
    pub(super) ranges: bool,
    pub(super) validator: Option<Validator>,
}
impl fmt::Debug for Source {
    /// 来源只公开能力和大小，路径、查询参数、认证信息及服务端 ETag 均不参与格式化。
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Source")
            .field("size", &self.size)
            .field("resumable", &self.can_resume())
            .finish()
    }
}
impl Source {
    /// 只返回可入库的固定模型身份，普通任务保留其原有定位格式。
    pub fn hf_locator(&self) -> Option<String> {
        self.hf.as_ref().map(|s| s.identity.locator())
    }
    /// 文件名只作为建议，应用仍须执行 NTFS 单组件及目标冲突核验；不包含 URL 查询参数。
    pub fn suggested_filename(&self) -> &str {
        &self.filename
    }
    /// 绑定已验证最终地址、版本、大小和认证上下文；只返回摘要，不向元数据诊断暴露秘密。
    pub fn identity_digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        if let Some(session) = &self.cloud {
            return session.version;
        }
        if let Some(locator) = self.hf_locator() {
            // 固定身份及范围能力绑定断点，临时签名和账号替换不会改变同一文件的身份。
            hash.update(locator.as_bytes());
            hash.update([u8::from(self.can_resume())]);
            return hash.finalize().into();
        }
        for value in [
            self.url.as_str().as_bytes(),
            self.validator
                .as_ref()
                .map_or(&[][..], |validator| validator.value().as_bytes()),
            self.authorization
                .as_ref()
                .map_or(&[][..], |value| value.as_bytes()),
        ] {
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value);
        }
        hash.update(self.size.to_le_bytes());
        hash.update([u8::from(self.can_resume())]);
        hash.finalize().into()
    }
    /// 探测确认的总大小不代表已接收或已保存的字节数。
    pub fn size(&self) -> u64 {
        self.size
    }
    /// 只有实际 Range 能力及可信版本同时存在，才能跨请求拼接内容。
    pub fn can_resume(&self) -> bool {
        self.ranges && self.validator.is_some()
    }
    /// 网盘按每 64 KiB 一个区间起步，最多 48 个。仅首次创建工作文件时生成布局。
    pub fn ranges(&self) -> Vec<ByteRange> {
        let count = if self.can_resume() {
            if self.cloud.is_some() {
                self.size.min(
                    self.size
                        .div_ceil(BUFFER_SIZE as u64)
                        .clamp(INITIAL_RANGES, 48),
                )
            } else {
                self.size.min(INITIAL_RANGES)
            }
        } else {
            u64::from(self.size > 0)
        };
        let mut start = 0;
        let mut result = Vec::new();
        for index in 0..count {
            let length = self.size / count + u64::from(index < self.size % count);
            result.push(ByteRange {
                start,
                end: start + length,
            });
            start += length;
        }
        result
    }
}

/// 普通来源的初始逻辑区间数上限。
pub const INITIAL_RANGES: u64 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

pub struct TransferRequest {
    pub source: Source,
    pub range: ByteRange,
    pub received_prefix: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEvent {
    /// 消费端应重置本次完整响应的数据责任，然后显式 acknowledge_restart，不能追加旧前缀。
    Restart {
        attempt: u8,
    },
    /// 本次缓冲区前 length 字节的逻辑位置，只代表接收完成，未声明磁盘已写或已同步。
    Data {
        offset: u64,
        length: usize,
    },
    Complete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetrySnapshot {
    pub range: Option<ByteRange>,
    pub attempts: u8,
    pub attempt_limit: u8,
    pub no_progress: u8,
    pub waited: Duration,
    pub next_wait: Duration,
    pub last_failure: Option<Failure>,
}

/// 同一主机不同端口共用配额；仅允许 HTTP(S)，内嵌认证信息稍后由传输层提取并限制同源。
pub(super) fn parse_url(raw: &str) -> Result<Url> {
    if raw.len() > 8192 {
        return Err(Error::new(Stage::Input, Failure::InvalidInput));
    }
    let mut url = Url::parse(raw).map_err(|_| Error::new(Stage::Input, Failure::InvalidInput))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::new(Stage::Input, Failure::InvalidInput));
    }
    url.set_fragment(None);
    Ok(url)
}
