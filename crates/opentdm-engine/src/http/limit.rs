use super::types::*;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub const GLOBAL_LIMIT: usize = 64;
pub const HOST_LIMIT: usize = 36;
pub const CONTROL_RESERVE: usize = 4;
pub const MAX_WAITERS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RequestClass {
    Data,
    Control,
}
struct Entry {
    host: String,
    class: RequestClass,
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
}

/// 普通来源和 HF 适配器共享同一个实例；不以连接池空闲数冒充请求限制。
#[derive(Clone, Default)]
pub struct RequestLimiter(Arc<Mutex<State>>);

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
    /// 快照不包含主机名，便于资源观察而不把敏感来源写入诊断。
    pub fn snapshot(&self) -> QuotaSnapshot {
        let state = self.0.lock().unwrap();
        let hosts: std::collections::HashSet<_> =
            state.active.values().map(|entry| &entry.host).collect();
        QuotaSnapshot {
            active: state.active.len(),
            data: state
                .active
                .values()
                .filter(|entry| entry.class == RequestClass::Data)
                .count(),
            waiting: state.waiting.len(),
            hosts: hosts.len(),
        }
    }

    /// 排队有界且可取消；等待者按可运行的到达顺序授予，饱和主机不阻塞其他主机。
    pub(crate) async fn acquire(
        &self,
        host: String,
        class: RequestClass,
        cancel: &CancellationToken,
    ) -> Result<Permit> {
        if cancel.is_cancelled() {
            return Err(Error::new(Stage::Quota, Failure::Cancelled));
        }
        let (ready, result) = oneshot::channel();
        let permit = {
            let mut state = self.0.lock().unwrap();
            if state.waiting.len() >= MAX_WAITERS {
                return Err(Error::new(Stage::Quota, Failure::QueueFull));
            }
            let id = state.next;
            state.next = state
                .next
                .checked_add(1)
                .ok_or_else(|| Error::new(Stage::Quota, Failure::QueueFull))?;
            state.waiting.push_back(Waiter {
                id,
                entry: Entry {
                    host: host.trim_end_matches('.').to_ascii_lowercase(),
                    class,
                },
                ready,
            });
            dispatch(&mut state);
            Permit {
                limiter: self.clone(),
                id,
            }
        };
        // Permit 同时覆盖等待和已授予状态，future 被丢弃也通过 Drop 回收，避免取消授予竞态泄漏。
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::new(Stage::Quota, Failure::Cancelled)),
            result = result => { result.map_err(|_| Error::new(Stage::Quota, Failure::Cancelled))?; Ok(permit) }
        }
    }
}

impl Drop for Permit {
    /// 先移除等待或活动记录，再唤醒可运行者；不在锁内销毁会再次获取同一锁的令牌。
    fn drop(&mut self) {
        let mut state = self.limiter.0.lock().unwrap();
        state.active.remove(&self.id);
        state.waiting.retain(|waiter| waiter.id != self.id);
        dispatch(&mut state);
    }
}

/// 总量与单主机各预留四个控制位置；配额一次性授予，不持全局令牌等待某一主机。
fn dispatch(state: &mut State) {
    let mut index = 0;
    while index < state.waiting.len() {
        let entry = &state.waiting[index].entry;
        let host_count = state
            .active
            .values()
            .filter(|active| active.host == entry.host)
            .count();
        let data_count = state
            .active
            .values()
            .filter(|active| active.class == RequestClass::Data)
            .count();
        let host_data = state
            .active
            .values()
            .filter(|active| active.host == entry.host && active.class == RequestClass::Data)
            .count();
        let allowed = state.active.len() < GLOBAL_LIMIT
            && host_count < HOST_LIMIT
            && (entry.class == RequestClass::Control
                || (data_count < GLOBAL_LIMIT - CONTROL_RESERVE
                    && host_data < HOST_LIMIT - CONTROL_RESERVE));
        if allowed {
            let waiter = state.waiting.remove(index).unwrap();
            state.active.insert(waiter.id, waiter.entry);
            let _ = waiter.ready.send(());
        } else {
            index += 1;
        }
    }
}
