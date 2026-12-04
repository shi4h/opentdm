use super::types::*;
use crate::http::CancellationToken;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

struct Inner {
    available: Arc<Semaphore>,
    pool: Mutex<Vec<Box<[u8]>>>,
    size: usize,
    count: usize,
    active: AtomicUsize,
    peak: AtomicUsize,
}
#[derive(Clone)]
pub struct BufferBudget(Arc<Inner>);
#[derive(Debug, Clone, Copy)]
pub struct BufferSnapshot {
    pub allocated_bytes: usize,
    pub in_use_bytes: usize,
    pub peak_in_use_bytes: usize,
}

/// 租约不可克隆；从读取前到写入完成均持有同一份额度，缓存返回池后才释放信号量。
pub struct BufferLease {
    bytes: Option<Box<[u8]>>,
    length: usize,
    owner: Arc<Inner>,
    permit: Option<OwnedSemaphorePermit>,
}
impl BufferBudget {
    /// 应用默认共享 64×64 KiB（4 MiB）；这里只统计应用缓冲，HTTP 与系统缓存独立计量。
    pub fn standard() -> Self {
        Self::new(64, crate::http::BUFFER_SIZE).expect("固定缓冲配置有效")
    }
    /// 提前分配固定数量的有界缓冲，避免每段响应再创建不受预算约束的 Vec。
    pub fn new(count: usize, size: usize) -> Result<Self> {
        if count == 0 || count > 1024 || size == 0 || size > crate::http::BUFFER_SIZE {
            return Err(Error::InvalidBuffer);
        }
        Ok(Self(Arc::new(Inner {
            available: Arc::new(Semaphore::new(count)),
            pool: Mutex::new(
                (0..count)
                    .map(|_| vec![0; size].into_boxed_slice())
                    .collect(),
            ),
            size,
            count,
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        })))
    }
    /// 在网络读取之前申请；额度等待可取消，不能先读取数据再补取预算。
    pub async fn acquire(&self, cancel: &CancellationToken) -> Result<BufferLease> {
        let permit = tokio::select! {biased; _=cancel.cancelled()=>return Err(Error::Cancelled), result=self.0.available.clone().acquire_owned()=>result.map_err(|_|Error::Closed)?};
        let bytes = self
            .0
            .pool
            .lock()
            .unwrap()
            .pop()
            .ok_or(Error::InvalidBuffer)?;
        let active = self.0.active.fetch_add(1, Ordering::AcqRel) + 1;
        self.0.peak.fetch_max(active, Ordering::AcqRel);
        Ok(BufferLease {
            bytes: Some(bytes),
            length: 0,
            owner: self.0.clone(),
            permit: Some(permit),
        })
    }
    /// 返回分配量及在途峰值，慢盘测试可直接核对读取前、排队和正在写入的数据都已计费。
    pub fn snapshot(&self) -> BufferSnapshot {
        BufferSnapshot {
            allocated_bytes: self.0.count * self.0.size,
            in_use_bytes: self.0.active.load(Ordering::Acquire) * self.0.size,
            peak_in_use_bytes: self.0.peak.load(Ordering::Acquire) * self.0.size,
        }
    }
    /// 防止将另一个私建预算的缓冲塞进当前写者，绕过应用共享上限。
    pub(super) fn owns(&self, lease: &BufferLease) -> bool {
        Arc::ptr_eq(&self.0, &lease.owner)
    }
}
impl BufferLease {
    /// 借给 HTTP 拉取接口，容量固定且没有重新分配入口。
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.bytes.as_mut().unwrap()
    }
    /// 确认本次有效输入长度；未填充和超过容量的字节不能进入磁盘队列。
    pub fn set_length(&mut self, length: usize) -> Result<()> {
        if length == 0 || length > self.owner.size {
            return Err(Error::InvalidBuffer);
        }
        self.length = length;
        Ok(())
    }
    /// 写入线程只看到当前有效片段，不会把上次租用遗留的尾部写入文件。
    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes.as_ref().unwrap()[..self.length]
    }
}
impl Drop for BufferLease {
    /// 先归还实际内存再放开等待者，保证每个拿到额度的调用者都能取得池内缓冲。
    fn drop(&mut self) {
        self.owner
            .pool
            .lock()
            .unwrap()
            .push(self.bytes.take().unwrap());
        self.owner.active.fetch_sub(1, Ordering::AcqRel);
        drop(self.permit.take());
    }
}
