//! 网盘链接只在本轮传输中存在。适配器每次取链都须重新核实账号、文件和版本。
use super::{
    request::{OpenResponse, RequestFailure, RequestSpec},
    *,
};
use futures_util::future::BoxFuture;
use std::sync::Arc;

pub struct CloudLink {
    pub url: String,
    pub referer: &'static str,
    pub user_agent: Option<&'static str>,
    pub cookie: Option<String>,
    pub version: [u8; 32],
    pub size: u64,
}
pub type CloudResolver =
    Arc<dyn Fn() -> BoxFuture<'static, std::result::Result<CloudLink, Failure>> + Send + Sync>;

pub(super) struct Session {
    pub version: [u8; 32],
    size: u64,
    gate: RefreshGate,
    resolve: CloudResolver,
    link: tokio::sync::RwLock<CloudLink>,
}

impl HttpEngine {
    pub async fn probe_cloud(
        &self,
        resolve: CloudResolver,
        version: [u8; 32],
        size: u64,
        cancel: &CancellationToken,
    ) -> Result<Source> {
        let link = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::new(Stage::Input, Failure::Cancelled)),
            result = resolve() => result.map_err(|f| Error::new(Stage::Input,f))?,
        };
        if version != link.version || size != link.size {
            return Err(Error::new(Stage::Input, Failure::SourceChanged));
        }
        let url = parse_url(&link.url)?;
        let session = Arc::new(Session {
            version,
            size,
            gate: RefreshGate::default(),
            resolve,
            link: tokio::sync::RwLock::new(link),
        });
        let mut source = self.probe_with(url, None, Some(&session), cancel).await?;
        if source.size != size
            || (size > 0
                && (!source.ranges || !matches!(source.validator, Some(Validator::Etag(_)))))
        {
            return Err(Error::new(Stage::Headers, Failure::SourceChanged));
        }
        source.cloud = Some(session);
        Ok(source)
    }
}
impl Session {
    pub async fn send(
        &self,
        engine: &HttpEngine,
        mut spec: RequestSpec,
        cancel: &CancellationToken,
    ) -> std::result::Result<OpenResponse, RequestFailure> {
        loop {
            let current = self.gate.current()?;
            {
                let link = self.link.read().await;
                spec.url = parse_url(&link.url)?;
                if !spec.url.username().is_empty() || spec.url.password().is_some() {
                    return Err(Error::new(Stage::Input, Failure::InvalidInput).into());
                }
                spec.referer = Some(link.referer);
                spec.user_agent = link.user_agent;
                spec.cookie = link
                    .cookie
                    .as_deref()
                    .and_then(|v| reqwest::header::HeaderValue::from_str(v).ok());
            }
            match engine.transport.send(spec.clone(), cancel).await {
                Err(e) if matches!(e.error.failure, Failure::HttpStatus(401 | 403 | 410)) => {
                    self.gate
                        .renew(current, cancel, || async {
                            let next = (self.resolve)()
                                .await
                                .map_err(|f| Error::new(Stage::Headers, f))?;
                            if next.version != self.version || next.size != self.size {
                                return Err(Error::new(Stage::Headers, Failure::SourceChanged));
                            }
                            *self.link.write().await = next;
                            Ok(())
                        })
                        .await?;
                }
                other => return other,
            }
        }
    }
}
