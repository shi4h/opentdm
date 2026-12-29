use crate::{
    desktop::{self, DesktopError, DesktopState, DetailSelection},
    native, projection,
};
use opentdm_app::metadata::cloud::{Action, CloudError, Panel};
use opentdm_app::tasks::{self, AddRequest, BatchAddRequest, BatchControlRequest, ErrorCode};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use tauri::{Emitter, Manager};
#[derive(serde::Deserialize)]
pub struct TaskRequest {
    id: String,
}
#[derive(serde::Deserialize)]
pub struct VisibilityRequest {
    hidden: bool,
}
#[derive(serde::Deserialize)]
pub struct TokenRequest {
    token: String,
}
#[derive(serde::Deserialize)]
pub struct ConnectionsRequest {
    priority: Option<u8>,
    id: String,
    connections: u8,
}
#[derive(serde::Deserialize)]
pub struct DirectoryRequest {
    current: String,
}

#[derive(serde::Deserialize)]
pub struct CloudPage {
    page: u32,
}

#[tauri::command]
pub async fn cloud_panel(
    request: CloudPage,
    state: tauri::State<'_, DesktopState>,
) -> Result<Panel, DesktopError> {
    state
        .cloud
        .panel(request.page)
        .await
        .map_err(|_| DesktopError::window())
}

