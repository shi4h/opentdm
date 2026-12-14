//! 单条逻辑区间的 FTP 数据流：REST+RETR 续传，区间末端由本端截止，重试预算与 HTTP 共用。
use super::{
    plan::Reservation,
    session::{self, Client, COMMAND_TIMEOUT},
    Location,
};
use crate::http::limit::{Permit, RequestClass, RequestLimiter};
use crate::http::{retry::RetryState, ByteRange, Failure, Result, Stage, StreamEvent, BUFFER_SIZE};
use futures_util::future::BoxFuture;
use std::{
    sync::{atomic::AtomicU64, atomic::Ordering, Arc},
    time::Duration,
};
use suppaftp::tokio::{AsyncNativeTlsStream, TransferStream};
use tokio::{io::AsyncReadExt, sync::OwnedSemaphorePermit};
use tokio_util::sync::CancellationToken;

const RETRY_BASE: Duration = Duration::from_millis(250);

/// 网络、超时、短读与服务端临时拒绝可重试；登录、权限与协议错误不可。
fn retryable(failure: Failure) -> bool {
    matches!(
        failure,
        Failure::Network
            | Failure::Timeout
            | Failure::ShortRead
            | Failure::FtpStatus(421 | 425 | 426 | 450 | 451)
    )
}

pub struct FtpStream {
    transfer: Option<TransferStream<AsyncNativeTlsStream>>,
    client: Option<Client>,
    location: Arc<Location>,
    range: ByteRange,
    position: u64,
    resumable: bool,
    limit: Arc<AtomicU64>,
    retry: RetryState,
    cancel: CancellationToken,
    slot: Option<OwnedSemaphorePermit>,
    reservation: Option<Reservation>,
    limiter: RequestLimiter,
    permit: Option<Permit>,
    quantum: usize,
    restart: bool,
    awaiting_reset: bool,
    terminal: bool,
}

