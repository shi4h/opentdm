use super::{
    limit::{Permit, RequestClass, RequestLimiter},
    protocol,
    types::*,
};
use futures_util::TryStreamExt;
use reqwest::{Client, Response, Url};
use std::{io, pin::Pin, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::{io::StreamReader, sync::CancellationToken};

#[derive(Clone)]
pub(super) struct Transport {
    pub client: Client,
    pub limiter: RequestLimiter,
    pub timeout: Duration,
}
#[derive(Clone)]
pub(super) struct RequestSpec {
    pub referer: Option<&'static str>,
    pub user_agent: Option<&'static str>,
    pub cookie: Option<reqwest::header::HeaderValue>,
    pub quota_wait: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub authorization: Option<reqwest::header::HeaderValue>,
    pub url: Url,
    pub range: Option<ByteRange>,
    pub validator: Option<Validator>,
    pub class: RequestClass,
}

fn same_cookie_scope(initial: &Url, current: &Url) -> bool {
    if initial.origin() == current.origin() {
        return true;
    }
    if initial.scheme() != "https" || current.scheme() != "https" || current.port().is_some() {
        return false;
    }
    let (Some(a), Some(b)) = (initial.domain(), current.domain()) else {
        return false;
    };
    let (a, b) = (
        a.trim_end_matches('.').to_ascii_lowercase(),
        b.trim_end_matches('.').to_ascii_lowercase(),
    );
    ["quark.cn", "uc.cn"].iter().any(|suffix| {
        let dot = format!(".{suffix}");
        (a == *suffix || a.ends_with(&dot)) && (b == *suffix || b.ends_with(&dot))
    })
}
pub(super) struct OpenResponse {
    pub authorization: Option<reqwest::header::HeaderValue>,
    pub response: Response,
    permit: Permit,
}
pub(super) struct Body {
    reader: Pin<Box<dyn AsyncRead + Send>>,
    pub(super) permit: Permit,
}
pub(super) struct RequestFailure {
    pub error: Error,
    pub retry_after: Option<Duration>,
}
impl From<Error> for RequestFailure {
    /// 非 HTTP 状态故障没有 Retry-After，仍保留其明确阶段和失败类别。
    fn from(error: Error) -> Self {
        Self {
            error,
            retry_after: None,
        }
    }
}

impl Transport {
    /// 只发送 GET；自动重定向、客户端隐式重试、自动解压和 Referer 都关闭，由本层明确控制。
    pub fn new(limiter: RequestLimiter) -> Result<Self> {
        let builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(4)
            .user_agent("OpenTDM-V2");
        // 回环协议测试不使用开发机代理；生产构建继续沿用系统代理配置。
        #[cfg(any(test, feature = "loopback-test"))]
        let builder = builder.no_proxy();
        let client = builder
            .build()
            .map_err(|_| Error::new(Stage::Input, Failure::Network))?;
        Ok(Self {
            client,
            limiter,
            timeout: Duration::from_secs(30),
        })
    }

    /// 每一跳按实际目标主机重新取得额度；前一响应先关闭，禁止占着一个主机令牌等另一个。
    pub async fn send(
        &self,
        spec: RequestSpec,
        cancel: &CancellationToken,
    ) -> std::result::Result<OpenResponse, RequestFailure> {
        self.send_with_policy(spec, cancel, None).await
    }
    /// 模型请求逐跳读取受保护凭据并检查官方来源头，所有请求仍通过同一配额器。
    pub async fn send_with_policy(
        &self,
        spec: RequestSpec,
        cancel: &CancellationToken,
        policy: Option<&super::hf::Policy<'_>>,
    ) -> std::result::Result<OpenResponse, RequestFailure> {
        // 保留 V1 URL Basic 认证能力，但立即移出请求 URL；后续只向明确的原始同源发送。
        let initial = self
            .client
            .get(spec.url)
            .build()
            .map_err(|_| Error::new(Stage::Input, Failure::InvalidInput))?;
        // 无法正确解码的 userinfo 不可留在 URL 上交给下层，防止意外传播或输出。
        if !initial.url().username().is_empty() || initial.url().password().is_some() {
            return Err(Error::new(Stage::Input, Failure::InvalidInput).into());
        }
        let authorization = spec.authorization.or_else(|| {
            initial
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .cloned()
        });
        let initial_url = initial.url().clone();
        let mut url = initial_url.clone();
        let authenticated_origin = url.origin();
        for hop in 0..=10 {
            // 仅在实际主机配额等待期间显示等待资源。重定向每一跳重新登记。
            if let Some(wait) = &spec.quota_wait {
                wait.store(true, std::sync::atomic::Ordering::Release);
            }
            let permit = self
                .limiter
                .acquire(url.host_str().unwrap().to_owned(), spec.class, cancel)
                .await;
            if let Some(wait) = &spec.quota_wait {
                wait.store(false, std::sync::atomic::Ordering::Release);
            }
            let permit = permit?;
            let mut request = self
                .client
                .get(url.clone())
                .header("Accept-Encoding", "identity");
            if let Some(referer) = spec.referer {
                request = request.header("Referer", referer);
            }
            if let Some(user_agent) = spec.user_agent {
                request = request.header(reqwest::header::USER_AGENT, user_agent);
            }
            let trusted = policy.is_some_and(|p| p.trusted(&url));
            let mut authenticated = false;
            if let Some(p) = policy {
                if trusted {
                    request = request
                        .header("Cache-Control", "no-cache")
                        .header("Pragma", "no-cache");
                    if let Some(value) = p.authorization(cancel).await? {
                        authenticated = true;
                        request = request.header(reqwest::header::AUTHORIZATION, value);
                    }
                }
            } else {
                if url.origin() == authenticated_origin {
                    if let Some(value) = &authorization {
                        request = request.header(reqwest::header::AUTHORIZATION, value.clone());
                    }
                }
                if same_cookie_scope(&initial_url, &url) {
                    if let Some(value) = &spec.cookie {
                        request = request.header(reqwest::header::COOKIE, value.clone());
                    }
                }
            }
            if let Some(range) = spec.range {
                request =
                    request.header("Range", format!("bytes={}-{}", range.start, range.end - 1));
            }
            if let Some(validator) = &spec.validator {
                request = request.header("If-Range", validator.value());
            }
            // 仅给建立请求到响应头设置超时，不让消费端背压时间混进正文无数据计时。
            let ttfb_start = std::time::Instant::now();
            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::new(Stage::Headers, Failure::Cancelled).into()),
                result = tokio::time::timeout(self.timeout, request.send()) => match result {
                    Err(_) => return Err(Error::new(Stage::Headers, Failure::Timeout).into()),
                    Ok(Err(error)) => return Err(Error::new(Stage::Headers, if error.is_timeout() { Failure::Timeout } else { Failure::Network }).into()),
                    Ok(Ok(response)) => response,
                }
            };
            let ttfb = ttfb_start.elapsed();
            if let Some(super::hf::Policy {
                purpose: super::hf::Purpose::File(id),
                ..
            }) = policy.filter(|_| trusted && response.status().as_u16() < 400)
            {
                id.check_headers(response.headers())?;
            }
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                if hop == 10 {
                    return Err(Error::new(Stage::Headers, Failure::Redirect).into());
                }
                let location = protocol::single(response.headers(), "location")?
                    .ok_or_else(|| Error::new(Stage::Headers, Failure::Redirect))?;
                let next = url
                    .join(location)
                    .map_err(|_| Error::new(Stage::Headers, Failure::Redirect))?;
                let next = parse_url(next.as_str())
                    .map_err(|_| Error::new(Stage::Headers, Failure::Redirect))?;
                if policy.is_some_and(|p| {
                    matches!(p.purpose, super::hf::Purpose::Metadata) && !p.trusted(&next)
                }) {
                    return Err(Error::new(Stage::Headers, Failure::Redirect).into());
                }
                if !next.username().is_empty() || next.password().is_some() {
                    return Err(Error::new(Stage::Headers, Failure::Redirect).into());
                }
                if url.scheme() == "https" && next.scheme() != "https" {
                    return Err(Error::new(Stage::Headers, Failure::Redirect).into());
                }
                // 公网 HTTPS 来源（如网盘签名链接）不允许被重定向至 IP 字面量或本地/内网保留域名。
                if url.scheme() == "https" && url.domain().is_some() {
                    let allowed = next.domain().is_some_and(|host| {
                        let host = host.trim_end_matches('.').to_ascii_lowercase();
                        host != "localhost"
                            && !host.ends_with(".localhost")
                            && !host.ends_with(".local")
                            && !host.ends_with(".internal")
                    });
                    if !allowed {
                        return Err(Error::new(Stage::Headers, Failure::Redirect).into());
                    }
                }
                // 跳转先归还当前主机额度，下一跳按目标来源重新决定认证头。
                drop(response);
                drop(permit);
                url = next;
                continue;
            }
            let status = response.status().as_u16();
            if !matches!(status, 200 | 206 | 416) {
                let retry_after = protocol::retry_delay(response.headers())?;
                if matches!(status, 429 | 503) {
                    self.limiter.http_status(status);
                    if let Some(wait) = retry_after {
                        permit.backoff(wait);
                    }
                }
                return Err(RequestFailure {
                    error: Error::new(
                        Stage::Headers,
                        policy.map_or(Failure::HttpStatus(status), |p| {
                            p.failure(status, &url, response.headers(), authenticated)
                        }),
                    ),
                    retry_after,
                });
            }
            if spec.class == RequestClass::Data {
                self.limiter.record_ttfb(ttfb);
            }
            return Ok(OpenResponse {
                authorization: if url.origin() == authenticated_origin {
                    authorization
                } else {
                    None
                },
                response,
                permit,
            });
        }
        Err(Error::new(Stage::Headers, Failure::Redirect).into())
    }
}