/// 登录和清理都登记为可取消的来源工作，页面只传账号或副本标识。
#[tauri::command]
pub async fn cloud_action(
    request: Action,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    if state.closing.load(Ordering::Acquire) {
        return Err(DesktopError::window());
    }
    let work = state
        .service
        .lock()
        .await
        .source_work()
        .map_err(|_| DesktopError::window())?;
    let result = tokio::select! {
        biased;
        _ = work.cancellation.cancelled() => return Err(DesktopError::window()),
        result = state.cloud.apply(request) => result,
    };
    let error = match result {
        Ok(()) => "",
        Err(CloudError::Unavailable) => "此网盘暂未接入。",
        Err(CloudError::LoginRequired) => "请重新登录原账号。",
        Err(CloudError::Consent) => "请用原账号重新授权。",
        Err(CloudError::Permission) => "当前账号缺少访问权限。",
        Err(CloudError::Review | CloudError::Changed) => "副本信息已变化，请到网盘核对。",
        Err(CloudError::Retry) => "网盘暂时无法确认结果，请稍后重试。",
        Err(CloudError::Storage(opentdm_app::metadata::Error::ResultUnknown)) => {
            return Err(DesktopError::window())
        }
        Err(CloudError::Storage(opentdm_app::metadata::Error::CredentialUnavailable)) => {
            "无法访问系统凭据存储。"
        }
        Err(_) => "操作失败，请刷新后重试。",
    };
    Ok(json!({"error":error, "notice":""}))
}
/// 只有服务成功打开后才创建窗口，启动状态与实际能力一致。
#[tauri::command]
pub fn read_bootstrap_status() -> Value {
    json!({"version":env!("CARGO_PKG_VERSION"),"downloadsReady":opentdm_app::downloads_ready(),"message":""})
}
/// 通信或提交结果未知使用拒绝的 Promise，让提交闸门保留原身份。
fn known<T>(result: tasks::Result<T>) -> Result<tasks::Result<T>, DesktopError> {
    if result
        .as_ref()
        .is_err_and(|e| e.code == ErrorCode::ResultUnknown)
    {
        return Err(DesktopError::window());
    }
    Ok(result)
}
/// 命令回执只含受控错误和通知，数据库确认成功后才提示成功。
fn action(result: tasks::Result<()>, notice: &str) -> Result<Value, DesktopError> {
    Ok(match known(result)? {
        Ok(()) => json!({"error":"","notice":notice}),
        Err(e) => json!({"error":projection::message(e.code),"notice":""}),
    })
}
/// 单项新增使用前端冻结的提交身份，回执不包含来源或凭据。
#[tauri::command]
pub async fn add_download(
    request: AddRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    Ok(match known(state.client.add(request).await)? {
        Ok(r) => json!({"id":r.id,"field":"","error":""}),
        Err(e) => {
            json!({"id":"","field":e.field.unwrap_or("form"),"error":projection::message(e.code)})
        }
    })
}
/// 批量新增沿用服务返回的逐项结果和稳定 key，拒绝信封保留明确原因。
#[tauri::command]
pub async fn add_downloads(
    request: BatchAddRequest,
    app: tauri::AppHandle,
) -> Result<Value, DesktopError> {
    let state = app.state::<DesktopState>();
    let result = known(state.client.add_batch(request).await)?;
    let _ = app.emit_to("main", "downloads:changed", ());
    Ok(match result {
        Ok(r) => json!(r),
        Err(e) => {
            json!({"items":[],"accepted":0,"rejected":0,"error":projection::message(e.code),"field":e.field.unwrap_or("form")})
        }
    })
}
/// 只将点击时固定的任务身份交给调度器，删除完成以后由真实列表反映结果。
#[tauri::command]
pub async fn control_tasks(
    request: BatchControlRequest,
    app: tauri::AppHandle,
) -> Result<Value, DesktopError> {
    let state = app.state::<DesktopState>();
    let _removal = if matches!(request.action, tasks::ControlAction::Remove) {
        Some(state.begin_removal(request.ids.clone()).await)
    } else {
        None
    };
    let result = known(state.client.control_batch(request).await)?;
    let _ = app.emit_to("main", "downloads:changed", ());
    Ok(match result {
        Ok(r) => json!(r),
        Err(e) => json!({"items":[],"error":projection::message(e.code)}),
    })
}
/// 状态只表示当前 Windows 用户能读取凭据，错误不回显敏感信息。
#[tauri::command]
pub async fn read_hf_credential_status(
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let pending = state.service.lock().await.hf_token_status();
    Ok(match known(pending.await)? {
        Ok(configured) => json!({"configured":configured,"error":""}),
        Err(e) => json!({"configured":false,"error":projection::message(e.code)}),
    })
}
/// 参数只进入 DPAPI 保存操作；更改 Token 无须调度下载。
#[tauri::command]
pub async fn save_hf_token(
    request: TokenRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let pending = state.service.lock().await.save_hf_token(request.token);
    action(pending.await, "凭据已保存。")
}
/// 清除当前 V2 空间中的密文，状态由独立读取确认。
#[tauri::command]
pub async fn clear_hf_token(state: tauri::State<'_, DesktopState>) -> Result<Value, DesktopError> {
    let pending = state.service.lock().await.clear_hf_token();
    action(pending.await, "凭据已清除。")
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulingRequest {
    config: Option<tasks::Scheduling>,
}

#[tauri::command]
pub async fn scheduling(
    request: SchedulingRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<tasks::Scheduling, DesktopError> {
    let config = state
        .client
        .scheduling(request.config)
        .await
        .map_err(|_| DesktopError::window())?;
    if request.config.is_some() {
        state.bt.refresh_rates();
    }
    Ok(config)
}
/// 本轮活动并发保持捕获的设置，下一轮读取已保存偏好。
#[tauri::command]
pub async fn set_task_connections(
    request: ConnectionsRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    action(
        state
            .client
            .set_preferences(request.id, request.connections, request.priority)
            .await,
        "并发上限与优先级已保存。",
    )
}
/// 地址只从主窗口单向传入，回执使用固定文案。只有明确版本冲突才提供放弃断点的选择。
#[tauri::command]
pub async fn renew_task_source(
    request: tasks::RenewRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let restart = request.restart;
    let result = state.client.renew_source(request).await;
    let can_restart = !restart && matches!(&result, Err(e) if e.code == ErrorCode::SourceChanged);
    let mut response = action(result, "下载地址已更新，任务已入队。")?;
    response["canRestart"] = json!(can_restart);
    Ok(response)
}
/// 首次读取与后续推送共用同一投影函数和任务版本。
#[tauri::command]
pub async fn read_task_list(state: tauri::State<'_, DesktopState>) -> Result<Value, DesktopError> {
    Ok(projection::list(
        state
            .client
            .list()
            .await
            .map_err(|_| DesktopError::window())?,
        &state,
    ))
}
/// 当前 WebView 是否可见决定事件合并间隔。
#[tauri::command]
pub fn set_list_visibility(request: VisibilityRequest, state: tauri::State<'_, DesktopState>) {
    state.list_hidden.store(request.hidden, Ordering::Release);
}
/// 等待原任务写入停止及检查点提交。
#[tauri::command]
pub async fn pause_task(
    request: TaskRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    action(state.client.pause(request.id).await, "任务已暂停。")
}
/// 继续前核对来源与工作对象，保持原任务身份。
#[tauri::command]
pub async fn resume_task(
    request: TaskRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    action(state.client.resume(request.id).await, "已接收继续请求。")
}
/// 在原任务上重新校验或继续处理发布。
#[tauri::command]
pub async fn retry_task(
    request: TaskRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    action(state.client.retry(request.id).await, "已接收重试请求。")
}
/// 仅复制任务身份、固定错误和计数，不包含原始来源或服务端正文。
#[tauri::command]
pub async fn copy_task_diagnostic(
    request: TaskRequest,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let d = state
        .client
        .details(request.id)
        .await
        .map_err(|_| DesktopError::window())?;
    let text = format!(
        "任务 {}\n状态 {}\n已保存 {} / {} 字节\n错误 {}",
        d.task.id,
        d.task.state,
        d.task.saved_bytes,
        d.task.total_bytes,
        d.task.error.map(projection::message).unwrap_or("无")
    );
    let text = if let Some(f) = d.task.diagnostic {
        format!(
            "{text}\n阶段 {}\n分块 {}\n已尝试 {} / {} 次\nHTTP 状态 {}\n失败时间（Unix 秒）{}",
            f.stage(),
            f.2,
            f.3,
            f.4,
            f.6,
            f.5
        )
    } else {
        text
    };
    let text = if let Some(m) = d.metrics {
        let peak_speed = m
            .peak_speed
            .map_or_else(|| "暂无样本".to_owned(), |bps| format!("{bps} B/s"));
        format!(
            "{text}\n性能摘要：耗时 {} ms｜均速 {} B/s｜峰值 {}｜活跃并发均值 {:.2} / 峰值 {}｜并发窗口 {} / 上限 {}\n网络事件：错误 {}｜429 {}｜503 {}｜慢连接重连 {}｜首字节均值 {} ms / 峰值 {} ms\n磁盘与拆分：磁盘压力 {}｜慢写 {}｜写盘均值 {} us / 峰值 {} us｜同步 {} 次（均值 {} us / 峰值 {} us，阻挡写入 {}）｜动态拆分 {} 次（{} 字节）｜尾部 {} ms｜校验发布 {} ms",
            m.elapsed_ms,
            m.avg_speed,
            peak_speed,
            m.avg_active_connections,
            m.peak_active_connections,
            m.current_window,
            m.effective_cap,
            m.error_events,
            m.status_429,
            m.status_503,
            m.slow_reconnects,
            m.ttfb_avg_ms,
            m.ttfb_max_ms,
            m.disk_pressure_events,
            m.slow_write_count,
            m.write_io_avg_us,
            m.write_io_max_us,
            m.sync_count,
            m.sync_avg_us,
            m.sync_max_us,
            m.sync_blocked_writes,
            m.steal_count,
            m.steal_bytes,
            m.tail_ms,
            m.finalize_ms,
        )
    } else {
        text
    };
    native::copy(native::webview_owner(&window)?, &text)?;
    action(Ok(()), "诊断已复制。")
}
/// 从已完成记录取文件路径并核对实际对象，系统定位只接收核验过的路径。
#[tauri::command]
pub async fn reveal_completed_file(
    request: TaskRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let pending = state.service.lock().await.completed_path(request.id);
    let path = match pending.await {
        Ok(path) => path,
        Err(e) => return action(Err(e), ""),
    };
    tauri::async_runtime::spawn_blocking(move || native::reveal(path))
        .await
        .map_err(|_| DesktopError::window())??;
    action(Ok(()), "已在资源管理器中定位文件。")
}
/// 模态选择器在独立 STA 运行，UI 和后台下载可继续响应。
#[tauri::command]
pub async fn choose_download_directory(
    request: DirectoryRequest,
    window: tauri::WebviewWindow,
) -> Result<String, DesktopError> {
    let owner = native::webview_owner(&window)?;
    tauri::async_runtime::spawn_blocking(move || native::directory(owner, request.current))
        .await
        .map_err(|_| DesktopError::window())?
}
/// 打开唯一详情窗口；空 ID 用于合法空态，当前不认领不存在的任务。
#[tauri::command]
pub async fn open_task_details(
    request: TaskRequest,
    app: tauri::AppHandle,
) -> Result<(), DesktopError> {
    desktop::open_details(&app, &request.id).await
}
/// 选择只影响已经打开的详情，不在主列表焦点变化时偷偷创建新窗口。
#[tauri::command]
pub async fn select_task_details(
    request: TaskRequest,
    app: tauri::AppHandle,
) -> Result<(), DesktopError> {
    let state = app.state::<DesktopState>();
    let _operation = state.window_operation.lock().await;
    if state.closing.load(Ordering::SeqCst) {
        return Err(DesktopError::window());
    }
    if app.get_webview_window("details").is_none() {
        return Ok(());
    }
    let selection = state
        .selection
        .lock()
        .map_err(|_| DesktopError::window())?
        .select(&request.id, false)?;
    app.emit_to("details", "details:selected", selection)
        .map_err(|_| DesktopError::window())
}

#[derive(serde::Serialize)]
pub struct CurrentDetails {
    #[serde(flatten)]
    selection: DetailSelection,
    task: Option<Value>,
}

/// 绑定读取发起时的选择，单任务消失只在版本仍相同时清空；旧版本由前端丢弃。
#[tauri::command]
pub async fn read_current_details(
    state: tauri::State<'_, DesktopState>,
) -> Result<CurrentDetails, DesktopError> {
    let selection = state
        .selection
        .lock()
        .map_err(|_| DesktopError::window())?
        .clone();
    if selection.id.is_empty() {
        return Ok(CurrentDetails {
            selection,
            task: None,
        });
    }
    match state.client.details(selection.id.clone()).await {
        Ok(d) => Ok(CurrentDetails {
            selection,
            task: Some(projection::detail(d)),
        }),
        Err(err) if err.code == ErrorCode::NotFound => {
            let mut current = state.selection.lock().map_err(|_| DesktopError::window())?;
            if current.revision == selection.revision {
                current.select("", false)?;
            }
            let cleared = if current.id.is_empty() {
                current.clone()
            } else {
                selection
            };
            Ok(CurrentDetails {
                selection: cleared,
                task: None,
            })
        }
        Err(_) => Err(DesktopError::window()),
    }
}
/// 关闭只能作用于调用方详情窗口，不能借参数关闭主窗口或结束应用。
#[tauri::command]
pub fn close_details(window: tauri::WebviewWindow) -> Result<(), DesktopError> {
    if window.label() != "details" {
        return Err(DesktopError::window());
    }
    window.close().map_err(|_| DesktopError::window())
}
/// 主窗口关闭进入统一原生生命周期；当前无任务，未来在该生命周期接入保存协议。
#[tauri::command]
pub fn request_app_close(window: tauri::WebviewWindow) -> Result<(), DesktopError> {
    if window.label() != "main" {
        return Err(DesktopError::window());
    }
    window.close().map_err(|_| DesktopError::window())
}

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum CloudFiles {
    Login {
        provider: Option<opentdm_app::metadata::cloud::Provider>,
        challenge: Option<String>,
    },
    Browse(opentdm_app::metadata::cloud::BrowseRequest),
    Submit(opentdm_app::metadata::cloud::Selection),
    Bind {
        id: String,
        generation: i64,
        account: String,
        group: String,
    },
}
#[tauri::command]
pub async fn cloud_files(
    app: tauri::AppHandle,
    request: CloudFiles,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    if state.closing.load(Ordering::Acquire) {
        return Ok(json!({"error":"应用正在关闭。"}));
    }
    let work = state
        .service
        .lock()
        .await
        .source_work()
        .map_err(|_| DesktopError::window())?;
    let operation = async {
        match request {
            CloudFiles::Login {
                provider,
                challenge,
            } => {
                use opentdm_app::metadata::cloud::Provider;
                match provider.unwrap_or(Provider::Quark) {
                    Provider::Quark => state.cloud.quark_login(challenge).await,
                    Provider::Aliyun => state.cloud.aliyun_login(challenge).await,
                    provider => crate::cloud_login::authorize(
                        &app,
                        &state.cloud,
                        provider,
                        &state.webview_directory,
                        &state.cloud_login,
                    )
                    .await
                    .map(|_| json!({"state":"done"})),
                }
            }
            CloudFiles::Browse(input) => state.cloud.browse(input).await.map(|list| json!(list)),
            CloudFiles::Submit(input) => state.client.submit_cloud(input).await.map(|results| {
                let items: Vec<_> = results
                    .into_iter()
                    .map(|result| {
                        let error = match result.error {
                            Some(opentdm_app::tasks::ErrorCode::CloudDirect) => {
                                "已跳过，无法免转存。请重新打开分享并选择转存策略。"
                            }
                            code => code.map(projection::message).unwrap_or(""),
                        };
                        json!({
                            "item": result.item, "task": result.task,
                            "duplicate": result.duplicate, "error": error
                        })
                    })
                    .collect();
                json!({"items": items})
            }),
            CloudFiles::Bind {
                id,
                generation,
                account,
                group,
            } => state
                .cloud
                .bind(
                    opentdm_app::metadata::TaskVersion {
                        task_id: id,
                        generation,
                    },
                    account,
                    group,
                )
                .await
                .map(|_| json!({"state":"done"})),
        }
    };
    let outcome = tokio::select! {
        biased;
        _ = work.cancellation.cancelled() => return Err(DesktopError::window()),
        result = operation => result,
    };
    let message = match outcome {
        Ok(value) => return Ok(value),
        Err(CloudError::Storage(opentdm_app::metadata::Error::ResultUnknown)) => {
            return Err(DesktopError::window())
        }
        Err(CloudError::LoginRequired) => "登录窗口已关闭或授权已过期，请重新登录。",
        Err(CloudError::Permission) => "请核对提取码、分享有效期和账号权限。",
        Err(CloudError::Changed) => "文件版本已变化，已保留原断点。",
        Err(CloudError::Storage(opentdm_app::metadata::Error::Capacity)) => {
            "目录条目过多，请分目录选择。"
        }
        Err(CloudError::Storage(opentdm_app::metadata::Error::CredentialUnavailable)) => {
            "无法访问系统凭据存储。"
        }
        Err(CloudError::Storage(_)) => "请核对分享链接、文件选择和保存目录。",
        Err(CloudError::Configuration) => "阿里云盘登录暂未开放。",
        Err(_) => "访问网盘失败，请稍后重试。",
    };
    Ok(json!({"error":message}))
}
