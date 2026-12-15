use super::{
    limit::RequestClass,
    protocol,
    request::{Body, RequestSpec},
    retry::{self, RetryState},
    types::*,
    CancellationToken, HttpEngine,
};

pub struct Transfer {
    pub(super) quota_wait: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) reservation: Option<super::plan::RangeReservation>,
    pub(super) slot: Option<tokio::sync::OwnedSemaphorePermit>,
    pub(super) limit: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    body_end: u64,
    quantum: u64,
    retry_updates: tokio::sync::watch::Sender<RetrySnapshot>,
    engine: HttpEngine,
    source: Source,
    range: ByteRange,
    position: u64,
    retry: RetryState,
    body: Option<Body>,
    cancel: CancellationToken,
    restart: bool,
    awaiting_reset: bool,
    terminal: bool,
}
impl Transfer {
    /// 无可信版本只允许整文件单响应，已有前缀不得进入下一次请求的 Range。
    pub(super) fn new(
        engine: HttpEngine,
        request: TransferRequest,
        cancel: CancellationToken,
    ) -> Result<Self> {
        let TransferRequest {
            source,
            range,
            received_prefix,
        } = request;
        if range.start > range.end
            || range.end > source.size
            || received_prefix > range.end - range.start
            || (!source.can_resume()
                && range
                    != (ByteRange {
                        start: 0,
                        end: source.size,
                    }))
        {
            return Err(Error::new(Stage::Input, Failure::InvalidInput));
        }
        let resumable = source.can_resume();
        let mut retry = RetryState::new(if resumable {
            range.start + received_prefix
        } else {
            0
        });
        retry.range = Some(range);
        let (retry_updates, _) = tokio::sync::watch::channel(retry.snapshot());
        Ok(Self {
            quota_wait: Default::default(),
            slot: None,
            limit: None,
            body_end: range.end,
            quantum: 0,
            reservation: None,
            retry_updates,
            engine,
            source,
            range,
            position: if resumable {
                range.start + received_prefix
            } else {
                0
            },
            retry,
            body: None,
            cancel,
            restart: !resumable,
            awaiting_reset: false,
            terminal: false,
        })
    }

    /// 区间末端可被工作窃取缩短（只减不增）；读取到该位置即视为区间完整，多余响应体直接丢弃。
    fn end(&self) -> u64 {
        self.limit.as_ref().map_or(self.range.end, |limit| {
            limit
                .load(std::sync::atomic::Ordering::Acquire)
                .min(self.range.end)
        })
    }

    /// 只在消费端已撤销上一完整响应的字节责任后确认；具体磁盘重置与代次由 V2-06 实现。
    pub fn acknowledge_restart(&mut self) -> Result<()> {
        if !self.awaiting_reset || self.terminal {
            return Err(self.retry.error(Stage::Consumer, Failure::RestartRequired));
        }
        self.position = 0;
        self.awaiting_reset = false;
        Ok(())
    }

    /// 返回当次尝试、历史故障和当前待退避，不将收到的字节冒充持久检查点。
    pub fn retry_status(&self) -> RetrySnapshot {
        self.retry.snapshot()
    }

    /// 有界 watch 仅保存最新诊断，等待中的 UI 也能观察退避，不积累历史消息或敏感值。
    pub fn watch_retry(&self) -> tokio::sync::watch::Receiver<RetrySnapshot> {
        self.retry_updates.subscribe()
    }

    /// 缓冲由调用方持有且不超过 64 KiB，每次只交付一段；不拉取时自然向网络施加背压。
    pub async fn next(&mut self, buffer: &mut [u8]) -> Result<StreamEvent> {
        // 取消发生在完整重置等待期间也必须回收槽位，不能被 RestartRequired 分支挡住。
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
        self.retry_updates.send_replace(self.retry.snapshot());
        result
    }

    /// 结束时先关闭响应体，再归还计划槽位和区间预约，不让替补提前占用仍存活的响应。
    fn finish(&mut self) {
        self.body = None;
        self.slot = None;
        self.reservation = None;
        self.terminal = true;
    }

