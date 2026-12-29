//! 单条逻辑区间的 HLS 数据流：逐段整段拉取、流式解密并按区间截取；断线后从包含当前位置的分段开头重取并丢弃已交付前缀。
use super::{plan::Reservation, source::Keys, Segment};
use crate::http::{
    retry::RetryState, ByteRange, Error, Failure, Fetched, HttpEngine, Result, RetrySnapshot,
    Stage, StreamEvent, BUFFER_SIZE, MAX_ATTEMPTS,
};
use crate::transfer::{RangeBackoffSlot, RangeStream};
use aes::Aes128;
use cbc::cipher::{block_padding::Pkcs7, generic_array::GenericArray, BlockDecryptMut, KeyIvInit};
use futures_util::future::BoxFuture;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;

const RETRY_BASE: Duration = Duration::from_millis(250);

/// 网络、超时、短读与服务端临时拒绝可重试；协议错误、来源变化和解密失败不可。
fn retryable(failure: Failure) -> bool {
    matches!(
        failure,
        Failure::Network
            | Failure::Timeout
            | Failure::ShortRead
            | Failure::HttpStatus(408 | 425 | 429 | 500 | 502 | 503 | 504)
    )
}

struct Current {
    body: Fetched,
    index: usize,
    decryptor: Option<cbc::Decryptor<Aes128>>,
    held: Vec<u8>,
    received: u64,
    produced: u64,
    skip: u64,
}
impl Current {
    /// 明文先扣除需要丢弃的已交付前缀，剩余部分进入待交付暂存。
    fn emit(&mut self, plain: &[u8], pending: &mut Vec<u8>) {
        self.produced += plain.len() as u64;
        let drop = (self.skip as usize).min(plain.len());
        self.skip -= drop as u64;
        pending.extend_from_slice(&plain[drop..]);
    }
}

pub struct HlsStream {
    engine: HttpEngine,
    segments: Arc<Vec<Segment>>,
    keys: Keys,
    range: ByteRange,
    position: u64,
    limit: Arc<AtomicU64>,
    retry: RetryState,
    cancel: CancellationToken,
    slot: Option<OwnedSemaphorePermit>,
    reservation: Option<Reservation>,
    quota_wait: Arc<AtomicBool>,
    streaming: Arc<AtomicBool>,
    backoff: RangeBackoffSlot,
    retry_updates: tokio::sync::watch::Sender<RetrySnapshot>,
    current: Option<Current>,
    pending: Vec<u8>,
    pending_at: usize,
    raw: Vec<u8>,
    terminal: bool,
    resumable: bool,
    restart: bool,
    awaiting_reset: bool,
    count_next_open: bool,
    last_segment: Option<usize>,
}

pub(super) struct HlsStreamParams {
    pub engine: HttpEngine,
    pub segments: Arc<Vec<Segment>>,
    pub keys: Keys,
    pub range: ByteRange,
    pub received_prefix: u64,
    pub limit: Arc<AtomicU64>,
    pub slot: OwnedSemaphorePermit,
    pub reservation: Reservation,
    pub backoff: RangeBackoffSlot,
    pub cancel: CancellationToken,
}

