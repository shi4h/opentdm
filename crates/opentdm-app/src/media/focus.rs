//! 每一轮只暴露写入者的有界读接口。结束运行后登记随守卫撤销。
use opentdm_engine::{transfer::RangedPlan, writer::WriterClient};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{watch, RwLock};

#[derive(Default, Clone)]
pub(crate) struct Registry {
    live: Arc<Mutex<HashMap<String, Arc<Live>>>>,
    files: Arc<Mutex<HashMap<String, Weak<RwLock<()>>>>>,
}

pub(crate) struct Live {
    pub writer: WriterClient,
    plan: Arc<dyn RangedPlan>,
    focus: watch::Sender<Option<usize>>,
    // 已经拿到计划槽的区间。拖动时至多让出一个槽位。
    active: Mutex<Vec<usize>>,
    // 已经完成的区间，防止迟到的焦点请求冻结剩余排队区间。
    completed: Mutex<Vec<usize>>,
}

pub(crate) struct Registration {
    registry: Registry,
    id: String,
    pub live: Arc<Live>,
}
impl Drop for Registration {
    fn drop(&mut self) {
        self.registry.live.lock().unwrap().remove(&self.id);
        self.live.focus(None);
    }
}
impl Registry {
    /// 同任务的离线 Range 可并读。恢复、发布和删除先排空读句柄，再独占打开文件。
    pub(crate) fn files(&self, id: &str) -> Arc<RwLock<()>> {
        let mut files = self.files.lock().unwrap();
        if let Some(lock) = files.get(id).and_then(Weak::upgrade) {
            return lock;
        }
        files.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(RwLock::new(()));
        files.insert(id.to_owned(), Arc::downgrade(&lock));
        lock
    }

    pub fn register(
        &self,
        id: &str,
        writer: WriterClient,
        plan: Arc<dyn RangedPlan>,
    ) -> Registration {
        let live = Arc::new(Live {
            writer,
            plan,
            focus: watch::channel(None).0,
            active: Default::default(),
            completed: Default::default(),
        });
        self.live.lock().unwrap().insert(id.to_owned(), live.clone());
        Registration {
            registry: self.clone(),
            id: id.to_owned(),
            live,
        }
    }
    pub fn get(&self, id: &str) -> Option<Arc<Live>> {
        self.live.lock().unwrap().get(id).cloned()
    }
}
impl Live {
    pub fn focus(&self, index: Option<usize>) {
        let index = index.filter(|i| !self.completed.lock().unwrap().contains(i));
        self.focus.send_if_modified(|current| {
            if *current == index {
                return false;
            }
            *current = index;
            self.plan.playback(index.is_some());
            true
        });
    }
    pub fn finish_range(&self, index: usize) {
        {
            let mut completed = self.completed.lock().unwrap();
            if !completed.contains(&index) {
                completed.push(index);
            }
        }
        self.focus.send_if_modified(|target| {
            if *target != Some(index) {
                return false;
            }
            *target = None;
            self.plan.playback(false);
            true
        });
    }
    pub fn subscribe(&self) -> watch::Receiver<Option<usize>> {
        self.focus.subscribe()
    }
    pub fn entered(&self, index: usize) -> Active<'_> {
        self.active.lock().unwrap().push(index);
        let requested = *self.focus.borrow();
        if requested == Some(index) {
            self.focus.send_modify(|_| {});
        }
        Active(self, index)
    }
    pub fn yield_for(&self, index: usize, requested: Option<usize>) -> bool {
        let Some(target) = requested else {
            return false;
        };
        if target == index
            || !self.plan.resumable()
            || self.completed.lock().unwrap().contains(&target)
        {
            return false;
        }
        let active = self.active.lock().unwrap();
        !active.contains(&target)
            && (!active.contains(&index)
                || (active.len() >= self.plan.connections() as usize
                    && active.last() == Some(&index)))
    }
    #[cfg(test)]
    pub fn wanted(&self) -> Option<usize> {
        *self.focus.borrow()
    }
}
pub(crate) struct Active<'a>(&'a Live, usize);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.active.lock().unwrap().retain(|i| *i != self.1);
        self.0.focus.send_if_modified(|target| {
            if *target != Some(self.1) {
                return false;
            }
            *target = None;
            self.0.plan.playback(false);
            true
        });
    }
}
