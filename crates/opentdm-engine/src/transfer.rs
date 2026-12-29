//! 协议无关的区间传输接口；下载运行器只依赖这里，HTTP 之外的来源（FTP 等）实现同一组 trait。
//! 分段（HLS）与分片（BT）的计划类型在 V2-19、V2-20 增加，与本接口共用写入协调者与检查点事务。
use crate::http::{ByteRange, Result, RetrySnapshot, StreamEvent};
use futures_util::future::BoxFuture;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// 计划槽位与传输流共享的区间退避快照及截止时刻，消除跨预算重领期间的观测空窗。
pub(crate) type RangeBackoffSlot = Arc<Mutex<Option<(RetrySnapshot, std::time::Instant)>>>;

/// 一次区间拆分：受害区间缩到 `boundary`，新区间覆盖 `[boundary, end)` 并追加为 `new_index`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Split {
    pub victim: usize,
    pub new_index: usize,
    pub boundary: u64,
    pub end: u64,
}

/// 一条逻辑区间的拉取式数据流；消费端不拉取即自然背压，取消由创建时给出的令牌触发。
pub trait RangeStream: Send {
    /// 缓冲由调用方持有；只代表接收完成，不声明已写盘或已同步。
    fn next<'a>(&'a mut self, buffer: &'a mut [u8]) -> BoxFuture<'a, Result<StreamEvent>>;
    /// 下一个待交付字节的绝对逻辑位置；每个已交付缓冲都已由消费端确认写入，故可作重新领取的前缀基准。
    fn position(&self) -> u64;
    /// 消费端已耐久撤销上一完整响应的字节责任后确认，之后数据流从区间起点重新交付。
    fn acknowledge_restart(&mut self) -> Result<()>;
    /// 主动慢连接重连：断开当前底层连接但保留本区间既有的重试预算与无进展计数；
    /// 若预算已耗尽则返回 `Stage::Retry` 错误，绝不绕过 R05 / R20 预算约束。
    fn reconnect(&mut self) -> Result<()> {
        Ok(())
    }
}

/// 逻辑区间、来源身份和本轮并发槽位的传输计划；区间集合只因拆分增长。
pub trait RangedPlan: Send + Sync {
    /// 来源总字节数，用于核对已登记的写入计划。
    fn size(&self) -> u64;
    /// 稳定来源身份摘要，临时地址与凭据变化不得改变同一内容的身份。
    fn identity_digest(&self) -> [u8; 32];
    /// 恢复能力来自真实探测，不由并发设置推断。
    fn resumable(&self) -> bool;
    /// 当前逻辑区间，序号即账本序号；只因工作窃取追加，不重排。
    fn ranges(&self) -> Vec<ByteRange>;
    /// 是否有空闲连接槽位且来源可续传，即可以尝试窃取慢区间的剩余部分。
    fn can_steal(&self) -> bool;
    /// 写入协调者拆分账本后调用：缩短受害区间的传输末端并登记新区间。
    fn apply_split(&self, split: &Split);
    /// 本轮偏好并发，实际活动数还受来源能力与共享额度约束。
    fn connections(&self) -> u8;
    /// 当前有效并发上限（结合自动调度窗口与任务偏好），供按需拆分避免启动盲拆。
    fn effective_concurrency(&self) -> usize {
        self.connections() as usize
    }
    /// 本协议账本允许的最大逻辑区间数。
    fn range_limit(&self) -> usize {
        48
    }
    /// 记录主动慢连接重连事件到任务诊断。
    fn record_slow_reconnect(&self) {}
    /// 读取本任务在请求池层的内存诊断摘要。
    fn limiter_metrics(&self) -> Option<crate::http::limit::TaskLimiterMetrics> {
        None
    }
    /// 慢写入反馈只交给本轮来源实际使用的请求池。
    fn write_pressure(&self) {}
    /// 播放缺口临时提升请求权重，保留用户设置的优先级。
    fn playback(&self, _urgent: bool) {}
    /// 按逻辑区间排序的实际状态，供调度与界面采样。
    fn range_activity(&self) -> Vec<(&'static str, Option<RetrySnapshot>)>;
    /// 登记或清除指定区间在跨预算重领期间的服务端退避状态，
    /// 使 `range_activity` 与动态拆分在重新打开传输流前也能完整观测退避窗口。
    fn set_range_backoff(
        &self,
        _index: usize,
        _backoff: Option<(RetrySnapshot, std::time::Instant)>,
    ) {
    }
    /// 返回指定区间当前尚未到期的服务端退避截止时刻（涵盖普通重试让出槽位与预算重领）。
    fn range_backoff_deadline(&self, _index: usize) -> Option<std::time::Instant> {
        None
    }
    /// 实时查询指定区间是否处于退避期，供写入线程执行动态拆分时当场核对。
    fn is_range_backing_off(&self, index: usize) -> bool {
        self.range_activity()
            .get(index)
            .is_some_and(|(state, _)| *state == "retrying")
    }
    /// 指定区间是否已越过配额排队、建连与等待响应头，真正进入正文传输阶段。
    fn is_range_streaming(&self, _index: usize) -> bool {
        false
    }
    /// 预约一个区间并等待本轮槽位；同一区间不得同时被两个调用方持有。
    fn open_range(
        &self,
        index: usize,
        received_prefix: u64,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Box<dyn RangeStream>>>;
}
