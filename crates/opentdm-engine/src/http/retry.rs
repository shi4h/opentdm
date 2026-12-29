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
    /// 切换到同一逻辑区间的下一健康分段时，重置单段尝试与无进展计数，
    /// 但严格保留整条逻辑区间已消耗的累计等待预算（`waited`）。
    pub fn reset_segment(&mut self, prefix: u64) {
        self.attempts = 0;
        self.no_progress = 0;
        self.next_wait = Duration::ZERO;
        self.last_failure = None;
        self.high_water = prefix;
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
            retry_after: None,
        }
    }
    /// 只把超过历史最高有效前缀的字节视作进展，完整重下反复读同一截不能无限重试。
    /// 服务端 `Retry-After` 与等待预算优先于次数／无进展判定，确保超预算直接按 `WaitBudget` 终止，
    /// 而在预算内触及次数或无进展上限时仍向调用方保留服务端要求的最早重试延迟。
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
        let remaining_budget = WAIT_BUDGET.saturating_sub(self.waited);
        let server_wait = retry_after.unwrap_or_default();
        if server_wait > remaining_budget {
            return Err(self.error(Stage::Retry, Failure::WaitBudget));
        }
        let server_delay = (!server_wait.is_zero()).then_some(server_wait);
        if self.attempts >= MAX_ATTEMPTS {
            let mut error = self.error(Stage::Retry, Failure::AttemptsExhausted);
            error.retry_after = server_delay;
            return Err(error);
        }
        if self.no_progress >= MAX_NO_PROGRESS {
            let mut error = self.error(Stage::Retry, Failure::NoProgress);
            error.retry_after = server_delay;
            return Err(error);
        }
        let backoff = base
            .saturating_mul(1 << self.attempts.saturating_sub(1))
            .min(Duration::from_secs(120));
        let wait = backoff.max(server_wait);
        if wait > remaining_budget {
            return Err(self.error(Stage::Retry, Failure::WaitBudget));
        }
        self.next_wait = wait;
        Ok(())
    }
    /// 主动慢连接重连计入同一重试预算：有进展时推进高水位并清零无进展计数，
    /// 零进展卡死时累加无进展计数并严格遵守 `MAX_ATTEMPTS` 与 `MAX_NO_PROGRESS` 上限。
    pub fn reconnect(&mut self, position: u64) -> Result<()> {
        self.last_failure = Some(Failure::Timeout);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 主动慢连接重连必须严格遵守 R05 重试与无进展预算，不能绕过 3 次无进展或 12 次总尝试上限。
    #[test]
    fn slow_reconnect_inherits_retry_budget_and_enforces_caps() {
        let base = Duration::from_millis(1);
        let mut state = RetryState::new(0);
        // 连续 2 次失败（无进展）。
        state.attempts = 1;
        state
            .failed(Failure::HttpStatus(503), 0, None, base)
            .unwrap();
        state.attempts = 2;
        state
            .failed(Failure::HttpStatus(503), 0, None, base)
            .unwrap();
        // 第 3 次拿到响应头但 0 B 进展，触发主动慢重连：必须立即命中 NoProgress，不得发出第 4 次请求。
        state.attempts = 3;
        let err = state.reconnect(0).unwrap_err();
        assert_eq!(err.stage, Stage::Retry);
        assert_eq!(err.failure, Failure::NoProgress);
        assert_eq!(err.attempt, 3);
        assert_eq!(err.no_progress, MAX_NO_PROGRESS);

        // 有进展的慢重连允许清零 no_progress，但总尝试次数仍受 MAX_ATTEMPTS 硬约束。
        let mut progressive = RetryState::new(0);
        for step in 1..MAX_ATTEMPTS {
            progressive.attempts = step;
            progressive.reconnect(u64::from(step) * 1024).unwrap();
        }
        progressive.attempts = MAX_ATTEMPTS;
        let exhausted = progressive
            .reconnect(u64::from(MAX_ATTEMPTS) * 1024)
            .unwrap_err();
        assert_eq!(exhausted.stage, Stage::Retry);
        assert_eq!(exhausted.failure, Failure::AttemptsExhausted);
    }

    /// 触及无进展或总尝试上限时，若服务端 `Retry-After` 超出剩余等待预算则必须返回 `WaitBudget`；
    /// 在预算内则保留 `retry_after`，避免上层正式重领时提前重发请求。
    #[test]
    fn budget_exhaustion_preserves_server_retry_after_and_enforces_wait_budget() {
        let base = Duration::from_millis(1);
        let mut state = RetryState::new(0);
        for attempt in 1..MAX_NO_PROGRESS {
            state.attempts = attempt;
            state
                .failed(
                    Failure::HttpStatus(500),
                    0,
                    Some(Duration::from_secs(2)),
                    base,
                )
                .unwrap();
        }
        // 第 3 次无进展失败携带有效 Retry-After: 2，错误必须保留 2 秒延迟供重领遵守。
        state.attempts = MAX_NO_PROGRESS;
        let no_progress = state
            .failed(
                Failure::HttpStatus(500),
                0,
                Some(Duration::from_secs(2)),
                base,
            )
            .unwrap_err();
        assert_eq!(no_progress.stage, Stage::Retry);
        assert_eq!(no_progress.failure, Failure::NoProgress);
        assert_eq!(no_progress.retry_after, Some(Duration::from_secs(2)));

        // 第 3 次无进展失败若携带超过累计等待预算的 Retry-After: 601，必须按 WaitBudget 直接终止。
        let mut over = RetryState::new(0);
        for attempt in 1..MAX_NO_PROGRESS {
            over.attempts = attempt;
            over.failed(Failure::HttpStatus(500), 0, None, base)
                .unwrap();
        }
        over.attempts = MAX_NO_PROGRESS;
        let wait_budget = over
            .failed(
                Failure::HttpStatus(500),
                0,
                Some(Duration::from_secs(601)),
                base,
            )
            .unwrap_err();
        assert_eq!(wait_budget.stage, Stage::Retry);
        assert_eq!(wait_budget.failure, Failure::WaitBudget);
    }

    /// HLS 切换到同一逻辑区间的下一健康分段时，只重置单段尝试次数，必须保留累计等待预算。
    #[test]
    fn reset_segment_preserves_cumulative_wait_budget() {
        let mut state = RetryState::new(0);
        state.attempts = 2;
        state.no_progress = 2;
        state.waited = Duration::from_secs(2);
        state.last_failure = Some(Failure::HttpStatus(500));
        state.reset_segment(4096);
        assert_eq!(state.attempts, 0);
        assert_eq!(state.no_progress, 0);
        assert_eq!(state.waited, Duration::from_secs(2));
        state.attempts = 1;
        let err = state
            .failed(
                Failure::HttpStatus(500),
                4096,
                Some(Duration::from_secs(599)),
                Duration::from_millis(250),
            )
            .unwrap_err();
        assert_eq!(err.stage, Stage::Retry);
        assert_eq!(err.failure, Failure::WaitBudget);
    }
}