impl FtpStream {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        location: Arc<Location>,
        range: ByteRange,
        received_prefix: u64,
        resumable: bool,
        limit: Arc<AtomicU64>,
        slot: OwnedSemaphorePermit,
        reservation: Reservation,
        limiter: RequestLimiter,
        cancel: CancellationToken,
    ) -> Self {
        let position = if resumable {
            range.start + received_prefix
        } else {
            0
        };
        let mut retry = RetryState::new(position);
        retry.range = Some(range);
        Self {
            transfer: None,
            client: None,
            location,
            range,
            position,
            resumable,
            limit,
            retry,
            cancel,
            slot: Some(slot),
            reservation: Some(reservation),
            limiter,
            permit: None,
            quantum: 0,
            restart: !resumable,
            awaiting_reset: false,
            terminal: false,
        }
    }

    /// 区间末端可被工作窃取缩短，只减不增。
    fn end(&self) -> u64 {
        self.limit.load(Ordering::Acquire).min(self.range.end)
    }

    /// 先关闭数据连接和控制连接，再归还槽位与预约。
    fn finish(&mut self) {
        self.drop_connection();
        self.slot = None;
        self.reservation = None;
        self.terminal = true;
    }

    async fn open(&mut self) -> Result<()> {
        if self.permit.is_none() {
            self.permit = Some(
                self.limiter
                    .acquire(self.location.host.clone(), RequestClass::Data, &self.cancel)
                    .await?,
            );
        }
        let mut client = session::connect(&self.location, &self.cancel).await?;
        if self.resumable {
            session::step(
                Stage::Headers,
                COMMAND_TIMEOUT,
                &self.cancel,
                client.resume_transfer(self.position as usize),
            )
            .await?;
        }
        let transfer = session::step(
            Stage::Headers,
            COMMAND_TIMEOUT,
            &self.cancel,
            client.retr_as_stream(&self.location.path),
        )
        .await?;
        self.client = Some(client);
        self.transfer = Some(transfer);
        Ok(())
    }

    fn drop_connection(&mut self) {
        self.transfer = None;
        self.client = None;
        self.permit = None;
    }

    pub async fn next(&mut self, buffer: &mut [u8]) -> Result<StreamEvent> {
        if self.cancel.is_cancelled() && !self.terminal {
            self.finish();
            return Err(self.retry.error(Stage::Body, Failure::Cancelled));
        }
        if buffer.is_empty() || buffer.len() > BUFFER_SIZE {
            return Err(self.retry.error(Stage::Consumer, Failure::InvalidInput));
        }
        if self.terminal {
            return Err(self.retry.error(Stage::Consumer, Failure::Finished));
        }
        if self.awaiting_reset {
            return Err(self.retry.error(Stage::Consumer, Failure::RestartRequired));
        }
        let result = self.next_inner(buffer).await;
        if result.is_err() || matches!(result, Ok(StreamEvent::Complete)) {
            self.finish();
        }
        result
    }

    async fn next_inner(&mut self, buffer: &mut [u8]) -> Result<StreamEvent> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(self.retry.error(Stage::Body, Failure::Cancelled));
            }
            if self.restart {
                self.restart = false;
                self.awaiting_reset = true;
                return Ok(StreamEvent::Restart {
                    attempt: self.retry.attempts + 1,
                });
            }
            let end = self.end();
            if self.position == end {
                return Ok(StreamEvent::Complete);
            }
            if self.transfer.is_none() {
                if !self.retry.next_wait.is_zero() {
                    self.retry.wait(&self.cancel).await?;
                }
                self.retry.attempts += 1;
                if let Err(error) = self.open().await {
                    self.drop_connection();
                    self.limiter.error();
                    if !retryable(error.failure) {
                        return Err(self.retry.error(error.stage, error.failure));
                    }
                    self.retry
                        .failed(error.failure, self.position, None, RETRY_BASE)?;
                    self.restart = !self.resumable;
                    continue;
                }
            }
            let capacity = buffer
                .len()
                .min((end - self.position).min(BUFFER_SIZE as u64) as usize);
            let transfer = self.transfer.as_mut().expect("数据连接已建立");
            let read = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => Err(Failure::Cancelled),
                result = tokio::time::timeout(COMMAND_TIMEOUT, transfer.read(&mut buffer[..capacity])) => match result {
                    Err(_) => Err(Failure::Timeout),
                    Ok(Err(_)) => Err(Failure::Network),
                    Ok(Ok(0)) => Err(Failure::ShortRead),
                    Ok(Ok(length)) => Ok(length),
                },
            };
            match read {
                Ok(length) => {
                    let offset = self.position;
                    self.position += length as u64;
                    self.quantum += length;
                    if self.resumable && self.quantum >= 1024 * 1024 && end > self.position {
                        self.quantum = 0;
                        if self.permit.as_ref().is_some_and(Permit::congested) {
                            self.drop_connection();
                            self.retry.attempts = self.retry.attempts.saturating_sub(1);
                        }
                    }
                    return Ok(StreamEvent::Data { offset, length });
                }
                Err(failure) => {
                    self.drop_connection();
                    self.limiter.error();
                    if !retryable(failure) {
                        return Err(self.retry.error(Stage::Body, failure));
                    }
                    self.retry
                        .failed(failure, self.position, None, RETRY_BASE)?;
                    self.restart = !self.resumable;
                }
            }
        }
    }
}

impl crate::transfer::RangeStream for FtpStream {
    fn next<'a>(&'a mut self, buffer: &'a mut [u8]) -> BoxFuture<'a, Result<StreamEvent>> {
        Box::pin(FtpStream::next(self, buffer))
    }
    fn position(&self) -> u64 {
        self.position
    }
    fn acknowledge_restart(&mut self) -> Result<()> {
        if !self.awaiting_reset || self.terminal {
            return Err(self.retry.error(Stage::Consumer, Failure::RestartRequired));
        }
        self.position = 0;
        self.awaiting_reset = false;
        Ok(())
    }
}
