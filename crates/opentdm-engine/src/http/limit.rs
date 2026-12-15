use super::types::*;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::oneshot, time::Instant};
use tokio_util::sync::CancellationToken;

pub const GLOBAL_LIMIT: usize = 64;
pub const HOST_LIMIT: usize = 36;
pub const CONTROL_RESERVE: usize = 4;
pub const MAX_WAITERS: usize = 6 * 48;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RequestClass {
    Data,
    Control,
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub automatic: bool,
    pub host: u8,
    pub service: u8,
    pub account: u8,
    pub task: u8,
    pub mechanical: bool,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            automatic: true,
            host: (HOST_LIMIT - CONTROL_RESERVE) as u8,
            service: 56,
            account: 48,
            task: 48,
            mechanical: false,
        }
    }
}
struct Scope {
    task: String,
    cloud: Option<(String, String)>,
    mechanical: bool,
}
struct Entry {
    host: String,
    class: RequestClass,
    scope: Option<Arc<Scope>>,
}
struct Waiter {
    id: u64,
    entry: Entry,
    ready: oneshot::Sender<()>,
}
#[derive(Default)]
struct State {
    next: u64,
    active: HashMap<u64, Entry>,
    waiting: VecDeque<Waiter>,
    limits: Limits,
    feedback: HashMap<String, Feedback>,
    cooldown: HashMap<(String, String), (Instant, Duration)>,
    grants: u64,
}
struct Feedback {
    priority: u8,
    window: u8,
    speed: u64,
    errors: u16,
    pressure: bool,
    playback: bool,
}
impl Feedback {
    fn new(priority: u8) -> Self {
        Self {
            priority,
            window: 12,
            speed: 0,
            errors: 0,
            pressure: false,
            playback: false,
        }
    }
    fn sample(&mut self, speed: u64, retries: u8) {
        if self.pressure || retries > 0 || self.errors > 0 {
            self.window = (self.window / 2).max(1);
        } else if speed > 0 {
            if speed < self.speed / 2 {
                self.window = self.window.saturating_sub(2).max(1);
            } else {
                self.window = (self.window + 4).min(48);
            }
        }
        self.speed = speed;
        self.errors = 0;
        self.pressure = false;
    }
}
#[derive(Clone, Default)]
pub struct RequestLimiter {
    state: Arc<Mutex<State>>,
    scope: Option<Arc<Scope>>,
    timer: Arc<tokio::sync::Notify>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaSnapshot {
    pub active: usize,
    pub data: usize,
    pub waiting: usize,
    pub hosts: usize,
}
pub(crate) struct Permit {
    limiter: RequestLimiter,
    id: u64,
}
impl RequestLimiter {
    pub fn configure(&self, limits: Limits) {
        let mut state = self.state.lock().unwrap();
        state.limits = limits;
        dispatch(&mut state);
    }
    pub fn scoped(
        &self,
        task: String,
        cloud: Option<(String, String)>,
        mechanical: bool,
        priority: u8,
    ) -> Self {
        self.state
            .lock()
            .unwrap()
            .feedback
            .insert(task.clone(), Feedback::new(priority));
        Self {
            state: self.state.clone(),
            timer: self.timer.clone(),
            scope: Some(Arc::new(Scope {
                task,
                cloud,
                mechanical,
            })),
        }
    }
    pub fn priority(&self, id: &str, priority: u8) {
        if let Some(f) = self.state.lock().unwrap().feedback.get_mut(id) {
            f.priority = priority;
        }
    }
    pub(crate) fn playback(&self, urgent: bool) {
        if let Some(scope) = &self.scope {
            if let Some(f) = self.state.lock().unwrap().feedback.get_mut(&scope.task) {
                f.playback = urgent;
            }
        }
    }
    pub(crate) fn pressure(&self) {
        if let Some(scope) = &self.scope {
            if let Some(f) = self.state.lock().unwrap().feedback.get_mut(&scope.task) {
                f.pressure = true;
            }
        }
    }
    pub fn sample(&self, id: &str, speed: u64, retries: u8) {
        let mut state = self.state.lock().unwrap();
        if let Some(f) = state.feedback.get_mut(id) {
            f.sample(speed, retries);
        }
        dispatch(&mut state);
    }
    pub fn finish(&self, id: &str) {
        self.state.lock().unwrap().feedback.remove(id);
    }
    /// 与区间预约分开计数，排队中的请求尚未获得正文额度。
    pub fn task_transfers(&self, id: &str) -> u8 {
        self.state
            .lock()
            .unwrap()
            .active
            .values()
            .filter(|entry| {
                entry.class == RequestClass::Data
                    && entry.scope.as_ref().is_some_and(|s| s.task == id)
            })
            .count() as u8
    }
    pub fn snapshot(&self) -> QuotaSnapshot {
        let state = self.state.lock().unwrap();
        let hosts: std::collections::HashSet<_> = state.active.values().map(|e| &e.host).collect();
        QuotaSnapshot {
            active: state.active.len(),
            data: state
                .active
                .values()
                .filter(|e| e.class == RequestClass::Data)
                .count(),
            waiting: state.waiting.len(),
            hosts: hosts.len(),
        }
    }
    pub(crate) fn error(&self) {
        if let Some(scope) = &self.scope {
            if let Some(feedback) = self.state.lock().unwrap().feedback.get_mut(&scope.task) {
                feedback.errors = feedback.errors.saturating_add(1);
            }
        }
    }
    pub(crate) async fn acquire(
        &self,
        host: String,
        class: RequestClass,
        cancel: &CancellationToken,
    ) -> Result<Permit> {
        let cancelled = || Error::new(Stage::Quota, Failure::Cancelled);
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let (ready, mut result) = oneshot::channel();
        let (permit, key) = {
            let mut state = self.state.lock().unwrap();
            let reserve = if class == RequestClass::Control {
                CONTROL_RESERVE
            } else {
                0
            };
            if state.waiting.len() >= MAX_WAITERS + reserve {
                return Err(Error::new(Stage::Quota, Failure::QueueFull));
            }
            let id = state.next;
            state.next = state
                .next
                .checked_add(1)
                .ok_or_else(|| Error::new(Stage::Quota, Failure::QueueFull))?;
            let entry = Entry {
                host: host.trim_end_matches('.').to_ascii_lowercase(),
                class,
                scope: self.scope.clone(),
            };
            let key = (class == RequestClass::Data).then(|| entry.cooldown_key());
            state.waiting.push_back(Waiter { id, entry, ready });
            dispatch(&mut state);
            (
                Permit {
                    limiter: self.clone(),
                    id,
                },
                key,
            )
        };
        // 令牌覆盖排队、重定向的一跳及整个响应。等待计时只在服务端要求退避时启用。
        loop {
            let updated = self.timer.notified();
            tokio::pin!(updated);
            // 先注册再读冷却，避免解锁后、进入 select! 前漏掉 backoff 的 notify_waiters。
            updated.as_mut().enable();
            let delay = key.as_ref().and_then(|key| {
                let state = self.state.lock().unwrap();
                if state.active.contains_key(&permit.id) {
                    return None;
                }
                state
                    .cooldown
                    .get(key)
                    .map(|(since, wait)| wait.saturating_sub(since.elapsed()))
            });
            if delay.is_some_and(|wait| wait > WAIT_BUDGET) {
                return Err(Error::new(Stage::Retry, Failure::WaitBudget));
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(cancelled()),
                _ = updated => continue,
                ready = &mut result => {
                    ready.map_err(|_| cancelled())?;
                    return Ok(permit);
                }
                _ = tokio::time::sleep(delay.unwrap_or_default()), if delay.is_some() => {
                    dispatch(&mut self.state.lock().unwrap());
                }
            }
        }
    }
}
impl Permit {
    /// 只有释放本次响应能让更高优先权/更少占用的其他任务取得进展，或本任务已经超窗时才重连。
    pub(crate) fn congested(&self) -> bool {
        let Some(scope) = &self.limiter.scope else {
            return false;
        };
        let state = self.limiter.state.lock().unwrap();
        let active = state
            .active
            .values()
            .filter(|entry| {
                entry.class == RequestClass::Data
                    && entry.scope.as_ref().is_some_and(|s| s.task == scope.task)
            })
            .count();
        if active > state.window(scope) {
            return true;
        }
        let Some(current) = state.active.get(&self.id) else {
            return false;
        };
        let current_rank = state.fair_rank(current, Some(self.id));
        state.waiting.iter().any(|w| {
            w.entry.class == RequestClass::Data
                && w.entry.scope.as_ref().is_some_and(|s| s.task != scope.task)
                && state.rank(&w.entry, Some(self.id)).is_some()
                // 排除唯一连接后双方都为零占用，仍需在传输量子边界轮转。
                // 已各有连接的任务保持严格比较，避免满载时反复重连。
                && state.fair_rank(&w.entry, Some(self.id)) < current_rank.max(2)
        })
    }
    pub(super) fn backoff(&self, wait: Duration) {
        let mut state = self.limiter.state.lock().unwrap();
        let entry = &state.active[&self.id];
        let key = entry.cooldown_key();
        // 保存相对时长，超预算的同组请求直接失败，超大 Retry-After 也不会溢出。
        let now = Instant::now();
        let remaining = state
            .cooldown
            .get(&key)
            .map_or(Duration::ZERO, |(since, delay)| {
                delay.saturating_sub(now - *since)
            });
        if wait > remaining {
            state.cooldown.insert(key, (now, wait));
            self.limiter.timer.notify_waiters();
        }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.limiter.state.lock().unwrap();
        let released = state.active.remove(&self.id);
        state.waiting.retain(|w| w.id != self.id);
        let previous = released
            .as_ref()
            .filter(|entry| entry.class == RequestClass::Data)
            .and_then(|entry| entry.scope.as_deref());
        dispatch_after_release(&mut state, previous);
    }
}
impl Entry {
    fn cooldown_key(&self) -> (String, String) {
        self.scope
            .as_ref()
            .and_then(|s| s.cloud.clone())
            .unwrap_or_else(|| (String::new(), self.host.clone()))
    }
}
impl State {
    fn window(&self, scope: &Scope) -> usize {
        let mut limit = self.limits.task;
        if self.limits.automatic {
            if let Some(f) = self.feedback.get(&scope.task) {
                limit = limit.min(f.window);
            }
            if scope.mechanical {
                limit = limit.min(4);
            }
        }
        if self.limits.mechanical {
            limit = limit.min(4);
        }
        limit.max(1) as usize
    }
    fn fair_rank(&self, entry: &Entry, exclude: Option<u64>) -> usize {
        let Some(scope) = &entry.scope else {
            return 1;
        };
        let task = self
            .active
            .iter()
            .filter(|(id, other)| {
                Some(**id) != exclude
                    && other.class == RequestClass::Data
                    && other.scope.as_ref().is_some_and(|s| s.task == scope.task)
            })
            .count();
        let weight = self.feedback.get(&scope.task).map_or(2, |f| {
            if f.playback {
                6
            } else {
                1 + f.priority.min(2) as usize
            }
        });
        1 + task * 6 / weight
    }
    fn rank(&self, entry: &Entry, exclude: Option<u64>) -> Option<usize> {
        let host = self.limits.host as usize;
        let mut same_host = 0;
        let mut host_data = 0;
        let mut data = 0;
        let mut task = 0;
        let mut service = 0;
        let mut account = 0;
        for (id, other) in &self.active {
            if Some(*id) == exclude {
                continue;
            }
            let same = other.host == entry.host;
            same_host += usize::from(same);
            if other.class == RequestClass::Control {
                continue;
            }
            data += 1;
            host_data += usize::from(same);
            if let (Some(a), Some(b)) = (&entry.scope, &other.scope) {
                task += usize::from(a.task == b.task);
                if let (Some((s, u)), Some((t, v))) = (&a.cloud, &b.cloud) {
                    service += usize::from(s == t);
                    account += usize::from(s == t && u == v);
                }
            }
        }
        if same_host >= host + CONTROL_RESERVE {
            return None;
        }
        if entry.class == RequestClass::Control {
            return Some(0);
        }
        if data >= GLOBAL_LIMIT - CONTROL_RESERVE
            || host_data >= host
            || (!self.cooldown.is_empty() && self.cooldown.contains_key(&entry.cooldown_key()))
        {
            return None;
        }
        if let Some(scope) = &entry.scope {
            if task >= self.window(scope)
                || service >= self.limits.service as usize
                || account >= self.limits.account as usize
            {
                return None;
            }
            let weight = self.feedback.get(&scope.task).map_or(2, |f| {
                if f.playback {
                    6
                } else {
                    1 + f.priority.min(2) as usize
                }
            });
            // 先补空任务。每八次按到达顺序授予一次，避免持续高优先级请求饿死旧请求。
            if !self.grants.is_multiple_of(8) {
                return Some(1 + task * 6 / weight);
            }
        }
        Some(1)
    }
}
fn dispatch(state: &mut State) {
    dispatch_after_release(state, None);
}

/// 空任务同分时先把刚释放的额度交给另一任务，避免原任务的排队区间立即抢回。
fn dispatch_after_release(state: &mut State, mut previous: Option<&Scope>) {
    state
        .cooldown
        .retain(|_, (since, wait)| since.elapsed() < *wait);
    while state.active.len() < GLOBAL_LIMIT {
        let Some((index, _)) = state
            .waiting
            .iter()
            .enumerate()
            .filter_map(|(index, w)| state.rank(&w.entry, None).map(|rank| (index, rank)))
            .min_by_key(|(index, rank)| {
                let entry = &state.waiting[*index].entry;
                let same_task = previous.zip(entry.scope.as_deref())
                    .is_some_and(|(old, new)| old.task == new.task);
                (*rank, *rank == 1 && !state.grants.is_multiple_of(8) && same_task)
            })
        else {
            break;
        };
        let waiter = state.waiting.remove(index).unwrap();
        previous = None;
        state.grants = state.grants.wrapping_add(1);
        state.active.insert(waiter.id, waiter.entry);
        let _ = waiter.ready.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RequestClass::{Control, Data};

    #[tokio::test]
    async fn single_slot_rotates_between_playback_and_ordinary_tasks() {
        for (host, service, account) in [(1, 4, 4), (4, 1, 4), (4, 4, 1)] {
            let pool = RequestLimiter::default();
            pool.configure(Limits {
                host,
                service,
                account,
                ..Default::default()
            });
            let cloud = Some(("drive".into(), "user".into()));
            let normal = pool.scoped("normal".into(), cloud.clone(), false, 1);
            let playing = pool.scoped("playing".into(), cloud, false, 2);
            playing.playback(true);
            let cancel = CancellationToken::new();
            for (owner, waiting) in [(&normal, &playing), (&playing, &normal)] {
                let permit = owner.acquire("h".into(), Data, &cancel).await.unwrap();
                let sibling = owner.acquire("h".into(), Data, &cancel);
                tokio::pin!(sibling);
                assert!(futures_util::poll!(&mut sibling).is_pending());
                let next = waiting.acquire("h".into(), Data, &cancel);
                tokio::pin!(next);
                assert!(futures_util::poll!(&mut next).is_pending());
                assert!(permit.congested());
                drop(permit);
                assert!(futures_util::poll!(&mut sibling).is_pending());
                assert!(futures_util::poll!(&mut next).is_ready());
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn scheduling_shared_cloud_pools_release_and_respect_retry_after() {
        let pool = RequestLimiter::default();
        pool.configure(Limits {
            service: 3,
            account: 2,
            host: 2,
            task: 1,
            ..Default::default()
        });
        let scoped = |id: &str, service: &str, account: &str| {
            pool.scoped(id.into(), Some((service.into(), account.into())), false, 1)
        };
        let a = scoped("a", "uc", "one");
        let b = scoped("b", "uc", "one");
        let c = scoped("c", "uc", "two");
        let d = scoped("d", "uc", "two");
        let e = scoped("e", "uc", "one");
        let other = scoped("f", "aliyun", "one");
        let cancel = CancellationToken::new();
        let first = a.acquire("host".into(), Data, &cancel).await.unwrap();
        let second = b.acquire("host".into(), Data, &cancel).await.unwrap();
        let blocked = |limiter: RequestLimiter, host: &str| {
            let host = host.to_string();
            let token = cancel.clone();
            tokio::spawn(async move { limiter.acquire(host, Data, &token).await })
        };
        let by_task = blocked(a.clone(), "two");
        let by_account = blocked(e, "two");
        let by_host = blocked(other, "HOST.");
        let third = c.acquire("two".into(), Data, &cancel).await.unwrap();
        let by_service = blocked(d, "three");
        tokio::task::yield_now().await;
        let ctrl = a.acquire("host".into(), Control, &cancel).await.unwrap();
        assert_eq!(
            pool.snapshot(),
            QuotaSnapshot {
                active: 4,
                data: 3,
                hosts: 2,
                waiting: 4
            }
        );
        first.backoff(Duration::from_secs(3));
        drop(first);
        let fourth = by_service.await.unwrap().unwrap();
        let fifth = by_host.await.unwrap().unwrap();
        drop((second, third, fourth, fifth, ctrl));
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(pool.snapshot().waiting, 2);
        tokio::time::advance(Duration::from_secs(1)).await;
        drop(by_account.await.unwrap().unwrap());
        drop(by_task.await.unwrap().unwrap());
        assert_eq!(pool.snapshot().active, 0);
        assert_eq!(pool.snapshot().waiting, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn scheduling_long_retry_after_rejects_waiters_without_blocking_other_hosts() {
        let pool = RequestLimiter::default();
        let cancel = CancellationToken::new();
        let first = pool.acquire("a".into(), Data, &cancel).await.unwrap();
        first.backoff(Duration::from_secs(1201));
        drop(first);
        tokio::time::advance(WAIT_BUDGET).await;
        let rejected = pool.acquire("a".into(), Data, &cancel).await;
        assert_eq!(rejected.err().unwrap().failure, Failure::WaitBudget);
        drop(pool.acquire("b".into(), Data, &cancel).await.unwrap());
        assert_eq!(pool.snapshot().waiting, 0);
        tokio::time::advance(Duration::from_secs(601)).await;
        drop(pool.acquire("a".into(), Data, &cancel).await.unwrap());
    }

    #[tokio::test]
    async fn media_buffered_returns_next_slot_to_ordinary_download() {
        let pool = RequestLimiter::default();
        pool.configure(Limits {
            host: 3,
            ..Default::default()
        });
        let low = pool.scoped("low".into(), None, false, 0);
        let normal = pool.scoped("normal".into(), None, false, 1);
        let cancel = CancellationToken::new();
        let _base = low.acquire("h".into(), Data, &cancel).await.unwrap();
        let _ordinary = normal.acquire("h".into(), Data, &cancel).await.unwrap();
        let spare = pool.acquire("h".into(), Data, &cancel).await.unwrap();
        let first = normal.acquire("h".into(), Data, &cancel);
        let focused = low.acquire("h".into(), Data, &cancel);
        tokio::pin!(first, focused);
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(futures_util::poll!(&mut focused).is_pending());
        low.playback(true);
        drop(spare);
        let active = futures_util::poll!(&mut focused).map(|p| p.unwrap());
        assert!(active.is_ready());
        low.playback(false);
        let again = low.acquire("h".into(), Data, &cancel);
        tokio::pin!(again);
        assert!(futures_util::poll!(&mut again).is_pending());
        drop(active);
        assert!(futures_util::poll!(&mut first).is_ready());
        assert_eq!(pool.state.lock().unwrap().feedback["low"].priority, 0);
    }

    #[tokio::test]
    async fn scheduling_ordinary_progress_and_adaptive_window() {
        let pool = RequestLimiter::default();
        let fast = pool.scoped("high".into(), None, false, 2);
        let normal = pool.scoped("normal".into(), None, false, 1);
        let disk = pool.scoped("disk".into(), None, true, 0);
        let window =
            |p: &RequestLimiter| pool.state.lock().unwrap().window(p.scope.as_ref().unwrap());
        assert_eq!(window(&disk), 4);
        pool.sample("high", 1000, 0);
        assert_eq!(window(&fast), 16);
        pool.sample("high", 200, 0);
        assert_eq!(window(&fast), 14);
        fast.error();
        pool.sample("high", 200, 0);
        assert_eq!(window(&fast), 7);
        fast.pressure();
        pool.sample("high", 200, 0);
        assert_eq!(window(&fast), 3);
        pool.configure(Limits {
            host: 2,
            ..Default::default()
        });
        let cancel = CancellationToken::new();
        let first = fast.acquire("h".into(), Data, &cancel).await.unwrap();
        let second = fast.acquire("h".into(), Data, &cancel).await.unwrap();
        let high = fast.acquire("h".into(), Data, &cancel);
        let ordinary = normal.acquire("h".into(), Data, &cancel);
        tokio::pin!(high, ordinary);
        assert!(futures_util::poll!(&mut high).is_pending());
        assert!(futures_util::poll!(&mut ordinary).is_pending());
        let unrelated = fast
            .acquire("elsewhere".into(), Data, &cancel)
            .await
            .unwrap();
        assert_eq!(pool.task_transfers("high"), 3);
        assert_eq!(pool.task_transfers("normal"), 0);
        assert!(!unrelated.congested());
        assert!(first.congested());
        drop(unrelated);
        drop(first);
        assert!(futures_util::poll!(&mut high).is_pending());
        let permit = ordinary.await.unwrap();
        cancel.cancel();
        assert_eq!(high.await.err().unwrap().failure, Failure::Cancelled);
        drop((permit, second));
        assert_eq!(pool.snapshot().active, 0);
        assert_eq!(pool.snapshot().waiting, 0);
    }
}
