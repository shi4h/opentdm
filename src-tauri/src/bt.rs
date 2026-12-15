//! BT 桌面命令：种子字节只在后端暂存，页面看到的只有预览、固定错误文案和进度，不含路径或种子内容。
use crate::{
    desktop::{DesktopError, DesktopState},
    native,
};
use opentdm_app::{
    bt::{BtAdd, BtSource, Error},
    metadata::BtSummary,
};
use serde_json::{json, Value};
use std::{io::Read, path::PathBuf};
use tauri::Emitter;

const MAX_TORRENT_BYTES: u64 = 10 * 1024 * 1024;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRequest {
    magnet: String,
    use_file: bool,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRequest {
    key: String,
    magnet: String,
    use_file: bool,
    directory: String,
    selected: Option<Vec<usize>>,
}
#[derive(serde::Deserialize)]
pub struct ControlRequest {
    id: String,
    action: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 固定文案，不回显种子名、路径或引擎内部错误。
pub fn message(error: &Error) -> &'static str {
    match error {
        // 区分本地输入无效和公网查找超时，避免用户反复修改已经识别的链接。
        Error::Source => "无法读取种子信息，请检查种子文件或重新选择文件。",
        Error::InvalidMagnet => "磁力链接缺少有效的 BT v1 哈希，请检查链接或选择 .torrent 文件。",
        Error::MetadataTimeout => {
            "已识别磁力链接，但 60 秒内未从节点获取到文件清单。请稍后重试或选择 .torrent 文件。"
        }
        Error::UnsafeName => "种子中含不安全的文件名，已拒绝。",
        Error::Directory => "下载目录不可用，或同名内容已存在。",
        Error::TaskCapacity => "已达到全局或 BT 同时下载任务上限，请稍后继续。",
        Error::PeerCapacity => "BT 连接名额已满，请暂停其他任务或停止做种后重试。",
        Error::Engine => "BT 引擎操作失败，请稍后重试。",
        Error::Metadata(opentdm_app::metadata::Error::Capacity) => "任务数达到上限。",
        Error::Metadata(_) => "保存失败，或该种子已存在。",
    }
}

fn row_json(row: &BtSummary) -> Value {
    let error = if row.state == "failed" {
        "下载失败，可继续重试。"
    } else {
        ""
    };
    json!({"id":row.id,"state":row.state,"name":row.folder_name,"infoHash":hex(&row.info_hash),
        "total":row.total,"saved":row.saved,"seed":row.seed,"error":error,
        "generation":row.generation,"files":row.files,"selectedFiles":row.selected_files})
}

/// 读取用户选择的种子，限制大小，避免异常大文件占满内存。
fn read_torrent(path: PathBuf) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_TORRENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_TORRENT_BYTES && !bytes.is_empty()).then_some(bytes)
}

fn source(magnet: &str, use_file: bool, state: &DesktopState) -> Result<BtSource, &'static str> {
    if use_file {
        let held = state.torrent.lock().map_err(|_| "应用服务暂时不可用。")?;
        return held
            .clone()
            .map(BtSource::Torrent)
            .ok_or("请先选择种子文件。");
    }
    let link = magnet.trim();
    if !link.to_ascii_lowercase().starts_with("magnet:?") || link.len() > 8192 {
        return Err("请输入有效的磁力链接。");
    }
    Ok(BtSource::Magnet(link.to_owned()))
}

fn preview_json(preview: &opentdm_app::bt::BtPreview) -> Value {
    json!({"name":preview.name,"infoHash":hex(&preview.info_hash),"total":preview.total,
        "trackersTruncated":preview.trackers_truncated,
        "files":preview.files.iter().enumerate().map(|(index,file)|json!({"index":index,"path":file.path,"size":file.size})).collect::<Vec<_>>()})
}

/// 弹出系统文件选择器，读取并暂存种子，随即解析预览。
#[tauri::command]
pub async fn bt_choose_torrent(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let owner = native::webview_owner(&window)?;
    let chosen = tauri::async_runtime::spawn_blocking(move || native::torrent_file(owner))
        .await
        .map_err(|_| DesktopError::window())??;
    let Some(path) = chosen else {
        return Ok(json!({"cancelled":true,"error":""}));
    };
    let Some(bytes) = tauri::async_runtime::spawn_blocking(move || read_torrent(path))
        .await
        .map_err(|_| DesktopError::window())?
    else {
        return Ok(json!({"cancelled":false,"error":"种子文件无法读取，或超过 10 MB。"}));
    };
    match state.bt.preview(&BtSource::Torrent(bytes.clone())).await {
        Ok(preview) => {
            *state.torrent.lock().map_err(|_| DesktopError::window())? = Some(bytes);
            Ok(json!({"cancelled":false,"error":"","preview":preview_json(&preview)}))
        }
        Err(error) => Ok(json!({"cancelled":false,"error":message(&error)})),
    }
}

/// 解析磁力或已暂存的种子；磁力需要联网取元数据，期间带超时。
#[tauri::command]
pub async fn bt_preview(
    request: SourceRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let source = match source(&request.magnet, request.use_file, &state) {
        Ok(source) => source,
        Err(text) => return Ok(json!({"error":text})),
    };
    Ok(match state.bt.preview(&source).await {
        Ok(preview) => json!({"error":"","preview":preview_json(&preview)}),
        Err(error) => json!({"error":message(&error)}),
    })
}

