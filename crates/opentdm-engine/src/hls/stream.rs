//! 单条逻辑区间的 HLS 数据流：逐段整段拉取、流式解密并按区间截取；断线后从包含当前位置的分段开头重取并丢弃已交付前缀。
use super::{plan::Reservation, source::Keys, Segment};
use crate::http::{
    retry::RetryState, ByteRange, Failure, Fetched, HttpEngine, Result, Stage, StreamEvent,
    BUFFER_SIZE,
};
use crate::transfer::RangeStream;
use aes::Aes128;
use cbc::cipher::{block_padding::Pkcs7, generic_array::GenericArray, BlockDecryptMut, KeyIvInit};
use futures_util::future::BoxFuture;
use std::{
    sync::{atomic::AtomicU64, atomic::Ordering, Arc},
    time::Duration,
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
    current: Option<Current>,
    pending: Vec<u8>,
    pending_at: usize,
    raw: Vec<u8>,
    terminal: bool,
    resumable: bool,
    restart: bool,
    awaiting_reset: bool,
    last_segment: Option<usize>,
}

impl HlsStream {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        engine: HttpEngine,
        segments: Arc<Vec<Segment>>,
        keys: Keys,
        range: ByteRange,
        received_prefix: u64,
        limit: Arc<AtomicU64>,
        slot: OwnedSemaphorePermit,
        reservation: Reservation,
        cancel: CancellationToken,
    ) -> Self {
        let position = range.start + received_prefix;
        let mut retry = RetryState::new(position);
        retry.range = Some(range);
        let resumable = segments.iter().all(|s| s.version.is_some());
        Self {
            resumable,
            restart: !resumable,
            awaiting_reset: false,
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
            current: None,
            pending: Vec::new(),
            pending_at: 0,
            raw: vec![0; BUFFER_SIZE],
            terminal: false,
        }
    }

    /// 区间末端可被拆分缩短，只减不增。
    fn end(&self) -> u64 {
        self.limit.load(Ordering::Acquire).min(self.range.end)
    }

    fn finish(&mut self) {
        self.current = None;
        self.slot = None;
        self.reservation = None;
        self.terminal = true;
    }

    /// 丢弃连接及其未交付的暂存；重连后按已交付位置重新推算要丢弃的前缀。
    fn drop_connection(&mut self) {
        self.current = None;
        self.restart = !self.resumable;
        self.pending.clear();
        self.pending_at = 0;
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
        let result = self.next_inner(buffer).await;
        if result.is_err() || matches!(result, Ok(StreamEvent::Complete)) {
            self.finish();
        }
        result
    }

    async fn open_segment(&mut self) -> Result<bool> {
        let index = self
            .segments
            .partition_point(|segment| segment.end() <= self.position);
        let segment = self
            .segments
            .get(index)
            .ok_or_else(|| self.retry.error(Stage::Input, Failure::InvalidInput))?
            .clone();
        if !self.retry.next_wait.is_zero() {
            self.retry.wait(&self.cancel).await?;
        }
        if self.last_segment != Some(index) {
            // Opening the next healthy segment isn't a retry. For a full restart keep
            // the accumulated failure budget until the original high-water is passed.
            if self.resumable || self.retry.last_failure.is_none() {
                self.retry = RetryState::new(self.position);
                self.retry.range = Some(self.range);
            }
            self.last_segment = Some(index);
        }
        if self.retry.attempts == 0 {
            self.retry.attempts = 1;
        }
        let body = match self
            .engine
            .open_fetch(&segment.url, None, &self.cancel)
            .await
        {
            Ok(body) => body,
            Err(error) => {
                if !retryable(error.failure) {
                    return Err(self.retry.error(error.stage, error.failure));
                }
                self.failed(error.failure)?;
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
        self.current = Some(Current {
            body,
            index,
            decryptor,
            held: Vec::new(),
            received: 0,
            produced: 0,
            skip: self.position - segment.start,
        });
        Ok(true)
    }

    fn failed(&mut self, failure: Failure) -> Result<()> {
        self.retry
            .failed(failure, self.position, None, RETRY_BASE)?;
        self.retry.attempts += 1;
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
                if error.failure == Failure::Cancelled || !retryable(error.failure) {
                    return Err(self.retry.error(error.stage, error.failure));
                }
                self.drop_connection();
                return self.failed(error.failure);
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
            return self.failed(Failure::ShortRead);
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
                    attempt: self.retry.attempts.max(1),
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
}
