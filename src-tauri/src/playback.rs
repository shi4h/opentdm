use crate::{
    desktop::{DesktopError, DesktopState},
    native,
};
use opentdm_app::media::{reports_position, Bookmark, Media, Session};
use serde_json::{json, Value};
use std::sync::atomic::AtomicU64;
use std::{path::Path, sync::atomic::Ordering};

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Playback {
    Status,
    Choose,
    Stop {
        session: Option<u64>,
    },
    History,
    Position {
        id: String,
        generation: i64,
        index: Option<usize>,
    },
    Save {
        session: u64,
        sequence: u64,
        position: u64,
        #[serde(default)]
        exiting: bool,
    },
    Files {
        id: String,
        generation: i64,
    },
    Play {
        #[serde(default)]
        internal: bool,
        #[serde(default)]
        resume: bool,
        previous: Option<u64>,
        id: String,
        generation: i64,
        index: Option<usize>,
    },
}
pub struct Playing {
    pub id: String,
    pub number: u64,
    pub internal: bool,
    pub session: Session,
    bookmark: Bookmark,
    sequence: u64,
}
static NEXT: AtomicU64 = AtomicU64::new(1);

fn error(message: &str) -> Value {
    json!({"error":message})
}

#[tauri::command]
pub async fn playback(
    request: Playback,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DesktopState>,
) -> Result<Value, DesktopError> {
    let db = state
        .service
        .lock()
        .await
        .metadata()
        .map_err(|_| DesktopError::window())?;
    let selected = match request {
        Playback::Choose => {
            let owner = native::webview_owner(&window)?;
            let path = tauri::async_runtime::spawn_blocking(move || native::player_file(owner))
                .await
                .map_err(|_| DesktopError::window())??;
            if let Some(path) = &path {
                if !path.is_file() || path.to_str().is_none() {
                    return Ok(error("请选择有效的播放器程序。"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if !path
                        .metadata()
                        .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                    {
                        return Ok(error("所选程序缺少执行权限。"));
                    }
                }
                #[cfg(windows)]
                if !path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
                {
                    return Ok(error("请选择播放器的 exe 文件。"));
                }
            }
            path.map(|p| p.to_string_lossy().into_owned())
        }
        Playback::Files { ref id, generation } => {
            let Ok(row) = state.bt.row(id).await else {
                return Ok(error("无法获取任务文件。"));
            };
            if row.generation != generation || row.state == "removing" {
                return Ok(error("任务已更新，请重新选择。"));
            }
            let files: Vec<_> = row
                .files
                .iter()
                .enumerate()
                .filter(|(_, f)| f.selected && f.size > 0)
                .map(|(i, f)| json!({"index":i,"name":f.path}))
                .collect();
            return Ok(json!({"files":files,"error":""}));
        }
        Playback::Stop { session } => {
            let mut current = state.playback.lock().await;
            if let Some(playing) = current.take_if(|p| session.is_none_or(|n| n == p.number)) {
                playing.session.close().await;
            }
            return Ok(json!({"error":""}));
        }
        Playback::History => {
            return Ok(match db.playback_history().await {
                Ok(history) => json!({"history":history,"error":""}),
                Err(_) => error("无法读取播放历史。"),
            });
        }
        Playback::Position {
            id,
            generation,
            index,
        } => {
            return Ok(match db.bookmark(id, generation, index).await {
                Ok(mark) => json!({"position":mark.position,"error":""}),
                Err(_) => error("文件状态已变化，请重新打开。"),
            });
        }
        Playback::Save {
            session,
            sequence,
            position,
            exiting,
        } => {
            let mut current = state.playback.lock().await;
            let Some(active) = current
                .as_mut()
                .filter(|p| p.internal && p.number == session)
            else {
                return Ok(error("播放会话已结束。"));
            };
            let (saved, stale) = if sequence <= active.sequence {
                (true, false)
            } else {
                match active.bookmark.save(position).await {
                    Ok(()) => (true, false),
                    Err(opentdm_app::media::Error::Changed) if exiting => (true, true),
                    Err(_) => (false, false),
                }
            };
            if saved {
                active.sequence = active.sequence.max(sequence);
            }
            if stale {
                if let Some(ended) = current.take() {
                    ended.session.close().await;
                }
            }
            if exiting {
                if let Some(ack) = state.playback_flush.lock().await.take() {
                    let _ = ack.send(saved);
                }
            }
            return Ok(if saved {
                json!({"error":""})
            } else {
                error("无法保存播放位置。")
            });
        }
        _ => None,
    };
    let Ok(player) = db.external_player(selected).await else {
        return Ok(error("无法读取或保存播放器设置。"));
    };
    let mut current = state.playback.lock().await;
    if state.closing.load(Ordering::Acquire) {
        return Ok(error("应用正在关闭。"));
    }
    if let Playback::Play {
        id,
        generation,
        index,
        internal,
        resume,
        previous,
    } = request
    {
        if state.removing(&id) {
            return Ok(error("任务正在删除。"));
        }
        #[cfg(target_os = "linux")]
        if internal && !native::media_available().await {
            return Ok(error(
                "缺少 GStreamer 播放组件。请安装 gst-plugins-good，或选择外部播放器。",
            ));
        }
        if !internal && player.is_none() {
            return Ok(error("请先选择外部播放器。"));
        }
        let Ok(mark) = db.bookmark(id.clone(), generation, index).await else {
            return Ok(error("文件尚未就绪，请开始下载后重试。"));
        };
        if let Some(number) = previous {
            if !current.as_ref().is_some_and(|playing| {
                playing.internal && playing.number == number && playing.bookmark.same_file(&mark)
            }) {
                return Ok(error("文件已变化，请重新打开播放。"));
            }
        }
        let media = match index {
            None => Media::standard(db.clone(), id.clone(), generation).await,
            Some(index) => Media::torrent(state.bt.clone(), id.clone(), generation, index).await,
        };
        let Ok(media) = media else {
            return Ok(error("文件尚未就绪或任务已更新，请开始下载后重试。"));
        };
        // 外部播放器退出时可能回传最后的位置。内置播放器则保留到新会话就绪，
        // 避免切换期间任务再次更新导致 previous 失效。
        let mark = if let Some(old) = current.take_if(|playing| !playing.internal) {
            old.session.close().await;
            match db.bookmark(id.clone(), generation, index).await {
                Ok(latest) if latest.same_file(&mark) => latest,
                _ => return Ok(error("任务已更新，请重新打开。")),
            }
        } else {
            mark
        };
        let result = match (internal, &player) {
            (false, Some(path)) => {
                Session::launch(media, Path::new(path), mark.clone(), resume).await
            }
            _ => Session::embedded(media).await,
        };
        let Ok(session) = result else {
            return Ok(error("无法启动播放，请检查播放器设置。"));
        };
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let address = internal.then(|| session.address());
        let position = if resume { mark.position } else { 0 };
        if mark.save(mark.position).await.is_err() {
            session.close().await;
            return Ok(error("无法保存播放历史。"));
        }
        if let Some(old) = current.take() {
            old.session.close().await;
        }
        *current = Some(Playing {
            id,
            number,
            session,
            internal,
            bookmark: mark,
            sequence: 0,
        });
        return Ok(json!({"error":"","session":number,"address":address,"position":position}));
    }
    let active = current
        .as_ref()
        .filter(|playing| playing.session.active())
        .map(|playing| &playing.id);
    let reports = player
        .as_deref()
        .is_some_and(|p| reports_position(Path::new(p)));
    Ok(json!({"error":"","player":player.unwrap_or_default(),"active":active,"reports":reports}))
}
