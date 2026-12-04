//! HF 输入按原始路径划分仓库、版本与文件；固定身份可独立于短期传输地址保存。
use super::super::{protocol, Error, Failure, Result, Stage, MAX_BYTES};
use percent_encoding::percent_decode_str;
use reqwest::{header::HeaderMap, Url};
use serde::{Deserialize, Serialize};

pub(super) const HUB: &str = "https://huggingface.co";
const PREFIX: &str = "hf-v1:";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileKey {
    pub repo: String,
    pub path: String,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Identity {
    pub file: FileKey,
    pub commit: String,
    pub oid: String,
    pub kind: DigestKind,
    pub size: u64,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum DigestKind {
    GitBlob,
    LfsSha256,
}

/// 返回固定的输入错误，避免原链接中的查询值流入诊断。
fn invalid() -> Error {
    Error::new(Stage::Input, Failure::InvalidInput)
}
/// 解码后逐段核验，避免目录穿越、反斜杠或控制字符重写请求。
fn safe_path(value: &str) -> bool {
    value
        .split('/')
        .all(|part| !part.is_empty() && part != "." && part != "..")
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
}
/// 百分号必须后接两位十六进制。解码后的斜杠只允许出现在版本段。
fn decode_segment(part: &str, allow_slash: bool) -> Result<String> {
    if part.as_bytes().iter().enumerate().any(|(n, &b)| {
        b == b'%'
            && !part
                .as_bytes()
                .get(n + 1..n + 3)
                .is_some_and(|s| s.iter().all(u8::is_ascii_hexdigit))
    }) {
        return Err(invalid());
    }
    let part = percent_decode_str(part)
        .decode_utf8()
        .map_err(|_| invalid())?;
    if !safe_path(&part) || (!allow_slash && part.contains('/')) {
        return Err(invalid());
    }
    Ok(part.into_owned())
}
/// 必须在 URL 库折叠点段、缺省端口与反斜杠之前检查原输入。
pub(crate) fn parse(raw: &str, url: &Url) -> Result<Option<(FileKey, String)>> {
    if url.host_str() != Some("huggingface.co") {
        return Ok(None);
    }
    let (scheme, rest) = raw.split_once("://").ok_or_else(invalid)?;
    let (host, tail) = rest.split_once('/').ok_or_else(invalid)?;
    if !host.eq_ignore_ascii_case("huggingface.co")
        || !scheme.eq_ignore_ascii_case("https")
        || raw.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    // 查询仅接受公开下载开关，拒绝在链接内提交凭据。
    let mut query = url.query_pairs();
    if query.next().is_some_and(|(key, value)| {
        key != "download" || !matches!(value.as_ref(), "true" | "false") || query.next().is_some()
    }) {
        return Err(invalid());
    }
    let parts: Vec<_> = tail
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .split('/')
        .collect();
    let mut markers = [1, 2]
        .into_iter()
        .filter(|&i| parts.len() >= i + 3 && matches!(parts[i], "blob" | "resolve"));
    let mark = markers.next().ok_or_else(invalid)?;
    if markers.next().is_some() {
        return Err(invalid());
    }
    // 只有版本段允许编码斜杠，模型名和文件名均维持原段边界。
    let decoded = parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| decode_segment(part, i == mark + 1))
        .collect::<Result<Vec<_>>>()?;
    let file = FileKey {
        repo: decoded[..mark].join("/"),
        path: decoded[mark + 2..].join("/"),
    };
    file.validate()?;
    Ok(Some((file, decoded[mark + 1].clone())))
}
impl FileKey {
    /// 已存定位也要核验仓库与文件边界，只允许模型的单个明确路径。
    fn validate(&self) -> Result<()> {
        if !safe_path(&self.repo)
            || !safe_path(&self.path)
            || self.repo.split('/').count() > 2
            || matches!(self.repo.split('/').next(), Some("datasets" | "spaces"))
        {
            return Err(invalid());
        }
        Ok(())
    }
    /// 使用 URL 路径段编码，以单段传递含斜杠的版本或固定提交。
    pub(super) fn endpoint(&self, hub: &Url, revision: &str, metadata: bool) -> Url {
        let mut url = hub.clone();
        let mut path = url.path_segments_mut().expect("固定 HTTP 来源");
        path.pop_if_empty();
        if metadata {
            path.extend(["api", "models"]);
        }
        path.extend(self.repo.split('/'));
        path.push(if metadata { "revision" } else { "resolve" })
            .push(revision);
        if !metadata {
            path.extend(self.path.split('/'));
        }
        drop(path);
        url.set_query(Some(if metadata {
            "blobs=true"
        } else {
            "download=true"
        }));
        url
    }
}
/// 哈希采用确切位数和小写十六进制，排除不明标识或任意签名字段。
pub(super) fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
impl Identity {
    /// 入库及回读均验证类型、长度和数值，保证模型接口能唯一标识该文件。
    pub(super) fn validate(&self) -> Result<()> {
        self.file.validate()?;
        let len = match self.kind {
            DigestKind::GitBlob => 40,
            DigestKind::LfsSha256 => 64,
        };
        if !hex(&self.commit, 40) || !hex(&self.oid, len) || self.size > MAX_BYTES {
            return Err(invalid());
        }
        Ok(())
    }
    /// 持久化值只含固定仓库文件身份；旧版普通 HTTP 定位继续按原流程读取。
    pub(crate) fn locator(&self) -> String {
        format!(
            "{PREFIX}{}",
            serde_json::to_string(self).expect("固定身份可序列化")
        )
    }
    /// 读库时识别版本标签；损坏记录必须停止，不能重新跟随原始分支。
    pub(crate) fn restore(locator: &str) -> Result<Option<Self>> {
        let Some(json) = locator.strip_prefix(PREFIX) else {
            return Ok(None);
        };
        let identity: Self = serde_json::from_str(json).map_err(|_| invalid())?;
        identity.validate()?;
        Ok(Some(identity))
    }
    /// 来源头只与模型 API 的固定身份比对，CDN 自身的 ETag 由普通范围协议验证。
    pub(crate) fn check_headers(&self, headers: &HeaderMap) -> Result<()> {
        let oid = protocol::single(headers, "x-linked-etag")?;
        if protocol::single(headers, "x-repo-commit")?.is_some_and(|s| s != self.commit)
            || oid.is_some_and(|s| {
                s.strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(s)
                    != self.oid
            })
            || protocol::single(headers, "x-linked-size")?
                .is_some_and(|s| s.parse::<u64>().ok() != Some(self.size))
        {
            return Err(Error::new(Stage::Headers, Failure::SourceChanged));
        }
        Ok(())
    }
}
/// 发布时仅比较模型 API 声明的 LFS 原文件摘要；普通 HTTP 和 Git blob 使用已有发布证据。
pub fn verify_publish_digest(locator: &str, actual: &[u8; 32]) -> Result<()> {
    if let Some(identity) =
        Identity::restore(locator)?.filter(|id| id.kind == DigestKind::LfsSha256)
    {
        use std::fmt::Write;
        let mut value = String::with_capacity(64);
        for byte in actual {
            write!(value, "{byte:02x}").expect("字符串写入");
        }
        if value != identity.oid {
            return Err(Error::new(Stage::Consumer, Failure::HashMismatch));
        }
    }
    Ok(())
}
