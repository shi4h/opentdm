//! 网盘账号与转存。适配器在 SQLite 线程外运行，桌面只获得脱敏投影。
mod accounts;
mod aliyun;
mod browser;
mod links;
mod locator;
mod personal;
mod quark;
mod xunlei;
pub(crate) use browser::Binding;
pub use browser::{BrowseRequest, CloudItem, Listing, Selection, Submitted};
use locator::Locator;
use opentdm_engine::http::CloudLink;
mod copies;
mod panel;
#[cfg(test)]
mod provider_tests;
#[cfg(test)]
mod tests;

async fn send_request(request: reqwest::RequestBuilder) -> Outcome<reqwest::Response> {
    #[cfg(test)]
    if provider_tests::active() {
        return provider_tests::respond(request);
    }
    request.send().await.map_err(|_| CloudError::Retry)
}

use super::{credentials::vault::Vault, types::*, MetadataClient};
use futures_util::future::BoxFuture;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::Mutex;

pub use accounts::Grant;
pub use copies::{CopyIntent, CopyReceipt, Lookup, Route, Strategy};
pub use panel::{AccountView, Action, CopyView, Panel};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Quark,
    Uc,
    Aliyun,
    Xunlei,
}
impl Provider {
    fn parse(name: &str) -> Option<Self> {
        [Self::Quark, Self::Uc, Self::Aliyun, Self::Xunlei]
            .into_iter()
            .find(|provider| provider.name() == name)
    }
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Quark => "quark",
            Self::Uc => "uc",
            Self::Aliyun => "aliyun",
            Self::Xunlei => "xunlei",
        }
    }

    fn account(self, uid: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(self.name());
        hash.update([0]);
        hash.update(uid);
        format!("{:x}", hash.finalize())
    }
}

/// 由官方授权流程返回，服务端用户 ID 与昵称分离。原始凭据只在应用与适配器之间传递。
pub struct Login {
    pub uid: String,
    pub name: String,
    pub credential: Vec<u8>,
}

/// 由适配器按当前登录的实际访问权限返回稳定版本与直链能力。
pub struct Access {
    pub version: [u8; 32],
    pub bytes: u64,
    pub direct: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CloudError {
    Unavailable,
    Configuration,
    LoginRequired,
    Permission,
    Changed,
    DirectOnly,
    Consent,
    Space,
    Retry,
    Review,
    Storage(Error),
}
impl From<Error> for CloudError {
    fn from(error: Error) -> Self {
        Self::Storage(error)
    }
}
pub type Outcome<T> = std::result::Result<T, CloudError>;
pub type Remote<'a, T> = BoxFuture<'a, Outcome<T>>;

/// 每个适配器绑定一种服务。远端写入必须带意图 ID，清理须由服务端核对回执条件。
pub trait Drive: Send + Sync {
    fn provider(&self) -> Provider;
    fn login(&self) -> Remote<'_, Login>;
    fn list<'a>(&'a self, _token: &'a [u8], _folder: &'a str) -> Remote<'a, Vec<CloudItem>> {
        Box::pin(async { Err(CloudError::Unavailable) })
    }
    fn link<'a>(
        &'a self,
        _token: &'a [u8],
        _locator: &'a str,
        _route: &'a Route,
    ) -> Remote<'a, CloudLink> {
        Box::pin(async { Err(CloudError::Unavailable) })
    }
    fn renew<'a>(&'a self, credential: &'a [u8]) -> Remote<'a, Login>;
    fn access<'a>(&'a self, credential: &'a [u8], locator: &'a str) -> Remote<'a, Access>;
    /// 仅在转存获授权后查容量，直链和只读核验无需访问配额接口。
    fn free_space<'a>(&'a self, token: &'a [u8]) -> Remote<'a, u64>;
    fn create<'a>(
        &'a self,
        credential: &'a [u8],
        locator: &'a str,
        intent: &'a CopyIntent,
    ) -> Remote<'a, CopyReceipt>;
    fn lookup<'a>(
        &'a self,
        credential: &'a [u8],
        intent: &'a CopyIntent,
        object: Option<&'a str>,
    ) -> Remote<'a, Lookup>;
    /// 适配器必须原子匹配对象、目录、版本和创建证明，无法保证时返回 Review。
    fn remove_if_owned<'a>(
        &'a self,
        credential: &'a [u8],
        receipt: &'a CopyReceipt,
    ) -> Remote<'a, ()>;
}

/// 账号管理、换号和清理串行裁决。下载正文独立运行，数据库只执行短事务。
#[derive(Clone)]
pub struct CloudService {
    browser: Arc<Mutex<browser::Browser>>,
    quark: Option<Arc<quark::Quark>>,
    aliyun: Option<Arc<aliyun::Aliyun>>,
    db: MetadataClient,
    drives: HashMap<&'static str, Arc<dyn Drive>>,
    operations: Arc<Mutex<()>>,
}
impl CloudService {
    pub fn new(db: MetadataClient, drives: Vec<Arc<dyn Drive>>) -> Self {
        Self {
            browser: Default::default(),
            quark: None,
            aliyun: None,
            operations: db.cloud_operations.clone(),
            db,
            drives: drives
                .into_iter()
                .map(|d| (d.provider().name(), d))
                .collect(),
        }
    }
    pub(crate) fn desktop(db: MetadataClient) -> Self {
        let quark = Arc::new(quark::Quark::default());
        let aliyun = Arc::new(aliyun::Aliyun::desktop());
        let mut service = Self::new(
            db,
            vec![
                quark.clone(),
                Arc::new(quark::Quark::uc()),
                Arc::new(personal::Personal::new(Provider::Aliyun)),
                Arc::new(personal::Personal::new(Provider::Xunlei)),
            ],
        );
        service.aliyun = Some(aliyun);
        service.quark = Some(quark);
        service
    }
    pub fn enabled(&self) -> bool {
        !self.drives.is_empty()
    }
    fn drive(&self, provider: &str) -> Outcome<&dyn Drive> {
        self.drives
            .get(provider)
            .map(Arc::as_ref)
            .ok_or(CloudError::Unavailable)
    }
    async fn query<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Outcome<T> {
        Ok(self.db.enqueue(move |db, _| f(db))?.resolve().await?)
    }
}

// 每次操作至多续期一次，网络失败与凭据失效分开处理。
async fn remote<T>(call: Remote<'_, T>) -> Outcome<T> {
    tokio::time::timeout(Duration::from_secs(30), call)
        .await
        .map_err(|_| CloudError::Retry)?
}

fn qr_bits(url: &str) -> Outcome<String> {
    let qr = qrcode::QrCode::new(url.as_bytes()).map_err(|_| CloudError::Retry)?;
    let bits: String = qr
        .to_colors()
        .iter()
        .map(|c| if *c == qrcode::Color::Dark { '1' } else { '0' })
        .collect();
    Ok(bits)
}
