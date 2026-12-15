//! 目录返回的原文件签名可供首次下载使用。取链前仍要通过当前会话复核文件。
use super::*;
use reqwest::Url;
use serde_json::Value;
use std::time::Instant;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

#[derive(Clone)]
pub(super) struct Signed {
    pub url: String,
    until: Instant,
}
impl Signed {
    pub fn parse(raw: &str, file: &Value) -> Option<Self> {
        if raw.len() > 8192 {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        let domain = url.domain()?;
        let host = domain.trim_end_matches('.').to_ascii_lowercase();
        if url.scheme() != "https"
            || host == "localhost"
            || host.ends_with(".localhost")
            || host.ends_with(".local")
            || host.ends_with(".internal")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let mut expiry = now + 315;
        for stamp in [
            &file["expiration"],
            &file["expires_at"],
            &file["expire_time"],
            &file["link"]["expire"],
        ] {
            if stamp.is_null() || stamp == "" {
                continue;
            }
            let value = personal::text(stamp).ok()?;
            let seconds = value
                .parse::<i64>()
                .ok()
                .or_else(|| {
                    OffsetDateTime::parse(&value, &Rfc3339)
                        .ok()
                        .or_else(|| {
                            let (date, clock) = value.split_once(' ')?;
                            OffsetDateTime::parse(&format!("{date}T{clock}Z"), &Rfc3339).ok()
                        })
                        .map(|t| t.unix_timestamp())
                })?;
            expiry = expiry.min(if seconds > 10_000_000_000 {
                seconds / 1000
            } else {
                seconds
            });
        }
        for (key, value) in url.query_pairs() {
            if matches!(
                key.to_ascii_lowercase().as_str(),
                "expires" | "expire" | "x-oss-expires-at"
            ) {
                let parsed: i64 = value.parse().ok()?;
                expiry = expiry.min(if parsed > 10_000_000_000 {
                    parsed / 1000
                } else {
                    parsed
                });
            }
        }
        if expiry <= now + 15 {
            return None;
        }
        Some(Self {
            url: raw.to_owned(),
            until: Instant::now() + Duration::from_secs((expiry - now - 15) as u64),
        })
    }
}

#[derive(Default)]
pub(super) struct Hints(std::sync::Mutex<HashMap<[u8; 32], Signed>>);
impl Hints {
    fn key(token: &[u8], locator: &str, version: [u8; 32], size: u64) -> [u8; 32] {
        Sha256::new()
            .chain_update(Sha256::digest(token))
            .chain_update(locator)
            .chain_update(version)
            .chain_update(size.to_le_bytes())
            .finalize()
            .into()
    }
    pub fn remember(&self, token: &[u8], item: &CloudItem, link: Option<Signed>) {
        let (Some(version), Some(link)) = (item.version, link) else {
            return;
        };
        if item.folder {
            return;
        }
        let Ok(mut entries) = self.0.lock() else {
            return;
        };
        if entries.len() >= 2048 {
            entries.retain(|_, hint| hint.until > Instant::now());
        }
        if entries.len() < 2048 {
            entries.insert(Self::key(token, &item.locator, version, item.bytes), link);
        }
    }
    pub fn lookup(
        &self,
        token: &[u8],
        locator: &str,
        version: Option<[u8; 32]>,
        size: u64,
        consume: bool,
    ) -> Option<String> {
        let key = Self::key(token, locator, version?, size);
        let mut entries = self.0.lock().ok()?;
        let hint = if consume {
            entries.remove(&key)
        } else {
            entries.get(&key).cloned()
        }?;
        (hint.until > Instant::now()).then_some(hint.url)
    }
}