    /// 请求、重试、完整重置和读取共用一个串行状态机，取消时关闭响应并归还实际额度。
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
            if self.body.is_none() {
                if self.source.can_resume() && self.position == self.end() {
                    return Ok(StreamEvent::Complete);
                }
                if !self.retry.next_wait.is_zero() {
                    self.retry_updates.send_replace(self.retry.snapshot());
                    self.retry.wait(&self.cancel).await?;
                }
                self.retry.attempts += 1;
                self.retry_updates.send_replace(self.retry.snapshot());
                match self.open_body().await {
                    Ok(body) => self.body = Some(body),
                    Err(failure) => {
                        self.engine.limiter().error();
                        if !retry::retryable(failure.error.failure) {
                            return Err(self
                                .retry
                                .error(failure.error.stage, failure.error.failure));
                        }
                        self.retry.failed(
                            failure.error.failure,
                            self.position,
                            failure.retry_after,
                            self.engine.retry_base,
                        )?;
                        self.restart = !self.source.can_resume();
                        continue;
                    }
                }
            }
            // 多读一个字节可识别过长的分块响应；读到 EOF 前绝不宣称完整完成。
            let end = self.end();
            let shortened = end < self.body_end;
            if shortened && self.position == end {
                return Ok(StreamEvent::Complete);
            }
            let remaining = end - self.position;
            let probe = u64::from(!shortened);
            let capacity = buffer
                .len()
                .min((remaining + probe).min(BUFFER_SIZE as u64) as usize);
            let result = self
                .body
                .as_mut()
                .unwrap()
                .read(
                    &mut buffer[..capacity],
                    self.engine.transport.timeout,
                    &self.cancel,
                )
                .await;
            match result {
                Ok(0) if remaining == 0 => return Ok(StreamEvent::Complete),
                Ok(length) if length as u64 > remaining => {
                    return Err(self.retry.error(Stage::Body, Failure::ExcessBody))
                }
                Ok(length) if length > 0 => {
                    let offset = self.position;
                    self.position += length as u64;
                    // 有竞争或窗口缩小时归还响应，下次从已交付前缀重新请求范围。
                    self.quantum += length as u64;
                    if self.source.can_resume()
                        && self.quantum >= 1024 * 1024
                        && self.end().saturating_sub(self.position) > BUFFER_SIZE as u64
                    {
                        self.quantum = 0;
                        if self
                            .body
                            .as_ref()
                            .is_some_and(|body| body.permit.congested())
                        {
                            self.body = None;
                            self.retry.attempts = self.retry.attempts.saturating_sub(1);
                        }
                    }
                    return Ok(StreamEvent::Data { offset, length });
                }
                result => {
                    self.engine.limiter().error();
                    let failure = match result {
                        Err(error) => error.failure,
                        _ => Failure::ShortRead,
                    };
                    self.body = None;
                    if remaining == 0 {
                        return Err(self.retry.error(
                            Stage::Body,
                            if failure == Failure::Cancelled {
                                failure
                            } else {
                                Failure::Framing
                            },
                        ));
                    }
                    if !retry::retryable(failure) {
                        return Err(self.retry.error(Stage::Body, failure));
                    }
                    self.retry
                        .failed(failure, self.position, None, self.engine.retry_base)?;
                    self.restart = !self.source.can_resume();
                }
            }
        }
    }

    /// 在任何正文交付前核对状态、位置、总长、编码、版本及版本所属最终 URL。
    async fn open_body(&mut self) -> std::result::Result<Body, super::request::RequestFailure> {
        let ranged = self.source.can_resume();
        let expected = ByteRange {
            start: self.position,
            end: self.end(),
        };
        self.body_end = expected.end;
        let spec = RequestSpec {
            referer: None,
            user_agent: None,
            cookie: None,
            quota_wait: Some(self.quota_wait.clone()),
            authorization: self.source.authorization.clone(),
            url: self.source.url.clone(),
            range: ranged.then_some(expected),
            validator: if ranged {
                self.source.validator.clone()
            } else {
                None
            },
            class: RequestClass::Data,
        };
        // 模型的每个区间请求都从固定提交重新获取匹配该 Range 的签名。
        let opened = match (&self.source.hf, &self.source.cloud) {
            (_, Some(session)) => session.send(&self.engine, spec, &self.cancel).await?,
            (Some(session), _) => session.send(&self.engine, spec, &self.cancel).await?,
            _ => self.engine.transport.send(spec, &self.cancel).await?,
        };
        let response = &opened.response;
        let headers = response.headers();
        protocol::identity_encoding(headers)?;
        if let Some(validator) = &self.source.validator {
            if self.source.hf.is_none()
                && self.source.cloud.is_none()
                && response.url() != &self.source.url
            {
                return Err(Error::new(Stage::Headers, Failure::SourceChanged).into());
            }
            protocol::check_validator(headers, validator)?;
        }
        if ranged {
            if response.status().as_u16() != 206 {
                return Err(Error::new(Stage::Headers, Failure::SourceChanged).into());
            }
            let (actual, total) = protocol::content_range(headers)?;
            if actual != expected || total != self.source.size {
                return Err(Error::new(Stage::Headers, Failure::InvalidRange).into());
            }
        } else if response.status().as_u16() != 200
            || protocol::single(headers, "content-range")?.is_some()
        {
            return Err(Error::new(Stage::Headers, Failure::InvalidRange).into());
        }
        if protocol::length(headers)?.is_some_and(|length| length != expected.end - expected.start)
        {
            return Err(Error::new(Stage::Headers, Failure::InvalidLength).into());
        }
        Ok(opened.into_body())
    }
}

impl crate::transfer::RangeStream for Transfer {
    fn next<'a>(
        &'a mut self,
        buffer: &'a mut [u8],
    ) -> futures_util::future::BoxFuture<'a, Result<StreamEvent>> {
        Box::pin(Transfer::next(self, buffer))
    }
    fn position(&self) -> u64 {
        self.position
    }
    fn acknowledge_restart(&mut self) -> Result<()> {
        Transfer::acknowledge_restart(self)
    }
}
