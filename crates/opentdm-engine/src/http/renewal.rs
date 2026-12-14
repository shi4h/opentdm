use super::{types::*, CancellationToken};
use reqwest::Url;
use std::future::Future;
use std::sync::atomic::{AtomicU8, Ordering};

/// 手动换链只接受普通 HTTP(S)，在访问候选来源或读取任何 HF 凭据前完成分类。
pub fn replacement_locator(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let url = parse_url(raw)?;
    if super::hf::parse(raw, &url)?.is_some() || url.as_str().len() > 8192 {
        return Err(Error::new(Stage::Input, Failure::InvalidInput));
    }
    Ok(url.into())
}

/// 一轮传输持有一个刷新协调器。区间记录发请求时的代次，同代过期只重取一次。
#[derive(Default)]
pub struct RefreshGate {
    generation: AtomicU8,
    failure: tokio::sync::Mutex<Option<Error>>,
}

impl RefreshGate {
    /// 普通请求直接取代次，已确认的终态错误由同轮所有区间共享。
    pub fn current(&self) -> Result<u8> {
        if let Some(error) = self.failure.try_lock().ok().and_then(|state| state.clone()) {
            return Err(error);
        }
        Ok(self.generation.load(Ordering::Acquire))
    }

    /// 首个等待者负责核对固定身份和更新临时地址。单次取消允许其他区间接手。
    pub async fn renew<F, Fut>(
        &self,
        previous: u8,
        cancel: &CancellationToken,
        refresh: F,
    ) -> Result<u8>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let cancelled = || Error::new(Stage::Headers, Failure::Cancelled);
        let mut failure = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled()),
            lock = self.failure.lock() => lock,
        };
        if let Some(error) = &*failure {
            return Err(error.clone());
        }
        let current = self.generation.load(Ordering::Acquire);
        if previous != current {
            return Ok(current);
        }
        if current >= 3 {
            return Err(Error::new(Stage::Headers, Failure::AddressExpired));
        }
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled()),
            result = refresh() => result,
        };
        if let Err(error) = result {
            if error.failure != Failure::Cancelled {
                *failure = Some(error.clone());
            }
            return Err(error);
        }
        self.generation.store(current + 1, Ordering::Release);
        Ok(current + 1)
    }
}

/// 保留参数名、顺序和编码。仅在已有签名字段时忽略其值及关联的有效期。
fn resource_key(mut url: Url) -> Url {
    let Some(query) = url.query() else { return url };
    let mut signed = false;
    let mut fields = Vec::new();
    for part in query.split('&') {
        let Some((name, value)) = part.split_once('=') else {
            fields.push(part);
            continue;
        };
        match name.to_ascii_lowercase().as_str() {
            "signature" | "sig" | "x-amz-signature" | "x-goog-signature" if !value.is_empty() => {
                signed = true;
                fields.push(&part[..=name.len()]);
            }
            "expires" | "x-amz-date" | "x-amz-expires" | "x-goog-date" | "x-goog-expires" => {
                fields.push(&part[..=name.len()]);
            }
            _ => fields.push(part),
        }
    }
    if signed {
        let query = fields.join("&");
        url.set_query(Some(&query));
    }
    url
}

impl Source {
    /// 用新探测的版本、范围能力和认证上下文复算旧摘要，避免旧地址过期后依赖再次访问。
    pub fn verifies_previous(&self, locator: &str, expected: &[u8; 32]) -> bool {
        if self.hf.is_some()
            || !self.can_resume()
            || !matches!(self.validator, Some(Validator::Etag(_)))
        {
            return false;
        }
        if &self.identity_digest() == expected {
            return true;
        }
        let Ok(previous) = parse_url(locator) else {
            return false;
        };
        if resource_key(previous.clone()) != resource_key(self.url.clone()) {
            return false;
        }
        let mut original = self.clone();
        original.url = previous;
        &original.identity_digest() == expected
    }
}
