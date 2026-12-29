use super::types::*;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{sync::oneshot, time::Instant};
use tokio_util::sync::CancellationToken;

pub const GLOBAL_LIMIT: usize = 64;
pub const HOST_LIMIT: usize = 36;
pub const CONTROL_RESERVE: usize = 4;
pub const MAX_WAITERS: usize = 6 * 48;

const LADDER: [u8; 10] = [1, 2, 4, 6, 8, 12, 16, 24, 32, 48];
const WARMUP_TICKS: u8 = 4;
const OBSERVE_TICKS: u8 = 6;
const REPROBE_TICKS: u16 = 90;
const MAX_ADJUSTMENTS: usize = 32;

/// 按预设阶梯向上选取下一个探索并发档位，且不超过有效上限 `cap`。
fn step_up(current: u8, cap: u8) -> u8 {
    LADDER
        .iter()
        .copied()
        .find(|&n| n > current)
        .unwrap_or(cap)
        .min(cap)
        .max(1)
}
/// 按预设阶梯向下回退一个并发档位，最低保持 1 路并发。
fn step_down(current: u8) -> u8 {
    LADDER
        .iter()
        .copied()
        .rev()
        .find(|&n| n < current)
        .unwrap_or(1)
}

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

/// 单任务的自适应并发档案：区分来源类型、文件规模与用户并发上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskProfile {
    pub task_cap: u8,
    pub initial_window: u8,
    pub cloud: bool,
}
impl Default for TaskProfile {
    fn default() -> Self {
        Self {
            task_cap: 48,
            initial_window: 12,
            cloud: false,
        }
    }
}
impl TaskProfile {
    /// 按来源类型、文件大小与磁盘属性决定合理起步窗口，避免一刀切拖慢网盘或小文件。
    pub fn for_transfer(connections: u8, total_bytes: u64, cloud: bool, mechanical: bool) -> Self {
        let task_cap = connections.clamp(1, if cloud { 48 } else { 32 });
        let initial_window = if mechanical {
            task_cap.min(4)
        } else if cloud {
            task_cap.min(12)
        } else if total_bytes > 0 && total_bytes < 8 * 1024 * 1024 {
            task_cap.min(8)
        } else {
            task_cap.min(6)
        }
        .max(1);
        Self {
            task_cap,
            initial_window,
            cloud,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowReason {
    Initial,
    ExploreUp,
    NoGainRollback,
    DropRollback,
    ErrorBackoff,
    RateLimitBackoff,
    DiskPressure,
    Reprobe,
}
impl WindowReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::ExploreUp => "exploreUp",
            Self::NoGainRollback => "noGainRollback",
            Self::DropRollback => "dropRollback",
            Self::ErrorBackoff => "errorBackoff",
            Self::RateLimitBackoff => "rateLimitBackoff",
            Self::DiskPressure => "diskPressure",
            Self::Reprobe => "reprobe",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowAdjustment {
    pub elapsed_ms: u64,
    pub from: u8,
    pub to: u8,
    pub reason: WindowReason,
    pub speed_bps: u64,
}

/// 采样上下文：由调度层每 500ms 提供瞬时速度、退避中区间、未完成区间与限速目标。
#[derive(Clone, Copy, Debug, Default)]
pub struct SampleContext {
    pub speed: u64,
    pub retrying_ranges: u8,
    pub incomplete_ranges: u8,
    pub rate_limit_bps: u64,
}

/// 单任务在请求池层的内存诊断摘要，不含 URL、主机名或凭据。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskLimiterMetrics {
    pub current_window: u8,
    pub effective_cap: u8,
    pub active_connections: u8,
    pub peak_connections: u8,
    pub error_events: u64,
    pub status_429: u64,
    pub status_503: u64,
    pub disk_pressure_events: u64,
    pub slow_reconnects: u64,
    pub ttfb_count: u64,
    pub ttfb_total_ms: u64,
    pub ttfb_max_ms: u64,
    pub rate_limited: bool,
    pub adjustments: Vec<WindowAdjustment>,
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
    rate: Arc<AtomicU64>,
    opened_at: Instant,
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

#[derive(Clone, Copy, Debug)]
struct ObserveState {
    ticks_left: u8,
    sum: u128,
    count: u32,
    exploring_from: Option<(u8, u64)>,
    reprobing: bool,
}
#[derive(Clone, Copy, Debug)]
struct SettledState {
    ticks_left: u16,
    baseline_speed: u64,
    low_streak: u8,
}
#[derive(Clone, Copy, Debug)]
enum Phase {
    Warmup {
        ticks_left: u8,
        exploring_from: Option<(u8, u64)>,
    },
    Observe(ObserveState),
    Settled(SettledState),
    Cooldown {
        ticks_left: u8,
    },
}

struct Feedback {
    priority: u8,
    task_cap: u8,
    cloud: bool,
    mechanical: bool,
    window: u8,
    best_window: u8,
    best_speed: u64,
    phase: Phase,
    pending_errors: u16,
    pending_rate_limit: bool,
    last_retrying: u8,
    pressure: bool,
    playback: bool,
    started_at: Instant,
    peak_active: u8,
    error_events: u64,
    status_429: u64,
    status_503: u64,
    disk_pressure_events: u64,
    slow_reconnects: u64,
    ttfb_count: u64,
    ttfb_total_ms: u64,
    ttfb_max_ms: u64,
    rate_limited: bool,
    adjustments: VecDeque<WindowAdjustment>,
}
impl Feedback {
    fn new(priority: u8, profile: TaskProfile, cloud: bool, mechanical: bool) -> Self {
        let task_cap = profile.task_cap.clamp(1, 48);
        let initial = profile.initial_window.clamp(1, task_cap);
        Self {
            priority,
            task_cap,
            cloud: cloud || profile.cloud,
            mechanical,
            window: initial,
            best_window: initial,
            best_speed: 0,
            phase: Phase::Warmup {
                ticks_left: WARMUP_TICKS,
                exploring_from: None,
            },
            pending_errors: 0,
            pending_rate_limit: false,
            last_retrying: 0,
            pressure: false,
            playback: false,
            started_at: Instant::now(),
            peak_active: 0,
            error_events: 0,
            status_429: 0,
            status_503: 0,
            disk_pressure_events: 0,
            slow_reconnects: 0,
            ttfb_count: 0,
            ttfb_total_ms: 0,
            ttfb_max_ms: 0,
            rate_limited: false,
            adjustments: VecDeque::with_capacity(MAX_ADJUSTMENTS),
        }
    }
    /// 将自动并发窗口钳位更新到 `[1, cap]`，并在窗口真实变化时向环形诊断缓冲追加记录。
    fn set_window(&mut self, next: u8, cap: u8, reason: WindowReason, speed: u64) {
        let clamped = next.clamp(1, cap.max(1));
        if clamped == self.window {
            return;
        }
        let from = self.window;
        self.window = clamped;
        if self.adjustments.len() == MAX_ADJUSTMENTS {
            self.adjustments.pop_front();
        }
        self.adjustments.push_back(WindowAdjustment {
            elapsed_ms: self.started_at.elapsed().as_millis().min(u64::MAX as u128) as u64,
            from,
            to: clamped,
            reason,
            speed_bps: speed,
        });
    }
    /// 响应单次采样：先处理异常事件与冷静期推进，再按吞吐收益状态机决策扩容或回退。
    fn sample_with(&mut self, ctx: SampleContext, cap: u8, active: u8, quota_contended: bool) {
        let cap = cap.max(1);
        self.window = self.window.clamp(1, cap);
        self.best_window = self.best_window.clamp(1, cap);
        self.peak_active = self.peak_active.max(active);
        self.rate_limited = ctx.rate_limit_bps > 0;

        if self.handle_abnormal_events(ctx, cap) {
            return;
        }
        // 正在退避等待时暂停探索，但不重复降窗。
        if ctx.retrying_ranges > 0 {
            return;
        }
        // 冷静期必须独立推进，防止存在共享配额竞争时错误降窗后长期无法恢复。
        if let Phase::Cooldown { ticks_left } = self.phase {
            self.step_cooldown(ticks_left);
            return;
        }
        // 已触达用户限速目标（>= 90%）时停止无意义扩容。
        if ctx.rate_limit_bps > 0
            && ctx.speed.saturating_mul(100) >= ctx.rate_limit_bps.saturating_mul(90)
        {
            self.phase = Phase::Settled(SettledState {
                ticks_left: REPROBE_TICKS,
                baseline_speed: ctx.speed,
                low_streak: 0,
            });
            return;
        }
        // 下载收尾（未完成区间少于窗口）或真实共享配额争抢时，暂停探索和掉速误回退。
        let tail_phase = ctx.incomplete_ranges > 0 && ctx.incomplete_ranges < self.window;
        if tail_phase || quota_contended {
            return;
        }

        let can_explore_higher =
            self.window < cap && (active == 0 || active >= self.window.saturating_sub(1));
        match self.phase {
            Phase::Cooldown { .. } => {}
            Phase::Warmup {
                ticks_left,
                exploring_from,
            } => self.step_warmup(ticks_left, exploring_from),
            Phase::Observe(state) => self.step_observe(state, ctx, cap, active),
            Phase::Settled(state) => self.step_settled(state, ctx, cap, can_explore_higher),
        }
    }

    /// 清理暂存的异常／压力／限流信号；保留 `last_retrying` 作为比较基线，
    /// 避免手动切回自动模式时把存量退避误判为新增失败。
    fn clear_pending_signals(&mut self) {
        self.pending_errors = 0;
        self.pending_rate_limit = false;
        self.pressure = false;
    }
    /// 从手动模式切回自动模式时清理历史异常并重新进入预热期，保留当前窗口与退避基线，
    /// 同时清空历史最优吞吐纪录，避免旧网络环境纪录导致过度回退。
    fn reset_for_automatic(&mut self) {
        self.clear_pending_signals();
        self.best_window = self.window;
        self.best_speed = 0;
        self.phase = Phase::Warmup {
            ticks_left: WARMUP_TICKS,
            exploring_from: None,
        };
    }
    /// 处理 429/503、持续磁盘压力及新增失败事件；同一轮持续退避不重复扣窗。
    fn handle_abnormal_events(&mut self, ctx: SampleContext, cap: u8) -> bool {
        let new_retry_edge = ctx.retrying_ranges > self.last_retrying;
        self.last_retrying = ctx.retrying_ranges;
        let had_rate_limit = self.pending_rate_limit;
        let had_error = self.pending_errors > 0 || new_retry_edge;
        let had_pressure = self.pressure;
        self.pending_errors = 0;
        self.pending_rate_limit = false;
        self.pressure = false;

        if had_rate_limit {
            let next = (self.window / 2).max(1);
            self.set_window(next, cap, WindowReason::RateLimitBackoff, ctx.speed);
            self.phase = Phase::Cooldown { ticks_left: 16 };
            return true;
        }
        if had_pressure {
            let next = (self.window.saturating_mul(3) / 4)
                .min(step_down(self.window))
                .max(1);
            self.set_window(next, cap, WindowReason::DiskPressure, ctx.speed);
            self.phase = Phase::Cooldown { ticks_left: 12 };
            return true;
        }
        if had_error {
            let next = step_down(self.window);
            self.set_window(next, cap, WindowReason::ErrorBackoff, ctx.speed);
            self.phase = Phase::Cooldown { ticks_left: 10 };
            return true;
        }
        false
    }

    /// 异常回退后的冷静期倒计时，结束后转入观测期重新建立稳态基线。
    fn step_cooldown(&mut self, ticks_left: u8) {
        if ticks_left <= 1 {
            self.phase = Phase::Observe(ObserveState {
                ticks_left: OBSERVE_TICKS,
                sum: 0,
                count: 0,
                exploring_from: None,
                reprobing: false,
            });
        } else {
            self.phase = Phase::Cooldown {
                ticks_left: ticks_left - 1,
            };
        }
    }

    /// 调窗后的预热期，等待新增连接完成建连与 TCP 慢启动再开始吞吐采样。
    fn step_warmup(&mut self, ticks_left: u8, exploring_from: Option<(u8, u64)>) {
        if ticks_left <= 1 {
            self.phase = Phase::Observe(ObserveState {
                ticks_left: OBSERVE_TICKS,
                sum: 0,
                count: 0,
                exploring_from,
                reprobing: false,
            });
        } else {
            self.phase = Phase::Warmup {
                ticks_left: ticks_left - 1,
                exploring_from,
            };
        }
    }

    /// 稳态观测期：累计多周期平均吞吐，并依据收益阈值决定继续扩容、无增益回退或掉速回退。
    fn step_observe(&mut self, mut state: ObserveState, ctx: SampleContext, cap: u8, active: u8) {
        let can_explore_higher =
            self.window < cap && (active == 0 || active >= self.window.saturating_sub(1));
        if ctx.speed > 0 || active > 0 {
            state.sum += ctx.speed as u128;
            state.count += 1;
        }
        if state.ticks_left > 1 {
            state.ticks_left -= 1;
            self.phase = Phase::Observe(state);
            return;
        }
        if state.count == 0 {
            self.phase = Phase::Observe(ObserveState {
                ticks_left: OBSERVE_TICKS,
                sum: 0,
                count: 0,
                exploring_from: state.exploring_from,
                reprobing: state.reprobing,
            });
            return;
        }
        let avg = (state.sum / state.count as u128) as u64;
        if let Some((prev_window, prev_speed)) = state.exploring_from {
            let improved = (prev_speed == 0 && avg > 0)
                || avg.saturating_mul(100) >= prev_speed.saturating_mul(112);
            let flat = avg.saturating_mul(100) >= prev_speed.saturating_mul(90);
            if improved {
                if avg >= self.best_speed {
                    self.best_window = self.window;
                    self.best_speed = avg;
                }
                if can_explore_higher {
                    let prev = self.window;
                    let next = step_up(prev, cap);
                    self.set_window(next, cap, WindowReason::ExploreUp, avg);
                    self.phase = Phase::Warmup {
                        ticks_left: WARMUP_TICKS,
                        exploring_from: Some((prev, avg)),
                    };
                } else {
                    self.phase = Phase::Settled(SettledState {
                        ticks_left: REPROBE_TICKS,
                        baseline_speed: avg,
                        low_streak: 0,
                    });
                }
            } else if flat {
                // 吞吐增益不足 12%，回退至更低并发以减少连接开销与拥塞竞争。
                self.set_window(prev_window, cap, WindowReason::NoGainRollback, avg);
                self.phase = Phase::Settled(SettledState {
                    ticks_left: REPROBE_TICKS,
                    baseline_speed: prev_speed.max(avg),
                    low_streak: 0,
                });
            } else {
                // 扩容后吞吐明显下降，回退至历史最优并发并进入冷静期。
                let target = self.best_window.min(prev_window).clamp(1, cap);
                self.set_window(target, cap, WindowReason::DropRollback, avg);
                self.phase = Phase::Cooldown { ticks_left: 20 };
            }
            return;
        }
        if avg > 0 && avg >= self.best_speed {
            self.best_window = self.window;
            self.best_speed = avg;
        }
        if avg > 0 && can_explore_higher {
            let prev = self.window;
            let next = step_up(prev, cap);
            let reason = if state.reprobing {
                WindowReason::Reprobe
            } else {
                WindowReason::ExploreUp
            };
            self.set_window(next, cap, reason, avg);
            self.phase = Phase::Warmup {
                ticks_left: WARMUP_TICKS,
                exploring_from: Some((prev, avg)),
            };
        } else {
            self.phase = Phase::Settled(SettledState {
                ticks_left: REPROBE_TICKS,
                baseline_speed: avg,
                low_streak: 0,
            });
        }
    }

    /// 稳态运行期：容忍瞬时抖动，连续 4 周期大幅掉速才回退一档；满 45 秒后允许试探性重探。
    fn step_settled(
        &mut self,
        mut state: SettledState,
        ctx: SampleContext,
        cap: u8,
        can_explore_higher: bool,
    ) {
        if state.baseline_speed > 0 && ctx.speed < state.baseline_speed / 2 {
            state.low_streak = state.low_streak.saturating_add(1);
            if state.low_streak >= 4 {
                let next = step_down(self.window);
                self.set_window(next, cap, WindowReason::DropRollback, ctx.speed);
                self.phase = Phase::Cooldown { ticks_left: 12 };
                return;
            }
        } else {
            state.low_streak = 0;
        }
        if state.ticks_left <= 1 {
            if can_explore_higher {
                self.phase = Phase::Observe(ObserveState {
                    ticks_left: OBSERVE_TICKS,
                    sum: 0,
                    count: 0,
                    exploring_from: None,
                    reprobing: true,
                });
            } else {
                self.phase = Phase::Settled(SettledState {
                    ticks_left: REPROBE_TICKS,
                    baseline_speed: state.baseline_speed.max(ctx.speed),
                    low_streak: state.low_streak,
                });
            }
        } else {
            state.ticks_left -= 1;
            self.phase = Phase::Settled(state);
        }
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
    rate: Arc<AtomicU64>,
}
impl RequestLimiter {
    /// 更新全局／主机／网盘配额与自动并发开关；切回自动模式时重建各任务的预热基线。
    pub fn configure(&self, limits: Limits) {
        let mut state = self.state.lock().unwrap();
        let was_automatic = state.limits.automatic;
        state.limits = limits;
        // 从手动模式切换回自动模式时清理历史异常并重新预热建基线，保留当前窗口与退避基线。
        if !was_automatic && limits.automatic {
            for f in state.feedback.values_mut() {
                f.reset_for_automatic();
            }
        }
        dispatch(&mut state);
    }
    /// 按默认并发档案为任务建立受控请求池作用域。
    pub fn scoped(
        &self,
        task: String,
        cloud: Option<(String, String)>,
        mechanical: bool,
        priority: u8,
    ) -> Self {
        self.scoped_with(
            task,
            cloud.clone(),
            mechanical,
            priority,
            TaskProfile {
                cloud: cloud.is_some(),
                ..TaskProfile::default()
            },
        )
    }
    /// 按指定并发档案（任务上限、起步窗口与来源类型）为任务建立受控请求池作用域。
    pub fn scoped_with(
        &self,
        task: String,
        cloud: Option<(String, String)>,
        mechanical: bool,
        priority: u8,
        profile: TaskProfile,
    ) -> Self {
        self.state.lock().unwrap().feedback.insert(
            task.clone(),
            Feedback::new(priority, profile, cloud.is_some(), mechanical),
        );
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
    /// 返回当前作用域的有效并发窗口上限（供按需拆分与诊断统一使用，纳入主机/服务/账号约束）；
    /// 未绑定任务作用域时返回 `None`。
    pub fn effective_window(&self) -> Option<usize> {
        let scope = self.scope.as_ref()?;
        let state = self.state.lock().unwrap();
        let win = state.window(scope);
        let cap = state
            .feedback
            .get(&scope.task)
            .map_or(win, |f| state.effective_cap_for(f) as usize);
        Some(win.min(cap).max(1))
    }
    /// 读取指定任务的内存诊断指标。
    pub fn task_metrics(&self, id: &str) -> Option<TaskLimiterMetrics> {
        let state = self.state.lock().unwrap();
        let f = state.feedback.get(id)?;
        let active = state
            .active
            .values()
            .filter(|entry| {
                entry.class == RequestClass::Data
                    && entry.scope.as_ref().is_some_and(|s| s.task == id)
            })
            .count() as u8;
        let effective_cap = state.effective_cap_for(f);
        let current_window = if state.limits.automatic {
            f.window.min(effective_cap)
        } else {
            effective_cap
        };
        Some(TaskLimiterMetrics {
            current_window,
            effective_cap,
            active_connections: active,
            peak_connections: f.peak_active.max(active),
            error_events: f.error_events,
            status_429: f.status_429,
            status_503: f.status_503,
            disk_pressure_events: f.disk_pressure_events,
            slow_reconnects: f.slow_reconnects,
            ttfb_count: f.ttfb_count,
            ttfb_total_ms: f.ttfb_total_ms,
            ttfb_max_ms: f.ttfb_max_ms,
            rate_limited: f.rate_limited,
            adjustments: f.adjustments.iter().copied().collect(),
        })
    }
    /// 读取当前作用域关联任务的内存诊断指标。
    pub fn scoped_metrics(&self) -> Option<TaskLimiterMetrics> {
        let scope = self.scope.as_ref()?;
        self.task_metrics(&scope.task)
    }
    /// 动态调整指定任务的调度权重优先级。
    pub fn priority(&self, id: &str, priority: u8) {
        if let Some(f) = self.state.lock().unwrap().feedback.get_mut(id) {
            f.priority = priority;
        }
    }
    /// 标记或解除内置播放器的紧急缓冲提权。
    pub(crate) fn playback(&self, urgent: bool) {
        if let Some(scope) = &self.scope {
            if let Some(f) = self.state.lock().unwrap().feedback.get_mut(&scope.task) {
                f.playback = urgent;
            }
        }
    }
    /// 上报持续磁盘写入或同步压力事件，促使自动并发降档保护内存与响应性。
    pub(crate) fn pressure(&self) {
        if let Some(scope) = &self.scope {
            if let Some(f) = self.state.lock().unwrap().feedback.get_mut(&scope.task) {
                f.pressure = true;
                f.disk_pressure_events = f.disk_pressure_events.saturating_add(1);
            }
        }
    }
    /// 记录本任务触发的一次主动慢连接重连事件到内存诊断统计。
    pub fn record_slow_reconnect(&self) {
        if let Some(scope) = &self.scope {
            if let Some(f) = self.state.lock().unwrap().feedback.get_mut(&scope.task) {
                f.slow_reconnects = f.slow_reconnects.saturating_add(1);
            }
        }
    }
    /// 记录单次数据请求从发起到收到响应头的首字节等待耗时（TTFB）。
    pub(crate) fn record_ttfb(&self, elapsed: Duration) {
        if let Some(scope) = &self.scope {
            if let Some(f) = self.state.lock().unwrap().feedback.get_mut(&scope.task) {
                let ms = elapsed.as_millis().min(u64::MAX as u128) as u64;
                f.ttfb_count = f.ttfb_count.saturating_add(1);
                f.ttfb_total_ms = f.ttfb_total_ms.saturating_add(ms);
                f.ttfb_max_ms = f.ttfb_max_ms.max(ms);
            }
        }
    }
    /// 记录服务端限流／过载状态码（429 / 503）并触发自动并发退避。
    pub(crate) fn http_status(&self, status: u16) {
        if let Some(scope) = &self.scope {
            if let Some(f) = self.state.lock().unwrap().feedback.get_mut(&scope.task) {
                if status == 429 {
                    f.status_429 = f.status_429.saturating_add(1);
                    f.pending_rate_limit = true;
                } else if status == 503 {
                    f.status_503 = f.status_503.saturating_add(1);
                    f.pending_rate_limit = true;
                }
            }
        }
    }
    /// 以默认采样上下文向自动调度器喂入一次速度与退避观测。
    pub fn sample(&self, id: &str, speed: u64, retries: u8) {
        self.sample_with(
            id,
            SampleContext {
                speed,
                retrying_ranges: retries,
                incomplete_ranges: 0,
                rate_limit_bps: 0,
            },
        );
    }
    /// 向自动调度器喂入完整采样上下文（速度、退避数、未完成区间数与限速目标）并重新派发等待队列。
    pub fn sample_with(&self, id: &str, ctx: SampleContext) {
        let mut state = self.state.lock().unwrap();
        let active = state
            .active
            .values()
            .filter(|entry| {
                entry.class == RequestClass::Data
                    && entry.scope.as_ref().is_some_and(|s| s.task == id)
            })
            .count() as u8;
        let quota_contended = state.quota_contended(id);
        let cap = state
            .feedback
            .get(id)
            .map(|f| state.effective_cap_for(f))
            .unwrap_or(1);
        let automatic = state.limits.automatic;
        if let Some(f) = state.feedback.get_mut(id) {
            if automatic {
                f.sample_with(ctx, cap, active, quota_contended);
            } else {
                // 手动模式下不执行自动调窗，同时清空异常标记避免切回自动模式时继承历史状态。
                f.clear_pending_signals();
                f.last_retrying = ctx.retrying_ranges;
                f.peak_active = f.peak_active.max(active);
                f.rate_limited = ctx.rate_limit_bps > 0;
            }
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
                feedback.pending_errors = feedback.pending_errors.saturating_add(1);
                feedback.error_events = feedback.error_events.saturating_add(1);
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
            let rate = Arc::new(AtomicU64::new(0));
            let entry = Entry {
                host: host.trim_end_matches('.').to_ascii_lowercase(),
                class,
                scope: self.scope.clone(),
                rate: rate.clone(),
                opened_at: Instant::now(),
            };
            let key = (class == RequestClass::Data).then(|| entry.cooldown_key());
            state.waiting.push_back(Waiter { id, entry, ready });
            dispatch(&mut state);
            (
                Permit {
                    limiter: self.clone(),
                    id,
                    rate,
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
    /// 上报本连接的近期传输速率（字节/秒），用于缩窗时定向释放低收益连接而非牺牲快连接。
    pub(crate) fn report_rate(&self, bps: u64) {
        self.rate.store(bps, Ordering::Relaxed);
    }
    /// 只有释放本次响应能让更高优先权/更少占用的其他任务取得进展，或本任务超窗且本连接属于最慢的若干条时才重连。
    pub(crate) fn congested(&self) -> bool {
        let Some(scope) = &self.limiter.scope else {
            return false;
        };
        let state = self.limiter.state.lock().unwrap();
        let window = state.window(scope);
        let mut peers: Vec<(u64, u64, bool)> = state
            .active
            .iter()
            .filter(|(_, entry)| {
                entry.class == RequestClass::Data
                    && entry.scope.as_ref().is_some_and(|s| s.task == scope.task)
            })
            .map(|(id, entry)| {
                let rate = entry.rate.load(Ordering::Relaxed);
                let warmed = rate > 0 || entry.opened_at.elapsed() >= Duration::from_secs(1);
                (*id, rate, warmed)
            })
            .collect();
        if peers.len() > window {
            let excess = peers.len() - window;
            // 优先在已测速/已预热连接中按速率升序淘汰最慢的 excess 条，保留快连接不断流。
            peers.sort_by_key(|&(id, rate, warmed)| (!warmed, rate, id));
            if peers.iter().take(excess).any(|&(id, _, _)| id == self.id) {
                return true;
            }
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
    /// 仅当本任务自身有数据请求在排队且确实因其他任务占满共享配额（全局、同主机或同网盘服务／账号）受阻时，
    /// 才判定为存在真实配额竞争；不同主机且未撞全局上限的多任务并存不会冻结自动探索。
    fn quota_contended(&self, id: &str) -> bool {
        let total_data = self
            .active
            .values()
            .filter(|e| e.class == RequestClass::Data)
            .count();
        let has_other_data = self.active.values().any(|e| {
            e.class == RequestClass::Data && e.scope.as_ref().is_some_and(|s| s.task != id)
        });
        if !has_other_data {
            return false;
        }
        self.waiting.iter().any(|w| {
            if w.entry.class != RequestClass::Data {
                return false;
            }
            let Some(scope) = w.entry.scope.as_deref() else {
                return false;
            };
            if scope.task != id {
                return false;
            }
            // 本任务尚未达到自身窗口，却仍排在等待队列里，检查是否被其他任务挤占了共享配额。
            let own_active = self
                .active
                .values()
                .filter(|e| {
                    e.class == RequestClass::Data && e.scope.as_ref().is_some_and(|s| s.task == id)
                })
                .count();
            if own_active >= self.window(scope) {
                return false;
            }
            if total_data >= GLOBAL_LIMIT - CONTROL_RESERVE {
                return true;
            }
            let mut host_other = 0;
            let mut host_total = 0;
            let mut service_other = 0;
            let mut service_total = 0;
            let mut account_other = 0;
            let mut account_total = 0;
            for other in self.active.values() {
                if other.class != RequestClass::Data {
                    continue;
                }
                let is_other = other.scope.as_ref().is_some_and(|s| s.task != id);
                if other.host == w.entry.host {
                    host_total += 1;
                    host_other += usize::from(is_other);
                }
                if let (Some((s, u)), Some((t, v))) = (
                    &scope.cloud,
                    other.scope.as_ref().and_then(|o| o.cloud.as_ref()),
                ) {
                    if s == t {
                        service_total += 1;
                        service_other += usize::from(is_other);
                        if u == v {
                            account_total += 1;
                            account_other += usize::from(is_other);
                        }
                    }
                }
            }
            (host_other > 0 && host_total >= self.limits.host as usize)
                || (service_other > 0 && service_total >= self.limits.service as usize)
                || (account_other > 0 && account_total >= self.limits.account as usize)
        })
    }
    /// 计算任务本身的有效上限（不含单主机约束，以便多主机任务在 `rank()` 中仍可跨主机并发）。
    fn task_cap_of(&self, f: &Feedback) -> u8 {
        let mut limit = self.limits.task.min(f.task_cap);
        if f.cloud {
            limit = limit.min(self.limits.service).min(self.limits.account);
        }
        if (self.limits.automatic && f.mechanical) || self.limits.mechanical {
            limit = limit.min(4);
        }
        limit.max(1)
    }
    /// 计算任务的持久有效并发上限：在任务上限基础上对单主机协议叠加 `host` 约束，
    /// 供诊断与按需拆分统一使用，不依赖当前活跃连接。
    fn effective_cap_for(&self, f: &Feedback) -> u8 {
        let mut limit = self.task_cap_of(f);
        if !f.cloud {
            limit = limit.min(self.limits.host);
        }
        limit.max(1)
    }
    /// 返回作用域当前生效的并发窗口（自动调度取反馈窗口，手动模式取有效并发上限）。
    fn window(&self, scope: &Scope) -> usize {
        if let Some(f) = self.feedback.get(&scope.task) {
            let cap = self.task_cap_of(f);
            let limit = if self.limits.automatic {
                cap.min(f.window)
            } else {
                cap
            };
            return limit.max(1) as usize;
        }
        let mut limit = self.limits.task;
        if scope.cloud.is_some() {
            limit = limit.min(self.limits.service).min(self.limits.account);
        }
        if (self.limits.automatic && scope.mechanical) || self.limits.mechanical {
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
                let same_task = previous
                    .zip(entry.scope.as_deref())
                    .is_some_and(|(old, new)| old.task == new.task);
                (
                    *rank,
                    *rank == 1 && !state.grants.is_multiple_of(8) && same_task,
                )
            })
        else {
            break;
        };
        let waiter = state.waiting.remove(index).unwrap();
        previous = None;
        state.grants = state.grants.wrapping_add(1);
        let mut entry = waiter.entry;
        entry.opened_at = Instant::now();
        let task_id = (entry.class == RequestClass::Data)
            .then(|| entry.scope.as_ref().map(|s| s.task.clone()))
            .flatten();
        state.active.insert(waiter.id, entry);
        if let Some(task_id) = task_id {
            let active = state
                .active
                .values()
                .filter(|e| {
                    e.class == RequestClass::Data
                        && e.scope.as_ref().is_some_and(|s| s.task == task_id)
                })
                .count() as u8;
            if let Some(f) = state.feedback.get_mut(&task_id) {
                f.peak_active = f.peak_active.max(active);
            }
        }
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
        let profile = TaskProfile {
            task_cap: 16,
            initial_window: 6,
            cloud: false,
        };
        let fast = pool.scoped_with("high".into(), None, false, 2, profile);
        let normal = pool.scoped("normal".into(), None, false, 1);
        let disk = pool.scoped("disk".into(), None, true, 0);
        let window =
            |p: &RequestLimiter| pool.state.lock().unwrap().window(p.scope.as_ref().unwrap());
        assert_eq!(window(&disk), 4);
        assert_eq!(window(&fast), 6);

        // 预热 4 tick + 观测 6 tick 后，吞吐有效则探索升窗至 8。
        for _ in 0..10 {
            pool.sample("high", 1_000_000, 0);
        }
        assert_eq!(window(&fast), 8);

        // 升至 8 后吞吐显著提升（+30%），继续探索升至 12。
        for _ in 0..10 {
            pool.sample("high", 1_300_000, 0);
        }
        assert_eq!(window(&fast), 12);

        // 升至 12 后吞吐基本持平（+2%），自动回退到收益接近的较低并发 8。
        for _ in 0..10 {
            pool.sample("high", 1_326_000, 0);
        }
        assert_eq!(window(&fast), 8);

        // 持续处于同一轮退避（retries 维持 1）只降窗一次，不会每个 500ms tick 重复腰斩。
        pool.sample("high", 1_000_000, 1);
        let after_first_retry = window(&fast);
        assert_eq!(after_first_retry, 6);
        for _ in 0..5 {
            pool.sample("high", 1_000_000, 1);
        }
        assert_eq!(window(&fast), after_first_retry);

        // 磁盘压力与 429 明确降窗，且记录到内存诊断。
        fast.pressure();
        pool.sample("high", 500_000, 0);
        assert!(window(&fast) < after_first_retry);
        fast.http_status(429);
        pool.sample("high", 500_000, 0);
        let metrics = pool.task_metrics("high").unwrap();
        assert_eq!(metrics.status_429, 1);
        assert_eq!(metrics.disk_pressure_events, 1);
        assert_eq!(metrics.effective_cap, 16);
        assert!(metrics.current_window <= 16);

        // 跨任务公平轮转约束保持不变（使用窗口充足的新任务实例验证）。
        let fair = pool.scoped_with(
            "fair".into(),
            None,
            false,
            2,
            TaskProfile {
                task_cap: 16,
                initial_window: 6,
                cloud: false,
            },
        );
        pool.configure(Limits {
            host: 2,
            ..Default::default()
        });
        let cancel = CancellationToken::new();
        let first = fair.acquire("h".into(), Data, &cancel).await.unwrap();
        let second = fair.acquire("h".into(), Data, &cancel).await.unwrap();
        let high = fair.acquire("h".into(), Data, &cancel);
        let ordinary = normal.acquire("h".into(), Data, &cancel);
        tokio::pin!(high, ordinary);
        assert!(futures_util::poll!(&mut high).is_pending());
        assert!(futures_util::poll!(&mut ordinary).is_pending());
        let unrelated = fair
            .acquire("elsewhere".into(), Data, &cancel)
            .await
            .unwrap();
        assert_eq!(pool.task_transfers("fair"), 3);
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

    #[tokio::test]
    async fn window_never_exceeds_task_cap_and_shrink_releases_slowest_only() {
        let pool = RequestLimiter::default();
        let task = pool.scoped_with(
            "capped".into(),
            None,
            false,
            1,
            TaskProfile {
                task_cap: 4,
                initial_window: 4,
                cloud: false,
            },
        );
        // 即使持续高速采样，内部窗口绝不虚增超过 task_cap = 4。
        for _ in 0..40 {
            pool.sample("capped", 10_000_000, 0);
        }
        assert_eq!(task.effective_window(), Some(4));

        let cancel = CancellationToken::new();
        let fast1 = task.acquire("h".into(), Data, &cancel).await.unwrap();
        let fast2 = task.acquire("h".into(), Data, &cancel).await.unwrap();
        let fast3 = task.acquire("h".into(), Data, &cancel).await.unwrap();
        let slow = task.acquire("h".into(), Data, &cancel).await.unwrap();
        fast1.report_rate(5_000_000);
        fast2.report_rate(4_500_000);
        fast3.report_rate(4_000_000);
        slow.report_rate(80_000);

        // 触发一次真实压力，窗口应从 4 立刻生效降至 2，只要求最慢连接释放、保留最快两条。
        task.pressure();
        pool.sample("capped", 2_000_000, 0);
        assert_eq!(task.effective_window(), Some(2));
        assert!(slow.congested());
        assert!(fast3.congested());
        assert!(!fast1.congested());
        assert!(!fast2.congested());
        drop((fast1, fast2, fast3, slow));
    }

    #[tokio::test]
    async fn rate_limit_and_tail_phase_suppress_invalid_window_changes() {
        let pool = RequestLimiter::default();
        let task = pool.scoped_with(
            "limited".into(),
            None,
            false,
            1,
            TaskProfile {
                task_cap: 16,
                initial_window: 6,
                cloud: false,
            },
        );
        // 达到用户限速（2 MiB/s）90% 以上后不再无效扩容。
        for _ in 0..20 {
            pool.sample_with(
                "limited",
                SampleContext {
                    speed: 2_000_000,
                    retrying_ranges: 0,
                    incomplete_ranges: 16,
                    rate_limit_bps: 2_097_152,
                },
            );
        }
        assert_eq!(task.effective_window(), Some(6));
        assert!(pool.task_metrics("limited").unwrap().rate_limited);

        // 收尾阶段（未完成区间数 < 窗口）速度自然下降也不触发误回退。
        for _ in 0..10 {
            pool.sample_with(
                "limited",
                SampleContext {
                    speed: 200_000,
                    retrying_ranges: 0,
                    incomplete_ranges: 2,
                    rate_limit_bps: 0,
                },
            );
        }
        assert_eq!(task.effective_window(), Some(6));
    }

    #[tokio::test]
    async fn independent_tasks_on_different_hosts_explore_and_cooldown_recovers_under_contention() {
        let pool = RequestLimiter::default();
        let profile = TaskProfile {
            task_cap: 16,
            initial_window: 6,
            cloud: false,
        };
        let a = pool.scoped_with("a".into(), None, false, 1, profile);
        let b = pool.scoped_with("b".into(), None, false, 1, profile);
        let cancel = CancellationToken::new();
        let mut a_permits = Vec::new();
        let mut b_permits = Vec::new();
        for _ in 0..6 {
            a_permits.push(
                a.acquire("host-a.example".into(), Data, &cancel)
                    .await
                    .unwrap(),
            );
            b_permits.push(
                b.acquire("host-b.example".into(), Data, &cancel)
                    .await
                    .unwrap(),
            );
        }
        // 两个不同主机的任务未撞到全局配额上限，均应正常独立扩容。
        for _ in 0..10 {
            pool.sample("a", 2_000_000, 0);
            pool.sample("b", 2_000_000, 0);
        }
        assert_eq!(a.effective_window(), Some(8));
        assert_eq!(b.effective_window(), Some(8));

        // 切换到同主机真实竞争：host=4，A 占 2 路 + 1 路排队，B 占 2 路。
        drop(a_permits);
        drop(b_permits);
        pool.configure(Limits {
            host: 4,
            ..Default::default()
        });
        let a1 = a
            .acquire("shared.example".into(), Data, &cancel)
            .await
            .unwrap();
        let a2 = a
            .acquire("shared.example".into(), Data, &cancel)
            .await
            .unwrap();
        let b1 = b
            .acquire("shared.example".into(), Data, &cancel)
            .await
            .unwrap();
        let b2 = b
            .acquire("shared.example".into(), Data, &cancel)
            .await
            .unwrap();
        let a_wait = a.acquire("shared.example".into(), Data, &cancel);
        tokio::pin!(a_wait);
        assert!(futures_util::poll!(&mut a_wait).is_pending());
        assert!(pool.state.lock().unwrap().quota_contended("a"));

        // 即使存在真实共享配额竞争，错误降窗（cap=4，step_down(4)=2）后的 Cooldown 也必须正常倒计时结束并转入 Observe。
        a.error();
        pool.sample("a", 1_000_000, 0);
        assert_eq!(a.effective_window(), Some(2));
        for _ in 0..12 {
            pool.sample("a", 1_000_000, 0);
        }
        assert!(matches!(
            pool.state.lock().unwrap().feedback["a"].phase,
            Phase::Observe(_)
        ));
        cancel.cancel();
        let _ = a_wait.await;
        drop((a1, a2, b1, b2));
    }

    #[tokio::test]
    async fn manual_mode_and_post_stop_metrics_preserve_real_window_and_cap() {
        let pool = RequestLimiter::default();
        pool.configure(Limits {
            automatic: false,
            host: 6,
            ..Default::default()
        });
        let profile = TaskProfile::for_transfer(16, 64 * 1024 * 1024, false, false);
        assert_eq!(profile.initial_window, 6);
        let task = pool.scoped_with("manual".into(), None, false, 1, profile);
        let cancel = CancellationToken::new();
        let p = task
            .acquire("h.example".into(), Data, &cancel)
            .await
            .unwrap();
        let live = pool.task_metrics("manual").unwrap();
        assert_eq!((live.current_window, live.effective_cap), (6, 6));

        // 释放全部连接模拟暂停／结束后，host=6 约束不得丢失跳回 16。
        drop(p);
        let after_stop = pool.task_metrics("manual").unwrap();
        assert_eq!(
            (after_stop.current_window, after_stop.effective_cap),
            (6, 6)
        );

        // 放宽 host=32 后，手动模式 16 路必须如实报告窗口 16 而非自动起步窗 6。
        pool.configure(Limits {
            automatic: false,
            host: 32,
            ..Default::default()
        });
        let full = pool.task_metrics("manual").unwrap();
        assert_eq!((full.current_window, full.effective_cap), (16, 16));
    }

    #[tokio::test]
    async fn manual_host_cap_matches_effective_window_and_mode_switch_clears_signals() {
        let pool = RequestLimiter::default();
        pool.configure(Limits {
            automatic: false,
            host: 4,
            ..Default::default()
        });
        let profile = TaskProfile::for_transfer(32, 128 * 1024 * 1024, false, false);
        let task = pool.scoped_with("manual-split".into(), None, false, 1, profile);
        // 手动 32 路 + 主机上限 4 时，拆分器使用的 effective_window() 必须与诊断一致为 4。
        assert_eq!(task.effective_window(), Some(4));
        let metrics = pool.task_metrics("manual-split").unwrap();
        assert_eq!((metrics.current_window, metrics.effective_cap), (4, 4));

        // 手动模式下累计的错误、限流、写盘压力在切回自动模式时必须清零，不得立即误降窗。
        let auto_profile = TaskProfile {
            task_cap: 16,
            initial_window: 8,
            cloud: false,
        };
        let switching = pool.scoped_with("switch".into(), None, false, 1, auto_profile);
        switching.error();
        switching.pressure();
        switching.http_status(429);
        pool.sample("switch", 1_000_000, 2);
        pool.configure(Limits {
            automatic: true,
            host: 32,
            ..Default::default()
        });
        // 切回自动模式后，存量退避维持 2 -> 2（无新增错误）不得触发误降窗。
        pool.sample("switch", 1_000_000, 2);
        assert_eq!(switching.effective_window(), Some(8));
        pool.sample("switch", 1_000_000, 0);
        assert_eq!(switching.effective_window(), Some(8));

        // 验证手动切回自动不会继承历史 Settled 的 low_streak：
        // 1) 自动模式稳定在 8 路并累积 3 次低速（未达 4 次阈值）。
        let streak_task = pool.scoped_with(
            "streak".into(),
            None,
            false,
            1,
            TaskProfile {
                task_cap: 8,
                initial_window: 8,
                cloud: false,
            },
        );
        for _ in 0..10 {
            pool.sample("streak", 2_000_000, 0);
        }
        assert_eq!(streak_task.effective_window(), Some(8));
        for _ in 0..3 {
            pool.sample("streak", 200_000, 0);
        }
        assert_eq!(streak_task.effective_window(), Some(8));
        // 2) 切换到手动模式恢复正常速度，再切回自动模式。
        pool.configure(Limits {
            automatic: false,
            host: 32,
            ..Default::default()
        });
        for _ in 0..5 {
            pool.sample("streak", 2_000_000, 0);
        }
        pool.configure(Limits {
            automatic: true,
            host: 32,
            ..Default::default()
        });
        // 3) 切回自动后出现 1 次低速采样，已重新进入预热期，绝不能因继承旧 low_streak 而降到 6。
        pool.sample("streak", 200_000, 0);
        assert_eq!(streak_task.effective_window(), Some(8));

        // 验证切回自动模式会清空历史 best_window / best_speed，不再受旧 4 路高速纪录拉回 4 路。
        let best_task = pool.scoped_with(
            "best-reset".into(),
            None,
            false,
            1,
            TaskProfile {
                task_cap: 16,
                initial_window: 4,
                cloud: false,
            },
        );
        // 在 4 路建立极高历史纪录（10 MB/s），随后探索升至 6 路。
        for _ in 0..10 {
            pool.sample("best-reset", 10_000_000, 0);
        }
        assert_eq!(best_task.effective_window(), Some(6));
        // 切到手动再切回自动：应清空旧的 4 路 10 MB/s 纪录，从 6 路重建基线。
        pool.configure(Limits {
            automatic: false,
            host: 32,
            ..Default::default()
        });
        pool.configure(Limits {
            automatic: true,
            host: 32,
            ..Default::default()
        });
        // 6 路基线 1 MB/s -> 探索 8 路 -> 8 路掉速至 500 KB/s 触发 DropRollback，应回到 6 而非旧的 4。
        for _ in 0..10 {
            pool.sample("best-reset", 1_000_000, 0);
        }
        assert_eq!(best_task.effective_window(), Some(8));
        for _ in 0..10 {
            pool.sample("best-reset", 500_000, 0);
        }
        assert_eq!(best_task.effective_window(), Some(6));
    }
}
