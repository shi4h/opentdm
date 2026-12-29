//! 供 HLS 等协议取清单、密钥与分段的窄 GET 入口：共用限流、重定向、超时与系统代理，不暴露传输内部类型。
use super::{
    limit::RequestClass,
    protocol,
    request::{Body, RequestFailure, RequestSpec},
    retry::{self, RetryState},
    types::*,
    CancellationToken, HttpEngine,
};
use std::time::Duration;

/// 已校验响应头的拉取式正文；只代表网络接收，不聚合整个响应。
pub struct Fetched {
    body: Body,
    timeout: Duration,
    length: Option<u64>,
    total: Option<u64>,
    url: String,
    version: Option<[u8; 32]>,
}
// A strong validator is scoped to the final resource URL. Store only its digest.
fn resource_version(response: &reqwest::Response) -> Result<Option<[u8; 32]>> {
    use sha2::{Digest, Sha256};
    Ok(protocol::validator(response.headers())?.map(|validator| {
        let mut hash = Sha256::new();
        hash.update(response.url().as_str());
        hash.update([0]);
        hash.update(validator.value());
        hash.finalize().into()
    }))
}
impl Fetched {
    pub(crate) fn version(&self) -> Option<[u8; 32]> {
        self.version
    }

    /// 响应声明的正文长度。
    pub fn length(&self) -> Option<u64> {
        self.length
    }
    /// 区间请求时服务端报告的完整对象大小。
    pub fn total(&self) -> Option<u64> {
        self.total
    }
    /// 重定向后的最终地址，用于解析相对引用；调用方不得写入日志或诊断。
    pub fn url(&self) -> &str {
        &self.url
    }
    /// 超时只围绕实际读取，返回 0 表示正文结束。
    pub async fn read(&mut self, buffer: &mut [u8], cancel: &CancellationToken) -> Result<usize> {
        self.body.read(buffer, self.timeout, cancel).await
    }
}

impl HttpEngine {
    /// 探测对象大小与是否支持区间：206 取 Content-Range 总长，200 取 Content-Length；有界重试。
    pub(crate) async fn probe_size(
        &self,
        raw: &str,
        cancel: &CancellationToken,
    ) -> Result<(u64, bool, Option<[u8; 32]>)> {
        let mut retry = RetryState::new(0);
        loop {
            retry.attempts += 1;
            match self.probe_size_once(raw, cancel).await {
                Ok(found) => return Ok(found),
                Err(failure) => {
                    if !retry::retryable(failure.error.failure) {
                        return Err(retry.error(failure.error.stage, failure.error.failure));
                    }
                    retry.failed(
                        failure.error.failure,
                        0,
                        failure.retry_after,
                        self.retry_base,
                    )?;
                    retry.wait(cancel).await?;
                }
            }
        }
    }

    async fn probe_size_once(
        &self,
        raw: &str,
        cancel: &CancellationToken,
    ) -> std::result::Result<(u64, bool, Option<[u8; 32]>), RequestFailure> {
        let spec = RequestSpec {
            referer: None,
            user_agent: None,
            cookie: None,
            quota_wait: None,
            authorization: None,
            url: parse_url(raw)?,
            range: Some(ByteRange { start: 0, end: 1 }),
            validator: None,
            class: RequestClass::Control,
        };
        let opened = self.transport.send(spec, cancel).await?;
        let headers = opened.response.headers();
        protocol::identity_encoding(headers)?;
        match opened.response.status().as_u16() {
            206 => {
                let (range, total) = protocol::content_range(headers)?;
                if range != (ByteRange { start: 0, end: 1 }) {
                    return Err(Error::new(Stage::Headers, Failure::InvalidRange).into());
                }
                Ok((total, true, resource_version(&opened.response)?))
            }
            200 => {
                let length = protocol::length(headers)?
                    .ok_or_else(|| Error::new(Stage::Headers, Failure::SizeUnknown))?;
                Ok((length, false, resource_version(&opened.response)?))
            }
            status => Err(Error::new(Stage::Headers, Failure::HttpStatus(status)).into()),
        }
    }

