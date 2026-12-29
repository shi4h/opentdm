//! 桌面投影仅含显示字段。来源定位、签名、认证头和工作对象不跨越窗口边界。
use crate::desktop::DesktopState;
use opentdm_app::tasks::*;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

/// 为用户提供可采取下一步操作的固定原因，底层 URL、路径及认证参数不会进入错误文本。
pub fn message(code: ErrorCode) -> &'static str {
    use ErrorCode::*;
    match code {
        InvalidInput => "输入无效，请检查该字段。",
        Busy => "当前请求较多，请稍后重试。",
        InvalidState => "当前任务状态不支持此操作。",
        NotFound | Deleted => "任务已移除。",
        Capacity => "任务数达到上限。",
        TargetConflict => "目标文件名已被占用。",
        TargetUnavailable => "下载目录不可用，请检查本地 NTFS 目录。",
        IdentityConflict | RecoveryUnavailable => "任务或工作文件身份不匹配，已保留现场。",
        SourceChanged => "无法确认来源文件版本一致，已保留原断点。",
        SourceSizeMismatch => "文件大小与原任务不同，请另建任务。",
        CredentialUnavailable => "来源凭据无法读取，请重新登录或配置凭据。",
        TokenRequired => "该文件需要 HF Token。",
        InvalidToken => "HF Token 无效或已失效。",
        GatedRepo => "账号尚未获准访问该模型。",
        Forbidden | DataDenied => "来源拒绝访问，请检查读取权限。",
        AddressExpired => "数据地址已过期，请重试原任务。",
        HfNotFound => "模型、文件或版本不存在，或账号无权访问。",
        InvalidMetadata => "模型来源信息无效。",
        DiskSpace => "本地磁盘空间不足。",
        CloudConsent => "请在网盘账号中授权转存，再重试失败项。",
        CloudDirect => "无法免转存，请重新选择转存策略。",
        CloudSpace => "网盘可用空间不足或无法核实。",
        CloudLogin => "请在网盘账号中重新登录。",
        HashMismatch => "文件摘要不符，已保留工作文件。",
        Network => "网络传输失败，请检查下载来源后重试。",
        FileFailed => "文件写入失败，请检查磁盘。",
        SaveFailed => "保存失败，请检查目录及磁盘后重试。",
        Cancelled => "操作已取消。",
        ResultUnknown => "操作结果尚未确认，请使用原请求重试。",
        Closed | StillStopping => "正在保存并退出。",
        Internal | NotReady => "应用服务暂时不可用。",
    }
}
/// 同一任务的进度以已写字节展示，持久检查点另列；停止后清除上一轮速率及在途工作数。
pub fn task(t: &TaskView) -> Value {
    let active = t.state == "downloading";
    let removing = t.state == "removing";
    let operation = if removing {
        if t.error.is_some() {
            "removeFailed"
        } else {
            "removing"
        }
    } else {
        match t.operation {
            Some(Operation::Preparing) => "checking",
            Some(Operation::Saving) => "pausing",
            _ => "",
        }
    };
    let error = t.error.map(message).unwrap_or("");
    let speed = if active { t.speed } else { 0 };
    let remaining = t
        .total_bytes
        .saturating_sub(t.written_bytes)
        .checked_div(speed)
        .map_or(-1, |s| s as i64);
    let facts = t.diagnostic.as_ref();
    let stage = facts.map_or("", |f| f.stage());
    let reason = if let Some(f) = facts.filter(|f| f.6 > 0) {
        format!("{error} HTTP {}", f.6)
    } else {
        error.to_owned()
    };
    json!({"id":t.id,"filename":t.filename,"directory":t.directory,"state":if removing{"paused"}else{&t.state},"operation":operation,
        "priority":t.priority,"provider":t.provider,"group":t.group,"generation":t.generation,"canRenew":t.plain_http && matches!(t.state.as_str(), "paused" | "failed"),
        "notice":if t.state=="finalizing" {error}else{match t.conversion{Some(Conversion::Converted)=>"已另存为同名 mp4，原 TS 文件已保留。",Some(Conversion::Failed)=>"转换为 mp4 失败，已保留原 TS 文件。",None=>""}},"error":reason,"errorStage":stage,"conversion":match t.conversion{Some(Conversion::Converted)=>"converted",Some(Conversion::Failed)=>"failed",None=>""},"errorEpoch":facts.map(|f|f.5),"removing":removing,"ranges":t.resumable==Some(true),"rangeKnown":t.resumable.is_some(),"restart":t.resumable==Some(false),
        "size":t.total_bytes,"downloaded":t.written_bytes,"saved":t.saved_bytes,"speed":speed,"remaining":remaining,"connections":t.connections,
        "runningConnections":t.running_connections.unwrap_or(0),"activeTransfers":if active{t.working}else{0},"waitingResources":if active{t.waiting}else{0},
        "errorChunk":facts.map_or(0,|f|f.2),"errorAttempts":facts.map_or(0,|f|f.3),"errorAttemptLimit":facts.map_or(0,|f|f.4),"retry":{"waiting":t.backoff.0,"attempt":t.backoff.1,"limit":t.backoff.2,"delaySeconds":t.backoff.3}})
}
/// 主动读取与推送都使用调度器的同一个有序快照，投递器不自增版本。
pub fn list(s: TaskSnapshot, state: &DesktopState) -> Value {
    let rows: Vec<_> = s.tasks.iter().map(task).collect();
    json!({"revision":s.revision,"view":{"tasks":rows,"defaultDirectory":state.default_directory,"closing":state.closing.load(Ordering::Acquire),"storageError":""}})
}
/// 区间的半开终点只在桌面边界转成闭区间；每个分块展示真实的已提交前缀。
pub fn detail(d: TaskDetails) -> Value {
    let mut result = task(&d.task);
    // 账本序号因工作窃取的拆分而追加，展示按文件位置排序；状态仍按账本序号取，不错位。
    let mut ordered: Vec<_> = d.ranges.iter().enumerate().collect();
    ordered.sort_by_key(|(_, r)| r.start);
    result["chunks"]=Value::Array(ordered.into_iter().map(|(i,r)|{
        let complete=r.saved==r.end-r.start;
        json!({"start":r.start,"end":r.end-1,"downloaded":r.saved,"complete":complete,"state":if complete{"complete"}else if d.task.state=="paused"{"paused"}else if d.task.state=="failed"{"failed"}else{d.task.chunks.get(i).copied().unwrap_or("waiting")}})
    }).collect());
    if let Some(m) = d.metrics {
        result["metrics"] = json!({
            "elapsedMs": m.elapsed_ms,
            "avgSpeed": m.avg_speed,
            "peakSpeed": m.peak_speed,
            "avgActiveConnections": m.avg_active_connections,
            "peakActiveConnections": m.peak_active_connections,
            "currentWindow": m.current_window,
            "effectiveCap": m.effective_cap,
            "errorEvents": m.error_events,
            "status429": m.status_429,
            "status503": m.status_503,
            "diskPressureEvents": m.disk_pressure_events,
            "slowReconnects": m.slow_reconnects,
            "ttfbAvgMs": m.ttfb_avg_ms,
            "ttfbMaxMs": m.ttfb_max_ms,
            "writeIoAvgUs": m.write_io_avg_us,
            "writeIoMaxUs": m.write_io_max_us,
            "slowWriteCount": m.slow_write_count,
            "queueWaitAvgUs": m.queue_wait_avg_us,
            "queueWaitMaxUs": m.queue_wait_max_us,
            "syncBlockedWrites": m.sync_blocked_writes,
            "syncCount": m.sync_count,
            "syncAvgUs": m.sync_avg_us,
            "syncMaxUs": m.sync_max_us,
            "stealCount": m.steal_count,
            "stealBytes": m.steal_bytes,
            "tailMs": m.tail_ms,
            "finalizeMs": m.finalize_ms,
            "rateLimited": m.rate_limited,
            "adjustments": m.adjustments.into_iter().map(|a| json!({
                "elapsedMs": a.elapsed_ms,
                "from": a.from,
                "to": a.to,
                "reason": a.reason.as_str(),
                "speedBps": a.speed_bps,
            })).collect::<Vec<_>>(),
            "rangeRates": m.range_rates.into_iter().map(|(index, bps)| json!({
                "index": index,
                "bps": bps,
            })).collect::<Vec<_>>(),
        });
    }
    result
}