/// 登记后立即开始；登记成功而启动失败时仍返回任务，用户可从列表继续。
#[tauri::command]
pub async fn bt_add(
    request: AddRequest,
    app: tauri::AppHandle,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let source = match source(&request.magnet, request.use_file, &state) {
        Ok(source) => source,
        Err(text) => return Ok(json!({"id":"","error":text})),
    };
    let directory = if request.directory.trim().is_empty() {
        state.default_directory.clone()
    } else {
        request.directory
    };
    if directory.is_empty() {
        return Ok(json!({"id":"","error":"请选择下载目录。"}));
    }
    let added = state
        .bt
        .add(BtAdd {
            key: request.key,
            source,
            directory: PathBuf::from(directory),
            selected: request.selected,
        })
        .await;
    let result = match added {
        Ok((acceptance, row)) => {
            let (id, started, notice) = match acceptance {
                opentdm_app::metadata::BtAcceptance::Accepted(id) => match state.bt.start(&id).await
                {
                    Ok(_) => (id, true, ""),
                    // 保留 peer 额度或任务上限等具体原因，便于用户释放名额后继续启动。
                    Err(error) => (id, false, message(&error)),
                },
                opentdm_app::metadata::BtAcceptance::Existing(id) => (
                    id,
                    matches!(row.state.as_str(), "downloading" | "completed"),
                    "",
                ),
            };
            json!({"id":id,"error":"","started":started,"notice":notice})
        }
        Err(error) => json!({"id":"","error":message(&error),"notice":""}),
    };
    let _ = app.emit_to("main", "bt:changed", ());
    Ok(result)
}

#[tauri::command]
pub async fn bt_list(state: tauri::State<'_, DesktopState>) -> Result<Value, DesktopError> {
    let rows = state.bt.rows().await.map_err(|_| DesktopError::window())?;
    Ok(json!({"rows":rows.iter().map(row_json).collect::<Vec<_>>()}))
}

/// 开始、暂停、删除、做种开关；删除报告被保留的未知文件数量，不回显其路径。
#[tauri::command]
pub async fn bt_control(
    request: ControlRequest,
    app: tauri::AppHandle,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let id = request.id;
    let outcome: Result<Value, Error> = match request.action.as_str() {
        "start" => state.bt.start(&id).await.map(|_| json!({"kept":0})),
        "pause" => state
            .bt
            .pause(&id)
            .await
            .map(|row| pause_feedback(&row.state)),
        "seed" => state
            .bt
            .set_seed(&id, true)
            .await
            .map(|_| json!({"kept":0})),
        "unseed" => state
            .bt
            .set_seed(&id, false)
            .await
            .map(|_| json!({"kept":0})),
        "delete" => {
            let _removal = state.begin_removal(vec![id.clone()]).await;
            state
                .bt
                .delete(&id)
                .await
                .map(|report| json!({"kept":report.kept.len()}))
        }
        _ => return Ok(json!({"error":"不支持的操作。"})),
    };
    let _ = app.emit_to("main", "bt:changed", ());
    Ok(match outcome {
        Ok(mut value) => {
            if value.get("error").is_none() {
                value["error"] = json!("");
            }
            value
        }
        Err(error) => json!({"error":message(&error),"kept":0}),
    })
}

fn pause_feedback(state: &str) -> Value {
    let error = match state {
        "paused" => "",
        "failed" => "BT 下载已失败，请检查任务后重试。",
        _ => "任务状态已变化，请刷新列表。",
    };
    json!({"error":error,"kept":0})
}

#[test]
fn only_paused_is_a_successful_pause() {
    assert_eq!(pause_feedback("paused")["error"], "");
    assert_ne!(pause_feedback("failed")["error"], "");
    assert_ne!(pause_feedback("completed")["error"], "");
}

#[derive(serde::Deserialize)]
pub struct ReceiptRequest {
    id: String,
    generation: i64,
    start: u32,
}

#[tauri::command]
pub async fn bt_receipt(
    request: ReceiptRequest,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let files = state
        .bt
        .receipt(request.id, request.generation, request.start)
        .await
        .map_err(|_| DesktopError::window())?;
    Ok(
        json!({"files":files.into_iter().map(|(index, file)| json!({"index":index,"path":file.path,"size":file.size,"selected":file.selected})).collect::<Vec<_>>()}),
    )
}

#[derive(serde::Deserialize)]
pub struct TrackerRequest {
    id: String,
    generation: i64,
    edit: Option<TrackerEdit>,
}
#[derive(serde::Deserialize)]
struct TrackerEdit {
    keep: Vec<usize>,
    add: Vec<String>,
}

#[tauri::command]
pub async fn bt_trackers(
    request: TrackerRequest,
    app: tauri::AppHandle,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    match request.edit {
        None => match state
            .bt
            .tracker_labels(&request.id, request.generation)
            .await
        {
            Ok(labels) => Ok(json!({"error":"", "labels":labels})),
            Err(_) => Ok(json!({"error":"无法读取 Tracker，请刷新任务状态。", "labels":[]})),
        },
        Some(edit) => {
            let result = state
                .bt
                .edit_trackers(&request.id, request.generation, edit.keep, edit.add)
                .await;
            let _ = app.emit_to("main", "bt:changed", ());
            Ok(
                json!({"error": if result.is_ok() { "" } else { "Tracker 保存失败，请检查地址、凭据服务和任务状态。" }, "labels":[]}),
            )
        }
    }
}