    /// 区间请求必须得到与请求完全一致的 206；无区间请求必须是 200，其余状态一律拒绝。
    async fn open_fetch_once(
        &self,
        raw: &str,
        range: Option<ByteRange>,
        class: RequestClass,
        quota_wait: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        cancel: &CancellationToken,
    ) -> std::result::Result<Fetched, RequestFailure> {
        let spec = RequestSpec {
            referer: None,
            user_agent: None,
            cookie: None,
            quota_wait,
            authorization: None,
            url: parse_url(raw)?,
            range,
            validator: None,
            class,
        };
        let opened = self.transport.send(spec, cancel).await?;
        let headers = opened.response.headers();
        protocol::identity_encoding(headers)?;
        let status = opened.response.status().as_u16();
        let length = protocol::length(headers)?;
        let total = match (range, status) {
            (Some(want), 206) => {
                let (got, total) = protocol::content_range(headers)?;
                if got != want || length.is_some_and(|value| value != want.end - want.start) {
                    return Err(Error::new(Stage::Headers, Failure::InvalidRange).into());
                }
                Some(total)
            }
            (None, 200) => None,
            _ => return Err(Error::new(Stage::Headers, Failure::InvalidRange).into()),
        };
        let url = opened.response.url().to_string();
        let version = resource_version(&opened.response)?;
        Ok(Fetched {
            version,
            body: opened.into_body(),
            timeout: self.transport.timeout,
            length,
            total,
            url,
        })
    }

    /// 分段数据流使用：单次尝试，重试预算由调用方的流统一管理。
    pub async fn open_fetch(
        &self,
        raw: &str,
        range: Option<ByteRange>,
        cancel: &CancellationToken,
    ) -> Result<Fetched> {
        self.open_fetch_once(raw, range, RequestClass::Data, None, cancel)
            .await
            .map_err(|failure| failure.error)
    }

    /// 带额度等待标记的分段数据流拉取入口，供 HLS 等协议精确上报 `waitingResource` 状态；
    /// 失败时同时返回服务端 `Retry-After`，由调用方的重试状态统一执行 R05 累计等待预算。
    pub(crate) async fn open_fetch_tracked(
        &self,
        raw: &str,
        range: Option<ByteRange>,
        quota_wait: std::sync::Arc<std::sync::atomic::AtomicBool>,
        cancel: &CancellationToken,
    ) -> std::result::Result<Fetched, (Error, Option<Duration>)> {
        self.open_fetch_once(raw, range, RequestClass::Data, Some(quota_wait), cancel)
            .await
            .map_err(|failure| (failure.error, failure.retry_after))
    }

    /// 取清单、密钥等小文档：有界重试，正文超过 `limit` 字节即拒绝；同时返回最终地址。
    pub async fn fetch_bytes(
        &self,
        raw: &str,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Result<(Vec<u8>, String)> {
        let mut retry = RetryState::new(0);
        loop {
            retry.attempts += 1;
            match self.read_small(raw, limit, cancel).await {
                Ok(found) => return Ok(found),
                Err(failure) => {
                    if !retry::retryable(failure.error.failure) {
                        return Err(retry.error(failure.error.stage, failure.error.failure));
                    }
                    retry.failed(
                        failure.error.failure,
                        0,
                        failure.retry_after,
                        self.retry_base,
                    )?;
                    retry.wait(cancel).await?;
                }
            }
        }
    }

    async fn read_small(
        &self,
        raw: &str,
        limit: usize,
        cancel: &CancellationToken,
    ) -> std::result::Result<(Vec<u8>, String), RequestFailure> {
        let mut opened = self
            .open_fetch_once(raw, None, RequestClass::Control, None, cancel)
            .await?;
        if opened.length().is_some_and(|value| value > limit as u64) {
            return Err(Error::new(Stage::Headers, Failure::InvalidLength).into());
        }
        let mut data = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let count = opened.read(&mut chunk, cancel).await?;
            if count == 0 {
                break;
            }
            if data.len() + count > limit {
                return Err(Error::new(Stage::Body, Failure::ExcessBody).into());
            }
            data.extend_from_slice(&chunk[..count]);
        }
        if opened
            .length()
            .is_some_and(|value| value != data.len() as u64)
        {
            return Err(Error::new(Stage::Body, Failure::ShortRead).into());
        }
        Ok((data, opened.url))
    }
}