impl HlsStream {
    pub(super) fn new(params: HlsStreamParams) -> Self {
        let HlsStreamParams {
            engine,
            segments,
            keys,
            range,
            received_prefix,
            limit,
            slot,
            reservation,
            backoff,
            cancel,
        } = params;
        let position = range.start + received_prefix;
        let mut retry = RetryState::new(position);
        retry.range = Some(range);
        let (retry_updates, _) = tokio::sync::watch::channel(retry.snapshot());
        let resumable = segments.iter().all(|s| s.version.is_some());
        Self {
            resumable,
            restart: !resumable,
            awaiting_reset: false,
            count_next_open: true,
            last_segment: None,
            engine,
            segments,
            keys,
            range,
            position,
            limit,
            retry,
            cancel,
            slot: Some(slot),
            reservation: Some(reservation),
            quota_wait: Default::default(),
            streaming: Default::default(),
            backoff,
            retry_updates,
            current: None,
            pending: Vec::new(),
            pending_at: 0,
            raw: vec![0; BUFFER_SIZE],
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

    /// 返回正文传输状态标记，供慢连接监测排除响应头与跳过前缀阶段。
    pub(super) fn streaming(&self) -> Arc<AtomicBool> {
        self.streaming.clone()
    }

    /// 发布最新重试快照到观察通道，确保退避开始与结束及时对上层可见。
    fn publish_retry(&self) {
        self.retry_updates.send_replace(self.retry.snapshot());
    }

    /// 区间末端可被拆分缩短，只减不增。
    fn end(&self) -> u64 {
        self.limit.load(Ordering::Acquire).min(self.range.end)
    }

    fn finish(&mut self) {
        self.quota_wait.store(false, Ordering::Release);
        self.streaming.store(false, Ordering::Release);
        self.current = None;
        self.slot = None;
        self.reservation = None;
        self.terminal = true;
    }

    /// 主动慢连接重连：关闭当前分段连接并沿用既有 `RetryState` 预算，下次发请求时计入新尝试。
    pub fn reconnect(&mut self) -> Result<()> {
        self.drop_connection();
        self.count_next_open = true;
        if let Err(error) = self.retry.reconnect(self.position) {
            self.finish();
            self.publish_retry();
            return Err(error);
        }
        self.publish_retry();
        Ok(())
    }

    /// 丢弃连接及其未交付的暂存；重连后按已交付位置重新推算要丢弃的前缀。
    fn drop_connection(&mut self) {
        self.quota_wait.store(false, Ordering::Release);
        self.streaming.store(false, Ordering::Release);
        self.current = None;
        self.restart = !self.resumable;
        self.pending.clear();
        self.pending_at = 0;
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
        let result = self.next_inner(buffer).await;
        if result.is_err() || matches!(result, Ok(StreamEvent::Complete)) {
            self.finish();
        }
        self.publish_retry();
        result
    }

    async fn open_segment(&mut self) -> Result<bool> {
        // 开始请求下一分段前先明确清除正文传输状态，避免等待响应头期间被误判为正在传输。
        self.streaming.store(false, Ordering::Release);
        let index = self
            .segments
            .partition_point(|segment| segment.end() <= self.position);
        let segment = self
            .segments
            .get(index)
            .ok_or_else(|| self.retry.error(Stage::Input, Failure::InvalidInput))?
            .clone();
        if !self.retry.next_wait.is_zero() {
            self.publish_retry();
            self.set_active_backoff(self.retry.next_wait);
            let waited = self.retry.wait(&self.cancel).await;
            self.clear_active_backoff();
            waited?;
            self.publish_retry();
        }
        if self.last_segment != Some(index) {
            // 切换到下一健康分段只重置单段尝试与无进展计数，严格保留本逻辑区间的累计等待预算。
            if self.resumable || self.retry.last_failure.is_none() {
                self.retry.reset_segment(self.position);
                self.count_next_open = true;
            }
            self.last_segment = Some(index);
        }
        // 统一在实际发起分段请求前计数，覆盖首请求、失败重试与主动慢重连，且不重复计数。
        if self.count_next_open {
            self.retry.attempts += 1;
            self.count_next_open = false;
        }
        self.publish_retry();
        let body = match self
            .engine
            .open_fetch_tracked(&segment.url, None, self.quota_wait.clone(), &self.cancel)
            .await
        {
            Ok(body) => body,
            Err((error, retry_after)) => {
                self.report_error(error.failure);
                if !retryable(error.failure) {
                    return Err(self.retry.error(error.stage, error.failure));
                }
                self.failed(error.failure, retry_after)?;
                self.restart = !self.resumable;
                return Ok(false);
            }
        };
        if segment.version.is_some() && body.version() != segment.version {
            return Err(self.retry.error(Stage::Headers, Failure::SourceChanged));
        }
        if body
            .length()
            .is_some_and(|length| length != segment.cipher_len)
        {
            return Err(self.retry.error(Stage::Headers, Failure::SourceChanged));
        }
        let decryptor = match &segment.key {
            None => None,
            Some(key) => {
                let secret = self
                    .keys
                    .get(&key.url)
                    .ok_or_else(|| self.retry.error(Stage::Input, Failure::InvalidInput))?;
                Some(cbc::Decryptor::<Aes128>::new(secret.into(), &key.iv.into()))
            }
        };
        let skip = self.position - segment.start;
        self.current = Some(Current {
            body,
            index,
            decryptor,
            held: Vec::new(),
            received: 0,
            produced: 0,
            skip,
        });
        // 断点重拉分段时须先跳过已保存前缀；跳过期间不向写入端交付新字节，不能标记为正在正文传输。
        self.streaming.store(skip == 0, Ordering::Release);
        Ok(true)
    }

    /// 实际发生网络或服务端失败时立即向请求池上报一次错误，用户取消不计入。
    fn report_error(&self, failure: Failure) {
        if failure != Failure::Cancelled {
            self.engine.limiter().error();
        }
    }

    /// 将当前退避窗口写入逻辑区间共享槽位，确保让出槽位或中途丢弃后仍能延续退避要求。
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

    /// 在分段流因预算耗尽退出前，若服务端给出了 `Retry-After`，立即写入计划槽位以消除重领空窗。
    fn record_terminal_backoff(&self, error: &Error) {
        if let Some(wait) = error.retry_after.filter(|wait| !wait.is_zero()) {
            self.set_active_backoff(wait);
        }
    }

    /// 可重试失败进入退避：遵守服务端 `Retry-After` 并累计 R05 等待预算，下次发请求时计入新尝试。
    fn failed(&mut self, failure: Failure, retry_after: Option<Duration>) -> Result<()> {
        if let Err(error) = self
            .retry
            .failed(failure, self.position, retry_after, RETRY_BASE)
        {
            self.record_terminal_backoff(&error);
            return Err(error);
        }
        self.count_next_open = true;
        self.publish_retry();
        self.set_active_backoff(self.retry.next_wait);
        Ok(())
    }

    /// 读一块网络数据并解密进暂存；分段结束时核对长度并去除填充。
    async fn pump(&mut self) -> Result<()> {
        let current = self.current.as_mut().expect("分段连接已建立");
        let segment = &self.segments[current.index];
        let read = current.body.read(&mut self.raw, &self.cancel).await;
        let count = match read {
            Ok(count) => count,
            Err(error) => {
                self.report_error(error.failure);
                if error.failure == Failure::Cancelled || !retryable(error.failure) {
                    return Err(self.retry.error(error.stage, error.failure));
                }
                self.drop_connection();
                return self.failed(error.failure, None);
            }
        };
        if count > 0 {
            current.received += count as u64;
            if current.received > segment.cipher_len {
                return Err(self.retry.error(Stage::Body, Failure::ExcessBody));
            }
            if current.decryptor.is_none() {
                current.emit(&self.raw[..count], &mut self.pending);
            } else {
                current.held.extend_from_slice(&self.raw[..count]);
                let ready = (current.held.len() - 1) / 16 * 16;
                let mut plain: Vec<u8> = current.held.drain(..ready).collect();
                let decryptor = current.decryptor.as_mut().unwrap();
                for block in plain.as_chunks_mut::<16>().0 {
                    decryptor.decrypt_block_mut(GenericArray::from_mut_slice(block));
                }
                current.emit(&plain, &mut self.pending);
            }
            if current.produced > segment.plain_len {
                return Err(self.retry.error(Stage::Body, Failure::ExcessBody));
            }
            return Ok(());
        }
        if current.received != segment.cipher_len {
            self.drop_connection();
            self.report_error(Failure::ShortRead);
            return self.failed(Failure::ShortRead, None);
        }
        if let Some(decryptor) = current.decryptor.take() {
            let mut last = std::mem::take(&mut current.held);
            if last.len() != 16 {
                return Err(self.retry.error(Stage::Body, Failure::Framing));
            }
            let plain = decryptor
                .decrypt_padded_mut::<Pkcs7>(&mut last)
                .map_err(|_| self.retry.error(Stage::Body, Failure::Framing))?
                .to_vec();
            current.emit(&plain, &mut self.pending);
        }
        if current.produced != segment.plain_len {
            return Err(self.retry.error(Stage::Body, Failure::SourceChanged));
        }
        self.streaming.store(false, Ordering::Release);
        self.current = None;
        Ok(())
    }

    async fn next_inner(&mut self, buffer: &mut [u8]) -> Result<StreamEvent> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(self.retry.error(Stage::Body, Failure::Cancelled));
            }
            if self.awaiting_reset {
                return Err(self.retry.error(Stage::Consumer, Failure::RestartRequired));
            }
            if self.restart {
                self.restart = false;
                self.awaiting_reset = true;
                return Ok(StreamEvent::Restart {
                    attempt: self.retry.attempts + 1,
                });
            }
            let end = self.end();
            if self.position >= end {
                return Ok(StreamEvent::Complete);
            }
            if self.pending_at < self.pending.len() {
                let length = buffer
                    .len()
                    .min(self.pending.len() - self.pending_at)
                    .min((end - self.position) as usize);
                buffer[..length]
                    .copy_from_slice(&self.pending[self.pending_at..self.pending_at + length]);
                self.pending_at += length;
                if self.pending_at == self.pending.len() {
                    self.pending.clear();
                    self.pending_at = 0;
                }
                let offset = self.position;
                self.position += length as u64;
                // 仅当底层分段连接仍存活时才置位正文传输；若分段已 EOF（current 为 None），
                // 说明正在交付最后一批解密缓冲，不得重新置位以免污染下一段等待响应头阶段。
                if self.current.is_some() {
                    self.streaming.store(true, Ordering::Release);
                }
                return Ok(StreamEvent::Data { offset, length });
            }
            if self.current.is_none() && !self.open_segment().await? {
                continue;
            }
            self.pump().await?;
        }
    }
}

impl RangeStream for HlsStream {
    fn next<'a>(&'a mut self, buffer: &'a mut [u8]) -> BoxFuture<'a, Result<StreamEvent>> {
        Box::pin(HlsStream::next(self, buffer))
    }
    fn position(&self) -> u64 {
        self.position
    }
    fn acknowledge_restart(&mut self) -> Result<()> {
        if !self.awaiting_reset || self.terminal {
            return Err(self.retry.error(Stage::Consumer, Failure::RestartRequired));
        }
        self.awaiting_reset = false;
        self.position = 0;
        Ok(())
    }
    fn reconnect(&mut self) -> Result<()> {
        HlsStream::reconnect(self)
    }
}
