//! 普通 HTTP(S) 的可信来源、严格范围响应、有界重试和拉取式正文；不写磁盘或提交检查点。
mod cloud;
pub use cloud::{CloudLink, CloudResolver};
mod fetch;
mod hf;
pub use fetch::Fetched;
pub use hf::{verify_publish_digest, HfTokenReader};
pub mod limit;
mod plan;
mod protocol;
mod renewal;
mod request;
pub use renewal::{replacement_locator, RefreshGate};
pub(crate) mod retry;
mod transfer;
mod types;
pub use plan::DownloadPlan;
pub use tokio_util::sync::CancellationToken;
pub use transfer::Transfer;
pub use types::*;

use limit::{RequestClass, RequestLimiter};
use request::{RequestFailure, RequestSpec, Transport};
use retry::RetryState;
use std::time::Duration;

/// 必须给各来源共享同一个 limiter；此对象可克隆，不为每个 worker 重建 HTTP 连接池。
#[derive(Clone)]
pub struct HttpEngine {
    hub: hf::Hub,
    transport: Transport,
    retry_base: Duration,
}
impl HttpEngine {
    pub fn with_limiter(mut self, limiter: RequestLimiter) -> Self {
        self.transport.limiter = limiter;
        self
    }
    pub fn limiter(&self) -> &RequestLimiter {
        &self.transport.limiter
    }
    /// 执行计划固定本轮上限，实际请求由共享额度调度。
    pub fn plan(&self, source: Source, connections: u8) -> Result<DownloadPlan> {
        let layout = source.ranges();
        DownloadPlan::new(self.clone(), source, connections, layout)
    }
    /// 恢复任务按持久账本的当前布局（含历史拆分）建立计划；布局必须无缝覆盖来源。
    pub fn plan_with_layout(
        &self,
        source: Source,
        connections: u8,
        layout: Vec<ByteRange>,
    ) -> Result<DownloadPlan> {
        DownloadPlan::new(self.clone(), source, connections, layout)
    }
    /// 调整重试退避基数（默认 250 ms），次数、无进展与等待总量上限不变；主要供需要快速耗尽预算的测试使用。
    pub fn with_retry_base(mut self, base: Duration) -> Self {
        self.retry_base = base;
        self
    }
    /// 首版使用平台 TLS 证书验证，禁用内容解压；不读取或迁移任何旧凭据。
    pub fn new(limiter: RequestLimiter) -> Result<Self> {
        Ok(Self {
            hub: Default::default(),
            transport: Transport::new(limiter)?,
            retry_base: Duration::from_millis(250),
        })
    }

    /// GET 单字节探测实际范围和版本，错误有界重试；200 响应不下载整文件来探测能力。
    pub async fn probe(&self, raw: &str, cancel: &CancellationToken) -> Result<Source> {
        let url = parse_url(raw)?;
        self.probe_with(url, None, None, cancel).await
    }
    /// 通用探测与固定来源探测共用范围校验和有界重试。
    async fn probe_with(
        &self,
        url: reqwest::Url,
        session: Option<&hf::Session>,
        cloud: Option<&cloud::Session>,
        cancel: &CancellationToken,
    ) -> Result<Source> {
        let mut retry = RetryState::new(0);
        loop {
            retry.attempts += 1;
            match self.probe_once(url.clone(), session, cloud, cancel).await {
                Ok(source) => return Ok(source),
                Err(failure) => {
                    if !retry::retryable(failure.error.failure) {
                        return Err(retry.error(failure.error.stage, failure.error.failure));
                    }
                    self.transport.limiter.error();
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

    /// 只有精确 206 才确认范围能力；空文件接受 200/0 或明确 bytes */0，不认领其他 416。
    async fn probe_once(
        &self,
        url: reqwest::Url,
        session: Option<&hf::Session>,
        cloud: Option<&cloud::Session>,
        cancel: &CancellationToken,
    ) -> std::result::Result<Source, RequestFailure> {
        let spec = RequestSpec {
            referer: None,
            user_agent: None,
            cookie: None,
            quota_wait: None,
            authorization: None,
            url,
            range: Some(ByteRange { start: 0, end: 1 }),
            validator: None,
            class: RequestClass::Control,
        };
        let opened = match (session, cloud) {
            (Some(session), _) => session.send(self, spec, cancel).await?,
            (_, Some(session)) => session.send(self, spec, cancel).await?,
            _ => self.transport.send(spec, cancel).await?,
        };
        let headers = opened.response.headers();
        protocol::identity_encoding(headers)?;
        let validator = protocol::validator(headers)?;
        let (size, ranges, verify_body) = match opened.response.status().as_u16() {
            206 => {
                let (range, total) = protocol::content_range(headers)?;
                if range != (ByteRange { start: 0, end: 1 })
                    || protocol::length(headers)?.is_some_and(|length| length != 1)
                {
                    return Err(Error::new(Stage::Headers, Failure::InvalidRange).into());
                }
                (total, true, Some(1))
            }
            200 => {
                if protocol::single(headers, "content-range")?.is_some() {
                    return Err(Error::new(Stage::Headers, Failure::InvalidRange).into());
                }
                let size = protocol::length(headers)?
                    .ok_or_else(|| Error::new(Stage::Headers, Failure::SizeUnknown))?;
                (size, false, if size == 0 { Some(0) } else { None })
            }
            416 if protocol::single(headers, "content-range")? == Some("bytes */0") => {
                (0, false, None)
            }
            status => return Err(Error::new(Stage::Headers, Failure::HttpStatus(status)).into()),
        };
        let source = Source {
            hf: None,
            cloud: None,
            filename: protocol::filename(headers, opened.response.url())?,
            authorization: opened.authorization.clone(),
            url: opened.response.url().clone(),
            size,
            ranges,
            validator,
        };
        if let Some(expected) = verify_body {
            // 多读一字节核验探测响应结束，不能只读第一字节就信任过长或断流响应。
            let mut body = opened.into_body();
            let mut bytes = [0u8; 2];
            let mut received = 0;
            loop {
                let count = body
                    .read(&mut bytes, self.transport.timeout, cancel)
                    .await?;
                if count == 0 {
                    break;
                }
                received += count;
                if received > expected {
                    return Err(Error::new(Stage::Body, Failure::ExcessBody).into());
                }
            }
            if received != expected {
                return Err(Error::new(Stage::Body, Failure::ShortRead).into());
            }
        }
        Ok(source)
    }

    /// 为一条逻辑区间建立有界流；并发调度由上层安排，不在此处偷偷创建后台任务。
    pub fn transfer(
        &self,
        request: TransferRequest,
        cancel: CancellationToken,
    ) -> Result<Transfer> {
        Transfer::new(self.clone(), request, cancel)
    }
}

/// 接收入口统一 URL 规范化，稳定提交指纹在联网之前即可比对，错误不回显原地址。
pub fn normalize_locator(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let url = parse_url(raw)?;
    hf::parse(raw, &url)?;
    Ok(url.to_string())
}

#[cfg(test)]
mod tests;
