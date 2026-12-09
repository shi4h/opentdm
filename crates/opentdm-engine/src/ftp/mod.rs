//! FTP／FTPS 来源：地址解析、凭据剥离与固定类别错误；传输实现位于后续子模块。
use crate::http::{Error, Failure, Result, Stage};
use percent_encoding::percent_decode_str;
use reqwest::Url;

pub const DEFAULT_PORT: u16 = 21;
pub mod session;
pub mod plan;
pub mod source;
pub mod stream;
pub use source::Source;
pub const IMPLICIT_PORT: u16 = 990;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    None,
    Explicit,
    Implicit,
}

/// 账号口令只存在于内存中的解析结果里，Debug 与 locator 都不包含它们。
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub user: String,
    pub secret: String,
}
impl std::fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Credentials").finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Location {
    pub security: Security,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub credentials: Option<Credentials>,
}
impl std::fmt::Debug for Location {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Location")
            .field("security", &self.security)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

fn invalid() -> Error {
    Error::new(Stage::Input, Failure::InvalidInput)
}
fn decode(value: &str) -> Result<String> {
    let text = percent_decode_str(value)
        .decode_utf8()
        .map_err(|_| invalid())?
        .into_owned();
    if text.contains(['\r', '\n', '\0']) {
        return Err(invalid());
    }
    Ok(text)
}

/// 只识别 ftp、ftpes（显式 TLS）与 ftps（隐式 TLS）；其他协议和非法输入统一为 InvalidInput，错误不回显原地址。
pub fn parse(raw: &str) -> Result<Location> {
    let raw = raw.trim();
    if raw.len() > 8192 {
        return Err(invalid());
    }
    let url = Url::parse(raw).map_err(|_| invalid())?;
    let security = match url.scheme() {
        "ftp" => Security::None,
        "ftpes" => Security::Explicit,
        "ftps" => Security::Implicit,
        _ => return Err(invalid()),
    };
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or_else(invalid)?;
    let port = url.port().unwrap_or(if security == Security::Implicit {
        IMPLICIT_PORT
    } else {
        DEFAULT_PORT
    });
    let path = decode(url.path())?;
    if path.len() <= 1 || path.ends_with('/') {
        return Err(invalid());
    }
    let user = url.username();
    let secret = url.password();
    let credentials = if user.is_empty() && secret.is_none() {
        None
    } else {
        Some(Credentials {
            user: decode(user)?,
            secret: decode(secret.unwrap_or(""))?,
        })
    };
    Ok(Location {
        security,
        host: host.to_owned(),
        port,
        path,
        credentials,
    })
}

/// 入库用的稳定地址：保留协议、主机、端口与路径，永不含账号口令。
pub fn redacted_locator(raw: &str) -> Result<String> {
    parse(raw)?;
    let mut url = Url::parse(raw.trim()).map_err(|_| invalid())?;
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod server_tests;
