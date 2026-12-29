//! 单条逻辑区间的 FTP 数据流：REST+RETR 续传，区间末端由本端截止，重试预算与 HTTP 共用。
use super::{
    plan::Reservation,
    session::{self, Client, COMMAND_TIMEOUT},
    Location,
};
use crate::http::limit::{Permit, RequestClass, RequestLimiter};
use crate::http::{
    retry::RetryState, ByteRange, Failure, Result, RetrySnapshot, Stage, StreamEvent, BUFFER_SIZE,
    MAX_ATTEMPTS,
};
use crate::transfer::RangeBackoffSlot;
use futures_util::future::BoxFuture;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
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
    quota_wait: Arc<AtomicBool>,
    streaming: Arc<AtomicBool>,
    backoff: RangeBackoffSlot,
    retry_updates: tokio::sync::watch::Sender<RetrySnapshot>,
    limiter: RequestLimiter,
    permit: Option<Permit>,
    quantum: usize,
    rate_window_start: Instant,
    rate_window_bytes: u64,
    smoothed_bps: u64,
    last_congested_check: Instant,
    restart: bool,
    awaiting_reset: bool,
    terminal: bool,
}

pub(super) struct FtpStreamParams {
    pub location: Arc<Location>,
    pub range: ByteRange,
    pub received_prefix: u64,
    pub resumable: bool,
    pub limit: Arc<AtomicU64>,
    pub slot: OwnedSemaphorePermit,
    pub reservation: Reservation,
    pub backoff: RangeBackoffSlot,
    pub limiter: RequestLimiter,
    pub cancel: CancellationToken,
}

