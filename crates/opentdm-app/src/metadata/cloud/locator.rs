use super::*;
use reqwest::Url;
use serde::{Deserialize, Serialize};
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Locator {
    pub(super) share: String,
    pub(super) code: String,
    pub(super) parent: String,
    pub(super) fid: String,
}
impl Locator {
    pub(super) fn parse(provider: Provider, raw: &str) -> Outcome<Self> {
        serde_json::from_str(
            raw.strip_prefix(&format!("cloud-v1:{}:", provider.name()))
                .ok_or(CloudError::Changed)?,
        )
        .map_err(|_| CloudError::Changed)
    }
    pub(super) fn encode(&self, provider: Provider) -> Outcome<String> {
        Ok(format!(
            "cloud-v1:{}:{}",
            provider.name(),
            serde_json::to_string(self).map_err(|_| CloudError::Changed)?
        ))
    }
}
fn word(s: &str) -> String {
    s.chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect()
}
pub(super) fn root(provider: Provider, text: &str, code: &str) -> Outcome<String> {
    let mut loc = Locator {
        share: String::new(),
        code: String::new(),
        parent: "0".into(),
        fid: "0".into(),
    };
    if text.trim().is_empty() {
        return loc.encode(provider);
    }
    if text.len() > 16384 {
        return Err(Error::InvalidInput.into());
    }
    let prefixes: &[&str] = match provider {
        Provider::Quark => &["https://pan.quark.cn/s/"],
        Provider::Uc => &["https://drive.uc.cn/s/"],
        Provider::Aliyun => &[
            "https://www.alipan.com/s/",
            "https://www.aliyundrive.com/s/",
            "https://alipan.com/s/",
            "https://aliyundrive.com/s/",
        ],
        Provider::Xunlei => &["https://pan.xunlei.com/s/"],
    };
    let (prefix, rest) = prefixes
        .iter()
        .find_map(|prefix| text.split_once(prefix).map(|(_, rest)| (*prefix, rest)))
        .ok_or(Error::InvalidInput)?;
    loc.share = word(rest);
    let query = rest.split_whitespace().next().unwrap_or_default();
    let from_url = Url::parse(&format!("{prefix}{query}"))
        .ok()
        .and_then(|url| {
            url.query_pairs().find_map(|(k, v)| {
                matches!(
                    k.to_ascii_lowercase().as_str(),
                    "pwd" | "passcode" | "pass_code"
                )
                .then(|| word(&v))
                .filter(|s| !s.is_empty())
            })
        });
    loc.code = if !code.trim().is_empty() {
        code.trim().into()
    } else {
        from_url
            .or_else(|| {
                ["提取码", "访问码", "密码"].iter().find_map(|key| {
                    text.match_indices(key).find_map(|(index, _)| {
                        let tail = &text[index + key.len()..];
                        let extracted = word(tail.trim_start_matches(|c: char| {
                            c.is_whitespace() || matches!(c, ':' | '：' | '=')
                        }));
                        (!extracted.is_empty()).then_some(extracted)
                    })
                })
            })
            .unwrap_or_default()
    };
    if !valid_id(&loc.share) || loc.code.len() > 32 || word(&loc.code) != loc.code {
        return Err(Error::InvalidInput.into());
    }
    loc.encode(provider)
}
