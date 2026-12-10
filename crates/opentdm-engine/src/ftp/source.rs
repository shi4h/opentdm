//! FTP 可信来源：真实探测的大小、版本与续传能力；只持有脱敏地址，账号口令仅在内存。
use super::{
    parse,
    plan::{identity, initial_layout, FtpPlan},
    redacted_locator,
    session::{self, Facts},
    Credentials, Location,
};
use crate::http::{limit::RequestLimiter, ByteRange, CancellationToken, Result};

#[derive(Clone)]
pub struct Source {
    location: Location,
    locator: String,
    facts: Facts,
    pool: RequestLimiter,
}
impl std::fmt::Debug for Source {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Source")
            .field("size", &self.facts.size)
            .field("resumable", &self.facts.resumable)
            .finish()
    }
}

/// 是否按 FTP 处理；只看协议头，不做联网。
pub fn is_ftp(raw: &str) -> bool {
    let lower = raw.trim_start().to_ascii_lowercase();
    ["ftp://", "ftpes://", "ftps://"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

impl Source {
    /// 新提交：地址可含账号口令，联网探测后只保留脱敏地址。
    pub async fn probe(pool: &RequestLimiter, raw: &str, cancel: &CancellationToken) -> Result<Self> {
        let location = parse(raw)?;
        let locator = redacted_locator(raw)?;
        let facts = session::probe(pool, &location, cancel).await?;
        Ok(Self { location, locator, facts, pool: pool.clone() })
    }
    /// 已登记任务：脱敏地址加任务单独保存的账号口令。
    pub async fn probe_registered(
        pool: &RequestLimiter,
        locator: &str,
        login: Option<(String, String)>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let mut location = parse(locator)?;
        location.credentials = login.map(|(user, secret)| Credentials { user, secret });
        let facts = session::probe(pool, &location, cancel).await?;
        Ok(Self { location, locator: locator.to_owned(), facts, pool: pool.clone() })
    }
    /// 需要单独入库保存的账号口令；匿名来源为 None。
    pub fn login(&self) -> Option<(String, String)> {
        self.location
            .credentials
            .as_ref()
            .map(|found| (found.user.clone(), found.secret.clone()))
    }
    pub fn locator(&self) -> &str {
        &self.locator
    }
    pub fn size(&self) -> u64 {
        self.facts.size
    }
    pub fn can_resume(&self) -> bool {
        self.facts.resumable
    }
    /// 取远端路径最后一段，应用层仍须做目标系统的文件名核验。
    pub fn suggested_filename(&self) -> &str {
        self.location.path.rsplit('/').next().unwrap_or("download")
    }
    pub fn identity_digest(&self) -> [u8; 32] {
        identity(&self.locator, &self.facts)
    }
    pub fn ranges(&self) -> Vec<ByteRange> {
        initial_layout(&self.facts)
    }
    pub fn plan(
        &self,
        connections: u8,
        layout: Vec<ByteRange>,
    ) -> Result<FtpPlan> {
        FtpPlan::new(
            self.location.clone(),
            self.locator.clone(),
            self.facts.clone(),
            connections,
            layout,
            self.pool.clone(),
        )
    }
}