impl FtpStream {
    pub(super) fn new(params: FtpStreamParams) -> Self {
        let FtpStreamParams {
            location,
            range,
            received_prefix,
            resumable,
            limit,
            slot,
            reservation,
            backoff,
            limiter,
            cancel,
        } = params;
        let position = if resumable {
            range.start + received_prefix
        } else {
            0
        };
        let mut retry = RetryState::new(position);
        retry.range = Some(range);
        let (retry_updates, _) = tokio::sync::watch::channel(retry.snapshot());
        let now = Instant::now();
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
            quota_wait: Default::default(),
            streaming: Default::default(),
            backoff,
            retry_updates,
            limiter,
            permit: None,
            quantum: 0,
            rate_window_start: now,
            rate_window_bytes: 0,
            smoothed_bps: 0,
            last_congested_check: now,
            restart: !resumable,
            awaiting_reset: false,
            terminal: false,
        }
    }

    /// 订阅当前区间的重试退避快照，供计划与自动调度读取。
    pub(super) fn watch_retry(&self) -> tokio::sync::watch::Receiver<RetrySnapshot> {
        self.retry_updates.subscribe()
    }

    /// 返回请求池额度等待标记，用于区分排队等待资源与实际传输。
    pub(super) fn quota_wait(&self) -> Arc<AtomicBool> {
        self.quota_wait.clone()
    }

    /// 返回正文传输状态标记，供慢连接监测排除控制连接握手阶段。
    pub(super) fn streaming(&self) -> Arc<AtomicBool> {
        self.streaming.clone()
    }

    /// 发布最新重试快照到观察通道，确保退避状态及时同步给调度与界面。
    fn publish_retry(&self) {
        self.retry_updates.send_replace(self.retry.snapshot());
    }

    /// 将当前退避窗口写入逻辑区间共享槽位，让出槽位时保留退避截止时刻。
    fn set_active_backoff(&self, wait: Duration) {
        if wait.is_zero() {
            return;
        }
        let mut snapshot = self.retry.snapshot();
        snapshot.attempts = snapshot.attempts.min(MAX_ATTEMPTS.saturating_sub(1));
        snapshot.next_wait = wait;
        *self.backoff.lock().expect("写入区间退避状态") = Some((snapshot, Instant::now() + wait));
    }

    /// 退避正常完成或取消时清除逻辑区间上的退避窗口。
    fn clear_active_backoff(&self) {
        *self.backoff.lock().expect("清除区间退避状态") = None;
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
            self.quota_wait.store(true, Ordering::Release);
            let permit = self
                .limiter
                .acquire(self.location.host.clone(), RequestClass::Data, &self.cancel)
                .await;
            self.quota_wait.store(false, Ordering::Release);
            self.permit = Some(permit?);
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
        let now = Instant::now();
        self.rate_window_start = now;
        self.rate_window_bytes = 0;
        self.smoothed_bps = 0;
        self.last_congested_check = now;
        self.quantum = 0;
        self.streaming.store(true, Ordering::Release);
        Ok(())
    }

    /// 主动慢连接重连：关闭当前数据连接并沿用既有 `RetryState` 预算。
    pub fn reconnect(&mut self) -> Result<()> {
        self.drop_connection();
        if let Err(error) = self.retry.reconnect(self.position) {
            self.finish();
            self.publish_retry();
            return Err(error);
        }
        self.publish_retry();
        Ok(())
    }

    fn drop_connection(&mut self) {
        self.quota_wait.store(false, Ordering::Release);
        self.streaming.store(false, Ordering::Release);
        self.transfer = None;
        self.client = None;
        self.permit = None;
    }

    pub async fn next(&mut self, buffer: &mut [u8]) -> Result<StreamEvent> {
        if self.cancel.is_cancelled() && !self.terminal {
            self.finish();
            self.publish_retry();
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
        self.publish_retry();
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
                    self.publish_retry();
                    self.set_active_backoff(self.retry.next_wait);
                    let waited = self.retry.wait(&self.cancel).await;
                    self.clear_active_backoff();
                    waited?;
                }
                self.retry.attempts += 1;
                self.publish_retry();
                if let Err(error) = self.open().await {
                    self.drop_connection();
                    if error.failure != Failure::Cancelled {
                        self.limiter.error();
                    }
                    if !retryable(error.failure) {
                        return Err(self.retry.error(error.stage, error.failure));
                    }
                    self.retry
                        .failed(error.failure, self.position, None, RETRY_BASE)?;
                    self.publish_retry();
                    self.set_active_backoff(self.retry.next_wait);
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
                    let now = Instant::now();
                    self.rate_window_bytes = self.rate_window_bytes.saturating_add(length as u64);
                    let window_elapsed = now.duration_since(self.rate_window_start);
                    if window_elapsed >= Duration::from_millis(250) {
                        let instant_bps = (self.rate_window_bytes as f64
                            / window_elapsed.as_secs_f64().max(0.001))
                            as u64;
                        self.smoothed_bps = if self.smoothed_bps == 0 {
                            instant_bps
                        } else {
                            (self.smoothed_bps.saturating_mul(3) + instant_bps) / 4
                        };
                        if let Some(permit) = self.permit.as_ref() {
                            permit.report_rate(self.smoothed_bps);
                        }
                        self.rate_window_start = now;
                        self.rate_window_bytes = 0;
                    }
                    self.quantum += length;
                    let check_due = self.quantum >= 1024 * 1024
                        || now.duration_since(self.last_congested_check) >= Duration::from_secs(1);
                    if self.resumable && check_due && end > self.position {
                        self.quantum = 0;
                        self.last_congested_check = now;
                        if self.permit.as_ref().is_some_and(Permit::congested) {
                            self.drop_connection();
                            self.retry.attempts = self.retry.attempts.saturating_sub(1);
                        }
                    }
                    return Ok(StreamEvent::Data { offset, length });
                }
                Err(failure) => {
                    self.drop_connection();
                    if failure != Failure::Cancelled {
                        self.limiter.error();
                    }
                    if !retryable(failure) {
                        return Err(self.retry.error(Stage::Body, failure));
                    }
                    self.retry
                        .failed(failure, self.position, None, RETRY_BASE)?;
                    self.publish_retry();
                    self.set_active_backoff(self.retry.next_wait);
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
    fn reconnect(&mut self) -> Result<()> {
        FtpStream::reconnect(self)
    }
}
