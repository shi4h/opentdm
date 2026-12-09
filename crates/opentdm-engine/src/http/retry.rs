use super::types::*;
use std::time::{Duration, SystemTime};
use tokio_util::sync::CancellationToken;

pub(crate) struct RetryState {
    pub range: Option<ByteRange>,
    pub attempts: u8,
    pub no_progress: u8,
    pub waited: Duration,
    pub next_wait: Duration,
    pub last_failure: Option<Failure>,
    high_water: u64,
}
impl RetryState {
    /// 既有前缀只作为进展比较基线，不能替代调用者对其来源和同步状态的核验。
    pub fn new(prefix: u64) -> Self {
        Self {
            range: None,
            attempts: 0,
            no_progress: 0,
            waited: Duration::ZERO,
            next_wait: Duration::ZERO,
            last_failure: None,
            high_water: prefix,
        }
    }
    /// 将结构化失败附上本区间真实尝试和等待统计，不携带底层错误链。
    pub fn error(&self, stage: Stage, failure: Failure) -> Error {
        Error {
            range: self.range,
            stage,
            failure,
            attempt: self.attempts,
            no_progress: self.no_progress,
            waited: self.waited,
        }
    }
    /// 只把超过历史最高有效前缀的字节视作进展，完整重下反复读同一截不能无限重试。
    pub fn failed(
        &mut self,
        failure: Failure,
        position: u64,
        retry_after: Option<Duration>,
        base: Duration,
    ) -> Result<()> {
        self.last_failure = Some(failure);
        if position > self.high_water {
            self.no_progress = 0;
            self.high_water = position;
        } else {
            self.no_progress += 1;
        }
        if self.attempts >= MAX_ATTEMPTS {
            return Err(self.error(Stage::Retry, Failure::AttemptsExhausted));
        }
        if self.no_progress >= MAX_NO_PROGRESS {
            return Err(self.error(Stage::Retry, Failure::NoProgress));
        }
        let backoff = base
            .saturating_mul(1 << self.attempts.saturating_sub(1))
            .min(Duration::from_secs(120));
        let wait = backoff.max(retry_after.unwrap_or_default());
        if wait > WAIT_BUDGET.saturating_sub(self.waited) {
            return Err(self.error(Stage::Retry, Failure::WaitBudget));
        }
        self.next_wait = wait;
        Ok(())
    }
    /// 只在退避阶段计时，磁盘背压和额度等待不占此预算；取消不继续发下一次请求。
    pub async fn wait(&mut self, cancel: &CancellationToken) -> Result<()> {
        let start = tokio::time::Instant::now();
        let cancelled = tokio::select! {
            biased;
            _ = cancel.cancelled() => true,
            _ = tokio::time::sleep(self.next_wait) => false,
        };
        self.waited = self.waited.saturating_add(start.elapsed());
        self.next_wait = Duration::ZERO;
        if cancelled {
            return Err(self.error(Stage::Retry, Failure::Cancelled));
        }
        if self.waited > WAIT_BUDGET {
            return Err(self.error(Stage::Retry, Failure::WaitBudget));
        }
        Ok(())
    }
    /// 当前退避和历史失败分别暴露，调用方无需解析错误字符串或响应头。
    pub fn snapshot(&self) -> RetrySnapshot {
        RetrySnapshot {
            range: self.range,
            attempts: self.attempts,
            attempt_limit: MAX_ATTEMPTS,
            no_progress: self.no_progress,
            waited: self.waited,
            next_wait: self.next_wait,
            last_failure: self.last_failure,
        }
    }
}

/// 合法超大秒数直接超过等待预算，不因整数溢出退化成立即重试；非法日期才忽略该头。
pub(super) fn retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Duration::from_secs(
            value.parse::<u64>().unwrap_or(u64::MAX),
        ));
    }
    httpdate::parse_http_date(value)
        .ok()
        .map(|date| date.duration_since(now).unwrap_or_default())
}

/// 协议错误、来源变化、权限拒绝和消费端错误都不是可重试网络故障。
pub(super) fn retryable(failure: Failure) -> bool {
    matches!(
        failure,
        Failure::Network
            | Failure::Timeout
            | Failure::ShortRead
            | Failure::HttpStatus(408 | 425 | 429 | 500 | 502 | 503 | 504)
    )
}