impl OpenResponse {
    /// 不聚合响应体；StreamReader 仅保留当前网络片段，调用者使用固定容量缓冲逐次读取。
    pub fn into_body(self) -> Body {
        let stream = self
            .response
            .bytes_stream()
            .map_err(|_| io::Error::other("响应体读取失败"));
        Body {
            reader: Box::pin(StreamReader::new(stream)),
            permit: self.permit,
        }
    }
}
impl Body {
    /// 超时只围绕实际读取，未调用 read 时的消费端／磁盘等待不触发网络超时。
    pub async fn read(
        &mut self,
        bytes: &mut [u8],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::new(Stage::Body, Failure::Cancelled)),
            result = tokio::time::timeout(timeout, self.reader.read(bytes)) => match result {
                Err(_) => Err(Error::new(Stage::Body, Failure::Timeout)),
                Ok(Err(_)) => Err(Error::new(Stage::Body, Failure::Network)),
                Ok(Ok(length)) => Ok(length),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_cookie_scope_matches_official_subdomains_only() {
        let initial = Url::parse("https://dl-pc-zb.pds.quark.cn/a").unwrap();
        assert!(same_cookie_scope(
            &initial,
            &Url::parse("https://dl-pc-sh.pds.quark.cn/b").unwrap()
        ));
        assert!(!same_cookie_scope(
            &initial,
            &Url::parse("https://evil.example.com/b").unwrap()
        ));
        assert!(!same_cookie_scope(
            &initial,
            &Url::parse("http://dl-pc-sh.pds.quark.cn/b").unwrap()
        ));
        assert!(!same_cookie_scope(
            &initial,
            &Url::parse("https://dl.uc.cn/b").unwrap()
        ));
    }
}
