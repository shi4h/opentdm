//! 单条 FTP 控制连接的建立、登录与来源探测；所有错误折叠为固定失败类别，不含地址、账号或服务端文本。
use super::{Location, Security};
use crate::http::{limit::{RequestClass, RequestLimiter}, CancellationToken, Error, Failure, Result, Stage};
use std::time::Duration;
use suppaftp::{
    async_native_tls::TlsConnector,
    tokio::{AsyncNativeTlsConnector, AsyncNativeTlsFtpStream},
    types::FileType,
    FtpError,
};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

pub type Client = AsyncNativeTlsFtpStream;

/// 探测得到的远端事实；修改时间字符串只用于来源身份，不展示。
#[derive(Clone)]
pub struct Facts {
    pub size: u64,
    pub modified: Option<String>,
    pub resumable: bool,
}

/// 服务端拒绝按状态码分类：登录类、其余固定为 FtpStatus；传输与 TLS 故障各有独立类别。
pub(super) fn classify(error: &FtpError) -> Failure {
    match error {
        FtpError::ConnectionError(_) => Failure::Network,
        FtpError::SecureError(_) => Failure::TlsFailed,
        FtpError::UnexpectedResponse(response) => match response.status.code() {
            430 | 530 | 532 => Failure::FtpLogin,
            code => Failure::FtpStatus(code as u16),
        },
        FtpError::BadResponse | FtpError::InvalidAddress(_) => Failure::InvalidMetadata,
        FtpError::DataConnectionAlreadyOpen => Failure::RangeBusy,
    }
}
pub(super) fn fail(stage: Stage, error: &FtpError) -> Error {
    Error::new(stage, classify(error))
}

/// 带取消与超时的单步等待；超时归为 Timeout，可由上层重试。
pub(super) async fn step<T>(
    stage: Stage,
    limit: Duration,
    cancel: &CancellationToken,
    work: impl std::future::Future<Output = std::result::Result<T, FtpError>>,
) -> Result<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::new(stage, Failure::Cancelled)),
        result = tokio::time::timeout(limit, work) => match result {
            Err(_) => Err(Error::new(stage, Failure::Timeout)),
            Ok(Err(error)) => Err(fail(stage, &error)),
            Ok(Ok(value)) => Ok(value),
        },
    }
}

/// 连接、按需升级 TLS、登录并切到二进制模式；无账号信息时使用匿名登录。
pub(super) async fn connect(location: &Location, cancel: &CancellationToken) -> Result<Client> {
    let address = (location.host.as_str(), location.port);
    let connector = || AsyncNativeTlsConnector::from(TlsConnector::new());
    let mut client = match location.security {
        Security::Implicit => {
            let tcp = step(
                Stage::Headers,
                CONNECT_TIMEOUT,
                cancel,
                async {
                    tokio::net::TcpStream::connect(address)
                        .await
                        .map_err(FtpError::ConnectionError)
                },
            )
            .await?;
            step(
                Stage::Headers,
                CONNECT_TIMEOUT,
                cancel,
                Client::connect_secure_implicit_with_stream(tcp, connector(), &location.host),
            )
            .await?
        }
        _ => {
            let plain = step(
                Stage::Headers,
                CONNECT_TIMEOUT,
                cancel,
                Client::connect(address),
            )
            .await?;
            if location.security == Security::Explicit {
                step(
                    Stage::Headers,
                    CONNECT_TIMEOUT,
                    cancel,
                    plain.into_secure(connector(), &location.host),
                )
                .await?
            } else {
                plain
            }
        }
    };
    let (user, secret) = match &location.credentials {
        Some(found) => (found.user.as_str(), found.secret.as_str()),
        None => ("anonymous", "anonymous@"),
    };
    step(Stage::Headers, COMMAND_TIMEOUT, cancel, client.login(user, secret)).await?;
    step(
        Stage::Headers,
        COMMAND_TIMEOUT,
        cancel,
        client.transfer_type(FileType::Binary),
    )
    .await?;
    Ok(client)
}

/// 读取大小、修改时间与续传能力；服务端不给 SIZE 无法确定区间，按 SizeUnknown 拒绝。
pub(super) async fn probe(pool: &RequestLimiter, location: &Location, cancel: &CancellationToken) -> Result<Facts> {
    let _permit = pool.acquire(location.host.clone(), RequestClass::Control, cancel).await?;
    let mut client = connect(location, cancel).await?;
    let size = step(
        Stage::Headers,
        COMMAND_TIMEOUT,
        cancel,
        client.size(&location.path),
    )
    .await
    .map_err(|error| match error.failure {
        Failure::FtpStatus(500..=504) => Error::new(Stage::Headers, Failure::SizeUnknown),
        _ => error,
    })? as u64;
    let modified = step(
        Stage::Headers,
        COMMAND_TIMEOUT,
        cancel,
        client.mdtm(&location.path),
    )
    .await
    .ok()
    .map(|time| time.to_string());
    let resumable = match step(Stage::Headers, COMMAND_TIMEOUT, cancel, client.feat()).await {
        Ok(features) => features.keys().any(|name| name.eq_ignore_ascii_case("REST")),
        Err(_) => false,
    };
    let _ = step(Stage::Headers, COMMAND_TIMEOUT, cancel, client.quit()).await;
    if cancel.is_cancelled() { return Err(Error::new(Stage::Headers, Failure::Cancelled)); }
    Ok(Facts {
        size,
        resumable: resumable && modified.is_some(),
        modified,
    })
}
