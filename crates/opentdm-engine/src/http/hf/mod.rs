//! 固定模型文件的元数据与每轮签名刷新。网络走普通下载的传输器及全局配额。
mod identity;
use super::{request::OpenResponse, *};
pub use identity::verify_publish_digest;
pub(super) use identity::{parse, Identity};
use identity::{DigestKind, FileKey, HUB};
use reqwest::{
    header::{HeaderMap, HeaderValue},
    Url,
};
use serde::Deserialize;
use std::{
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// 读取当前数据空间的凭据。读取失败与未配置必须可区分；调用方无需暴露底层错误。
pub type HfTokenReader = Arc<
    dyn Fn() -> futures_util::future::BoxFuture<'static, std::result::Result<Option<String>, ()>>
        + Send
        + Sync,
>;
#[derive(Clone)]
pub(super) struct Hub {
    origin: Url,
    token: Option<HfTokenReader>,
}
impl Default for Hub {
    /// 生产信任根固定；没有注入凭据读取器时只访问公开资源。
    fn default() -> Self {
        Self {
            origin: Url::parse(HUB).unwrap(),
            token: None,
        }
    }
}
pub(super) enum Purpose<'a> {
    Metadata,
    File(&'a Identity),
}
pub(super) struct Policy<'a> {
    pub hub: &'a Hub,
    pub purpose: Purpose<'a>,
}
impl Policy<'_> {
    /// 每跳按 origin 判定令牌接收方，不允许模型元数据脱离信任域。
    pub fn trusted(&self, url: &Url) -> bool {
        url.origin() == self.hub.origin.origin()
    }
    /// 只为当前可信请求临时构造敏感头；等待凭据时可随任务取消。
    pub async fn authorization(&self, cancel: &CancellationToken) -> Result<Option<HeaderValue>> {
        let Some(read) = &self.hub.token else {
            return Ok(None);
        };
        let token = tokio::select! {
            biased;
            _=cancel.cancelled()=>return Err(Error::new(Stage::Quota,Failure::Cancelled)),
            value=read()=>value.map_err(|_|Error::new(Stage::Input,Failure::CredentialUnavailable))?
        };
        token
            .map(|value| {
                let mut header = HeaderValue::from_str(&format!("Bearer {value}"))
                    .map_err(|_| Error::new(Stage::Input, Failure::CredentialUnavailable))?;
                header.set_sensitive(true);
                Ok(header)
            })
            .transpose()
    }
    /// 权限错误只保留固定类别；只有数据域的明确过期签名允许触发协调刷新。
    pub fn failure(
        &self,
        status: u16,
        url: &Url,
        headers: &HeaderMap,
        authenticated: bool,
    ) -> Failure {
        let hub = self.trusted(url);
        match status {
            401 if hub && authenticated => Failure::InvalidToken,
            401 if hub => Failure::TokenRequired,
            403 if hub
                && headers
                    .get("x-error-code")
                    .is_some_and(|v| v == "GatedRepo") =>
            {
                Failure::GatedRepo
            }
            403 if hub => Failure::Forbidden,
            403 if expired(url) => Failure::AddressExpired,
            401 | 403 => Failure::DataDenied,
            404 => Failure::HfNotFound,
            _ => Failure::HttpStatus(status),
        }
    }
}
/// 只认可明确的正数 Unix 秒数，未知格式和普通拒绝不消耗刷新次数。
fn expired(url: &Url) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut expires = url.query_pairs().filter(|(key, _)| key == "Expires");
    expires
        .next()
        .and_then(|(_, v)| v.parse::<u64>().ok())
        .is_some_and(|v| v > 0 && v <= now)
        && expires.next().is_none()
}
#[derive(Deserialize)]
struct Model {
    sha: String,
    siblings: Vec<Sibling>,
}
#[derive(Deserialize)]
struct Sibling {
    rfilename: String,
    size: Option<u64>,
    #[serde(rename = "blobId")]
    blob: Option<String>,
    lfs: Option<Lfs>,
}
#[derive(Deserialize)]
struct Lfs {
    sha256: String,
    size: u64,
}
impl Hub {
    /// 访问指定模型版本元数据；固定总时限也覆盖慢速小片段响应。
    async fn resolve(
        &self,
        transport: &Transport,
        file: &FileKey,
        revision: &str,
        cancel: &CancellationToken,
    ) -> Result<Identity> {
        let url = file.endpoint(&self.origin, revision, true);
        let spec = RequestSpec {
            quota_wait: None,
            url,
            authorization: None,
            range: None,
            validator: None,
            class: RequestClass::Control,
        };
        let policy = Policy {
            hub: self,
            purpose: Purpose::Metadata,
        };
        let receive = async {
            let opened = transport
                .send_with_policy(spec, cancel, Some(&policy))
                .await
                .map_err(|e| e.error)?;
            if opened.response.status() != 200 {
                return Err(metadata_error());
            }
            protocol::identity_encoding(opened.response.headers())?;
            let mut body = opened.into_body();
            let mut data = Vec::new();
            let mut buf = [0; 8192];
            loop {
                let count = body.read(&mut buf, transport.timeout, cancel).await?;
                if count == 0 {
                    break;
                }
                // 仓库清单可能很大，超界时停止读取并释放控制请求名额。
                if data.len() + count > 4 * 1024 * 1024 {
                    return Err(metadata_error());
                }
                data.extend_from_slice(&buf[..count]);
            }
            file_identity(&data, file, revision)
        };
        tokio::time::timeout(transport.timeout, receive)
            .await
            .map_err(|_| Error::new(Stage::Headers, Failure::Timeout))?
    }
}
/// 只接受唯一匹配的模型文件，固定提交不随分支移动，摘要类型取自模型元数据。
fn file_identity(data: &[u8], file: &FileKey, revision: &str) -> Result<Identity> {
    let model: Model = serde_json::from_slice(data).map_err(|_| metadata_error())?;
    let mut matches = model
        .siblings
        .into_iter()
        .filter(|s| s.rfilename == file.path);
    let item = matches
        .next()
        .ok_or_else(|| Error::new(Stage::Headers, Failure::HfNotFound))?;
    if matches.next().is_some() {
        return Err(metadata_error());
    }
    // 模型 API 的 LFS 摘要才代表原文件字节；Git blob 只作身份。
    let (kind, oid, size) = match item.lfs {
        Some(lfs) => (DigestKind::LfsSha256, lfs.sha256, lfs.size),
        None => (
            DigestKind::GitBlob,
            item.blob.ok_or_else(metadata_error)?,
            item.size.ok_or_else(metadata_error)?,
        ),
    };
    let identity = Identity {
        file: file.clone(),
        commit: model.sha,
        kind,
        oid,
        size,
    };
    identity.validate().map_err(|_| metadata_error())?;
    if identity::hex(revision, 40) && revision != identity.commit {
        return Err(Error::new(Stage::Headers, Failure::SourceChanged));
    }
    Ok(identity)
}
/// 元数据超界或字段无效不回显服务端 JSON。
fn metadata_error() -> Error {
    Error::new(Stage::Headers, Failure::InvalidMetadata)
}
pub(super) struct Session {
    pub identity: Identity,
    generation: AtomicU8,
    refresh: tokio::sync::Mutex<Option<Error>>,
}
impl Session {
    /// 调度独享刷新预算，所有区间共享同一代次和最终失败。
    fn new(identity: Identity) -> Self {
        Self {
            identity,
            generation: AtomicU8::new(0),
            refresh: Default::default(),
        }
    }
    /// 过期时只有首个等待者核对固定提交；普通区间无须持有网络锁。
    async fn refresh(
        &self,
        engine: &HttpEngine,
        previous: u8,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut failure = tokio::select! {
            biased;
            _=cancel.cancelled()=>return Err(Error::new(Stage::Headers,Failure::Cancelled)),
            lock=self.refresh.lock()=>lock
        };
        if let Some(err) = failure.as_ref() {
            return Err(err.clone());
        }
        if self.generation.load(Ordering::Acquire) != previous {
            return Ok(());
        }
        if previous >= 3 {
            return Err(Error::new(Stage::Headers, Failure::AddressExpired));
        }
        // 失败结果留给同代等待者，防止权限被撤销后并发触发大量身份请求。
        match engine.revalidate(&self.identity, cancel).await {
            Ok(()) => {
                self.generation.store(previous + 1, Ordering::Release);
                Ok(())
            }
            Err(err) => {
                if err.failure != Failure::Cancelled {
                    *failure = Some(err.clone());
                }
                Err(err)
            }
        }
    }
    /// 每个实际 Range 都到固定提交取得匹配的地址，刷新后仅重发一次原 Range。
    pub(super) async fn send(
        &self,
        engine: &HttpEngine,
        spec: RequestSpec,
        cancel: &CancellationToken,
    ) -> std::result::Result<OpenResponse, RequestFailure> {
        if let Some(err) = self.refresh.try_lock().ok().and_then(|state| state.clone()) {
            return Err(err.into());
        }
        let generation = self.generation.load(Ordering::Acquire);
        let response = self.follow(engine, spec.clone(), generation, cancel).await;
        if !response
            .as_ref()
            .is_err_and(|f| f.error.failure == Failure::AddressExpired)
        {
            return response;
        }
        // 重发只使用完成核验后的代次；第二次过期直接交给用户。
        self.refresh(engine, generation, cancel).await?;
        self.follow(
            engine,
            spec,
            self.generation.load(Ordering::Acquire),
            cancel,
        )
        .await
    }
    /// 每次跳转从固定提交开始，为已刷新的请求添加一次性查询值，避免命中旧签名缓存。
    async fn follow(
        &self,
        engine: &HttpEngine,
        mut spec: RequestSpec,
        generation: u8,
        cancel: &CancellationToken,
    ) -> std::result::Result<OpenResponse, RequestFailure> {
        spec.url = self
            .identity
            .file
            .endpoint(&engine.hub.origin, &self.identity.commit, false);
        if generation > 0 {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            spec.url
                .query_pairs_mut()
                .append_pair("opentdm_refresh", &format!("{generation}-{nonce}"));
        }
        let policy = Policy {
            hub: &engine.hub,
            purpose: Purpose::File(&self.identity),
        };
        engine
            .transport
            .send_with_policy(spec, cancel, Some(&policy))
            .await
    }
}
impl HttpEngine {
    /// 仅供跨 crate 回环集成测试，端口以外的目标信息固定，产品没有运行时覆盖入口。
    #[cfg(any(test, feature = "loopback-test"))]
    pub fn with_loopback_hub(mut self, port: u16) -> Self {
        self.hub.origin = Url::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        self
    }
    /// 由应用提供受保护凭据读取器；普通 HTTP 探测与恢复永远不会调用它。
    pub fn with_hf_tokens(mut self, read: HfTokenReader) -> Self {
        self.hub.token = Some(read);
        self
    }
    /// 新提交按官方域名识别模型单文件；其他主机沿用普通下载。
    pub async fn probe_submission(&self, raw: &str, cancel: &CancellationToken) -> Result<Source> {
        let url = parse_url(raw)?;
        let Some((file, revision)) = parse(raw, &url)? else {
            return self.probe(raw, cancel).await;
        };
        let identity = self
            .hub
            .resolve(&self.transport, &file, &revision, cancel)
            .await?;
        self.probe_hf(identity, cancel).await
    }
    /// 已登记的模型只按固定提交恢复；原有普通 URL 维持登记时的来源类型。
    pub async fn probe_registered(
        &self,
        locator: &str,
        cancel: &CancellationToken,
    ) -> Result<Source> {
        let Some(identity) = Identity::restore(locator)? else {
            return self.probe(locator, cancel).await;
        };
        self.revalidate(&identity, cancel).await?;
        self.probe_hf(identity, cancel).await
    }
    /// 断点与刷新共用同一核验，任一稳定身份字段变化都阻止复用旧字节。
    async fn revalidate(&self, id: &Identity, cancel: &CancellationToken) -> Result<()> {
        let found = self
            .hub
            .resolve(&self.transport, &id.file, &id.commit, cancel)
            .await?;
        if found != *id {
            return Err(Error::new(Stage::Headers, Failure::SourceChanged));
        }
        Ok(())
    }
    /// 探测终端范围能力，用模型路径提供文件名，内存来源只保存固定入口。
    async fn probe_hf(&self, id: Identity, cancel: &CancellationToken) -> Result<Source> {
        let endpoint = id.file.endpoint(&self.hub.origin, &id.commit, false);
        let session = Arc::new(Session::new(id));
        let mut source = self
            .probe_with(endpoint.clone(), Some(&session), cancel)
            .await?;
        if source.size != session.identity.size {
            return Err(Error::new(Stage::Headers, Failure::SourceChanged));
        }
        source.filename = session
            .identity
            .file
            .path
            .rsplit('/')
            .next()
            .unwrap()
            .to_owned();
        source.url = endpoint;
        source.authorization = None;
        source.hf = Some(session);
        Ok(source)
    }
}
