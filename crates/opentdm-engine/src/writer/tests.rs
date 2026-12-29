use super::*;
use crate::http::{ByteRange, CancellationToken};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    time::Duration,
};

struct Target {
    bytes: Arc<Mutex<Vec<u8>>>,
    writes: Arc<AtomicUsize>,
    sync_fail: Arc<AtomicBool>,
    write_fail: bool,
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
}
impl WriteTarget for Target {
    /// 固定测试对象身份，便于检验协调者没有用名称或长度代替实际归属。
    fn identity(&self) -> &str {
        "test-object"
    }
    /// 受控目标长度仅供恢复边界验证，不制造额外已保存进度。
    fn actual_length(&mut self) -> std::result::Result<u64, IoFailure> {
        Ok(self.bytes.lock().unwrap().len() as u64)
    }
    /// 门闩模拟未结束的实际 I/O；失败时可部分写入，账本仍不得确认整个缓冲。
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> std::result::Result<(), IoFailure> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.gate {
            let (lock, wake) = &**gate;
            let ready = lock.lock().unwrap();
            let (ready, _) = wake
                .wait_timeout_while(ready, Duration::from_secs(3), |ready| !*ready)
                .unwrap();
            if !*ready {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
        let size = if self.write_fail {
            bytes.len().min(1)
        } else {
            bytes.len()
        };
        self.bytes.lock().unwrap()[offset as usize..offset as usize + size]
            .copy_from_slice(&bytes[..size]);
        if self.write_fail {
            Err(io::ErrorKind::PermissionDenied.into())
        } else {
            Ok(())
        }
    }
    /// 明确的同步故障不产生证明，解除故障后的保存重试才允许继续。
    fn sync_all(&mut self) -> std::result::Result<(), IoFailure> {
        if self.sync_fail.load(Ordering::SeqCst) {
            Err(io::ErrorKind::PermissionDenied.into())
        } else {
            Ok(())
        }
    }
}
impl From<io::ErrorKind> for IoFailure {
    /// 测试故障只携带标准错误类别，不使用可泄漏路径的文本。
    fn from(kind: io::ErrorKind) -> Self {
        Self { kind, code: None }
    }
}
/// 两段各四字节的测试布局，默认均无保存量，预设长度八也不能改变它。
fn plan() -> WriterPlan {
    WriterPlan {
        task_id: "task".into(),
        generation: 1,
        source_identity: [7; 32],
        file_identity: "test-object".into(),
        total_size: 8,
        ranges: vec![
            RangeProgress {
                range: ByteRange { start: 0, end: 4 },
                written: 0,
            },
            RangeProgress {
                range: ByteRange { start: 4, end: 8 },
                written: 0,
            },
        ],
    }
}
/// 受控目标和观测句柄共享测试状态，生产目标仍由唯一写者独占。
fn new_target() -> Target {
    Target {
        bytes: Arc::new(Mutex::new(vec![0; 8])),
        writes: Arc::new(AtomicUsize::new(0)),
        sync_fail: Arc::new(AtomicBool::new(false)),
        write_fail: false,
        gate: None,
    }
}
/// 输入使用真实预算租约，测试不能绕过队列前的内存计费。
async fn message(budget: &BufferBudget, range: usize, offset: u64, data: &[u8]) -> WriteRequest {
    let mut buffer = budget.acquire(&CancellationToken::new()).await.unwrap();
    buffer.bytes_mut()[..data.len()].copy_from_slice(data);
    buffer.set_length(data.len()).unwrap();
    WriteRequest {
        generation: 1,
        range,
        offset,
        buffer,
    }
}

/// 不同区间乱序到达仍正确写入；同区间乱序、越界、重叠和旧代次在 I/O 前拒绝。
#[tokio::test]
async fn writes_validate_ranges_and_only_ack_actual_bytes() {
    let budget = BufferBudget::new(4, 4).unwrap();
    let target = new_target();
    let bytes = target.bytes.clone();
    let writes = target.writes.clone();
    let mut writer = Writer::start(target, plan(), budget.clone()).unwrap();
    let client = writer.client();
    let cancel = CancellationToken::new();
    client
        .write(message(&budget, 1, 4, b"WXYZ").await, &cancel)
        .await
        .unwrap();
    client
        .write(message(&budget, 0, 0, b"ab").await, &cancel)
        .await
        .unwrap();
    for (range, offset, data) in [
        (0, 0, b"x".as_slice()),
        (0, 3, b"x"),
        (0, 2, b"xyz"),
        (2, 2, b"x"),
    ] {
        assert!(client
            .write(message(&budget, range, offset, data).await, &cancel)
            .await
            .is_err());
    }
    let mut old = message(&budget, 0, 2, b"c").await;
    old.generation = 0;
    assert_eq!(
        client.write(old, &cancel).await.unwrap_err(),
        Error::StaleGeneration
    );
    assert_eq!(writes.load(Ordering::SeqCst), 2);
    assert_eq!(&*bytes.lock().unwrap(), b"ab\0\0WXYZ");
    let proof = writer.seal_and_sync().await.unwrap();
    assert_eq!(
        proof
            .plan()
            .ranges
            .iter()
            .map(|r| r.written)
            .collect::<Vec<_>>(),
        vec![2, 4]
    );
    writer.finish_io().await.unwrap();
    assert_eq!(budget.snapshot().in_use_bytes, 0);
}

/// 回退只改变指定区间账本，其他区间的物理内容和前缀均保留，新代次拒绝旧消息。
#[tokio::test]
async fn range_reset_never_truncates_other_content() {
    let budget = BufferBudget::new(2, 4).unwrap();
    let target = new_target();
    let bytes = target.bytes.clone();
    let mut writer = Writer::start(target, plan(), budget.clone()).unwrap();
    let client = writer.client();
    let cancel = CancellationToken::new();
    client
        .write(message(&budget, 0, 0, b"abcd").await, &cancel)
        .await
        .unwrap();
    client
        .write(message(&budget, 1, 4, b"WXYZ").await, &cancel)
        .await
        .unwrap();
    client
        .reset_after_invalidation(ResetRange {
            expected_generation: 1,
            new_generation: 2,
            range: 0,
        })
        .await
        .unwrap();
    assert_eq!(
        client
            .write(message(&budget, 0, 0, b"old").await, &cancel)
            .await
            .unwrap_err(),
        Error::StaleGeneration
    );
    let mut next = message(&budget, 0, 0, b"new!").await;
    next.generation = 2;
    client.write(next, &cancel).await.unwrap();
    let proof = client.checkpoint().await.unwrap();
    assert_eq!(proof.plan().generation, 2);
    assert_eq!(&*bytes.lock().unwrap(), b"new!WXYZ");
    writer.finish_io().await.unwrap();
}

/// 真正处于磁盘调用中的缓冲仍占预算；取消等待者不等于正在进行的 I/O 已结束。
#[tokio::test]
async fn slow_write_backpressure_and_stop_wait_for_io() {
    let budget = BufferBudget::new(2, 4).unwrap();
    let mut target = new_target();
    let writes = target.writes.clone();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    target.gate = Some(gate.clone());
    let mut writer = Writer::start(target, plan(), budget.clone()).unwrap();
    let client = writer.client();
    let request = message(&budget, 0, 0, b"abcd").await;
    let producer =
        tokio::spawn(async move { client.write(request, &CancellationToken::new()).await });
    while writes.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    let held = budget.acquire(&CancellationToken::new()).await.unwrap();
    let pending_budget = budget.clone();
    let cancel = CancellationToken::new();
    let pending_cancel = cancel.clone();
    let pending = tokio::spawn(async move { pending_budget.acquire(&pending_cancel).await });
    tokio::task::yield_now().await;
    assert!(!pending.is_finished());
    assert_eq!(budget.snapshot().in_use_bytes, 8);
    cancel.cancel();
    assert_eq!(pending.await.unwrap().err().unwrap(), Error::Cancelled);
    let checkpoint_client = writer.client();
    checkpoint_client.seal();
    let checkpoint = tokio::spawn(async move { checkpoint_client.checkpoint().await });
    tokio::task::yield_now().await;
    assert!(!checkpoint.is_finished());
    assert!(!producer.is_finished());
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    producer.await.unwrap().unwrap();
    checkpoint.await.unwrap().unwrap();
    drop(held);
    writer.finish_io().await.unwrap();
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert_eq!(budget.snapshot().in_use_bytes, 0);
    assert_eq!(budget.snapshot().peak_in_use_bytes, 8);
}

/// 写入部分失败不能确认 ACK 或同步证明，错误不会被转为网络重试；同步失败可以显式重试。
#[tokio::test]
async fn write_and_sync_failures_never_forge_proofs() {
    let budget = BufferBudget::new(2, 4).unwrap();
    let mut target = new_target();
    target.write_fail = true;
    let bytes = target.bytes.clone();
    let mut writer = Writer::start(target, plan(), budget.clone()).unwrap();
    assert!(matches!(
        writer
            .client()
            .write(
                message(&budget, 0, 0, b"abcd").await,
                &CancellationToken::new()
            )
            .await,
        Err(Error::Write(_))
    ));
    assert!(matches!(writer.seal_and_sync().await, Err(Error::Write(_))));
    assert_eq!(&*bytes.lock().unwrap(), b"a\0\0\0\0\0\0\0");
    writer.finish_io().await.unwrap();
    let target = new_target();
    let fail = target.sync_fail.clone();
    let mut writer = Writer::start(target, plan(), budget.clone()).unwrap();
    writer
        .client()
        .write(
            message(&budget, 0, 0, b"abcd").await,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    fail.store(true, Ordering::SeqCst);
    assert!(matches!(writer.seal_and_sync().await, Err(Error::Sync(_))));
    fail.store(false, Ordering::SeqCst);
    assert_eq!(
        writer.seal_and_sync().await.unwrap().plan().ranges[0].written,
        4
    );
    writer.finish_io().await.unwrap();
}

/// 恢复只接受文件内真实存在的已保存前缀，预设长度、异预算缓冲和缺失内容不能绕过校验。
#[tokio::test]
async fn restored_prefix_and_buffer_identity_are_checked() {
    let budget = BufferBudget::new(1, 4).unwrap();
    let mut invalid = plan();
    invalid.ranges[0].written = 5;
    assert!(Writer::start(new_target(), invalid, budget.clone()).is_err());
    let short = new_target();
    short.bytes.lock().unwrap().truncate(1);
    let mut restored = plan();
    restored.ranges[0].written = 2;
    assert!(matches!(
        Writer::start(short, restored, budget.clone()),
        Err(Error::Bounds)
    ));
    let mut writer = Writer::start(new_target(), plan(), budget).unwrap();
    let alien = BufferBudget::new(1, 4).unwrap();
    assert_eq!(
        writer
            .client()
            .write(
                message(&alien, 0, 0, b"abcd").await,
                &CancellationToken::new()
            )
            .await
            .unwrap_err(),
        Error::InvalidBuffer
    );
    writer.finish_io().await.unwrap();
}

/// 拆分在写入线程内生效：边界按 4 KiB 对齐并领先已写前缀至少一个缓冲，受害区间越过新边界的写入被拒绝，
/// 新区间追加为末尾序号并可独立写入；剩余量不足或区间数已满时不拆分。
#[tokio::test]
async fn steal_splits_largest_remainder_and_bounds_the_victim() {
    let size = 4 * 1024 * 1024u64;
    let budget = BufferBudget::new(4, 4).unwrap();
    let target = Target {
        bytes: Arc::new(Mutex::new(vec![0; size as usize])),
        writes: Arc::new(AtomicUsize::new(0)),
        sync_fail: Arc::new(AtomicBool::new(false)),
        write_fail: false,
        gate: None,
    };
    let plan = WriterPlan {
        total_size: size,
        ranges: vec![RangeProgress {
            range: ByteRange {
                start: 0,
                end: size,
            },
            written: 0,
        }],
        ..plan()
    };
    let mut writer = Writer::start(target, plan, budget.clone()).unwrap();
    let client = writer.client();
    let cancel = CancellationToken::new();
    client
        .write(message(&budget, 0, 0, b"abcd").await, &cancel)
        .await
        .unwrap();
    let observed = Arc::new(Mutex::new(None));
    let sink = observed.clone();
    let split = client
        .steal(StealRequest {
            min_remaining: MIN_STEAL_REMAINING,
            can_split: Box::new(|_| true),
            apply: Box::new(move |split| *sink.lock().unwrap() = Some(*split)),
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Some(split), *observed.lock().unwrap());
    assert_eq!((split.victim, split.new_index, split.end), (0, 1, size));
    assert_eq!(split.boundary % 4096, 0);
    assert!(split.boundary >= 4 + crate::http::BUFFER_SIZE as u64 && split.boundary < size);
    let error = client
        .write(message(&budget, 0, 4, b"ef").await, &cancel)
        .await;
    assert!(error.is_ok());
    let proof = client.checkpoint().await.unwrap();
    assert_eq!(proof.plan().ranges.len(), 2);
    assert_eq!(proof.plan().ranges[0].range.end, split.boundary);
    assert_eq!(proof.plan().ranges[1].range.start, split.boundary);
    client
        .write(message(&budget, 1, split.boundary, b"tail").await, &cancel)
        .await
        .unwrap();
    assert_eq!(
        client
            .steal(StealRequest {
                min_remaining: size,
                can_split: Box::new(|_| true),
                apply: Box::new(|_| panic!("不应拆分")),
            })
            .await
            .unwrap(),
        None
    );
    // 写入线程实际挑选受害区间时实时求值 can_split：即使区间进入退避发生在排队之后也绝不被拆分。
    let backing_off = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let check = backing_off.clone();
    assert_eq!(
        client
            .steal(StealRequest {
                min_remaining: 4096,
                can_split: Box::new(move |_| !check.load(std::sync::atomic::Ordering::Acquire)),
                apply: Box::new(|_| panic!("处于退避期的区间不应拆分")),
            })
            .await
            .unwrap(),
        None
    );
    let metrics = client.metrics();
    assert_eq!(metrics.steal_count, 1);
    assert!(metrics.steal_bytes > 0);
    assert_eq!(metrics.sync_count, 1);
    writer.finish_io().await.unwrap();
}

/// 检查点 `sync_all` 阻塞排队会标记 `blocked_by_sync`，不会伪装成纯磁盘写盘耗时；
/// 已写完区间自动从 `active_range_rates` 剔除，不污染速率估算。
#[tokio::test]
async fn sync_blocking_is_marked_separately_and_completed_ranges_are_excluded() {
    struct SlowSyncTarget {
        bytes: Vec<u8>,
        sync_delay: Duration,
    }
    impl WriteTarget for SlowSyncTarget {
        fn identity(&self) -> &str {
            "test-object"
        }
        fn actual_length(&mut self) -> std::result::Result<u64, IoFailure> {
            Ok(self.bytes.len() as u64)
        }
        fn write_at(&mut self, offset: u64, bytes: &[u8]) -> std::result::Result<(), IoFailure> {
            self.bytes[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
        fn sync_all(&mut self) -> std::result::Result<(), IoFailure> {
            std::thread::sleep(self.sync_delay);
            Ok(())
        }
    }
    let budget = BufferBudget::new(4, 4).unwrap();
    let target = SlowSyncTarget {
        bytes: vec![0; 8],
        sync_delay: Duration::from_millis(80),
    };
    let mut writer = Writer::start(target, plan(), budget.clone()).unwrap();
    let client = writer.client();
    let cancel = CancellationToken::new();
    // 写完区间 0，确认它立刻从 active_range_rates 中消失。
    client
        .write(message(&budget, 0, 0, b"abcd").await, &cancel)
        .await
        .unwrap();
    assert_eq!(client.incomplete_ranges(), 1);
    assert_eq!(client.active_range_rates().len(), 1);
    assert_eq!(client.active_range_rates()[0].0, 1);

    // 触发 80ms 同步，同时排队一次写入：应识别出 blocked_by_sync 且 write_io 极短。
    let sync_client = client.clone();
    let sync_task = tokio::spawn(async move { sync_client.checkpoint().await });
    tokio::time::sleep(Duration::from_millis(15)).await;
    let ack = client
        .write(message(&budget, 1, 4, b"WXYZ").await, &cancel)
        .await
        .unwrap();
    sync_task.await.unwrap().unwrap();
    assert!(ack.blocked_by_sync);
    assert!(ack.queue_wait >= Duration::from_millis(40));
    assert!(ack.write_io < Duration::from_millis(40));
    let metrics = client.metrics();
    assert_eq!(metrics.slow_write_count, 0);
    assert_eq!(metrics.sync_blocked_writes, 1);
    assert_eq!(metrics.sync_count, 1);
    assert!(metrics.sync_max_us >= 70_000);
    assert_eq!(client.incomplete_ranges(), 0);
    writer.finish_io().await.unwrap();
}
