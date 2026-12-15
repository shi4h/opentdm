use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, serde::Serialize)]
pub struct DesktopError {
    pub code: &'static str,
    pub message: &'static str,
}

impl DesktopError {
    /// 窗口错误只说明可重试的桌面状态，不将系统内部参数回显给页面。
    pub fn window() -> Self {
        Self {
            code: "WINDOW_ERROR",
            message: "无法完成窗口操作，请重试。",
        }
    }
}

#[derive(Default, Clone, serde::Serialize)]
pub struct DetailSelection {
    pub id: String,
    pub revision: u64,
}

impl DetailSelection {
    /// 同一选择保持版本；切换或失效提升版本，先校验数值上限再修改身份。
    pub fn select(&mut self, id: &str, invalidate: bool) -> Result<Self, DesktopError> {
        if self.id != id || invalidate {
            let next = self
                .revision
                .checked_add(1)
                .filter(|value| *value <= MAX_SAFE_INTEGER)
                .ok_or(DesktopError {
                    code: "REVISION_LIMIT",
                    message: "窗口版本超出安全范围，请重启应用。",
                })?;
            self.id = id.to_owned();
            self.revision = next;
        }
        Ok(self.clone())
    }
}

pub struct DesktopState {
    pub service: tauri::async_runtime::Mutex<opentdm_app::tasks::Application>,
    pub client: opentdm_app::tasks::TaskClient,
    pub default_directory: String,
    pub bt: opentdm_app::bt::BtService,
    pub cloud: opentdm_app::metadata::cloud::CloudService,
    pub playback: tokio::sync::Mutex<Option<crate::playback::Playing>>,
    removing: Mutex<HashMap<String, usize>>,
    pub playback_flush: tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<bool>>>,
    pub cloud_login: tokio::sync::Mutex<()>,
    pub torrent: Mutex<Option<Vec<u8>>>,
    bt_stop: tokio::sync::Mutex<Option<tokio::task::JoinHandle<opentdm_app::bt::Result<()>>>>,
    pub prompting: AtomicBool,
    pub selection: Mutex<DetailSelection>,
    pub window_operation: tauri::async_runtime::Mutex<()>,
    pub closing: AtomicBool,
    pub details_closing: AtomicBool,
    pub list_hidden: AtomicBool,
    pub webview_directory: PathBuf,
}

/// 重叠的批次各自持有一份登记，错误或提前返回也会释放本批次。
pub(crate) struct Removal<'a> {
    counts: &'a Mutex<HashMap<String, usize>>,
    ids: Vec<String>,
}

impl Drop for Removal<'_> {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap();
        for id in &self.ids {
            if let Some(count) = counts.get_mut(id) {
                *count -= 1;
                if *count == 0 {
                    counts.remove(id);
                }
            }
        }
    }
}

impl DesktopState {
    /// 在起播锁内登记待删任务，释放锁后允许其他任务正常起播。
    pub(crate) async fn begin_removal(&self, ids: Vec<String>) -> Removal<'_> {
        let mut playing = self.playback.lock().await;
        {
            let mut counts = self.removing.lock().unwrap();
            for id in &ids {
                *counts.entry(id.clone()).or_default() += 1;
            }
        }
        let removal = Removal { counts: &self.removing, ids };
        if let Some(active) = playing.take_if(|p| removal.ids.contains(&p.id)) {
            active.session.close().await;
        }
        removal
    }

    /// 起播方持有 playback 锁，直到新会话安装完成。
    pub(crate) fn removing(&self, id: &str) -> bool {
        self.removing.lock().unwrap().contains_key(id)
    }

    pub async fn stop_playback(&self, ids: Option<&[String]>) {
        let mut playing = self.playback.lock().await;
        if playing
            .as_ref()
            .is_some_and(|p| ids.is_none_or(|targets| targets.contains(&p.id)))
        {
            if let Some(active) = playing.take() {
                active.session.close().await;
            }
        }
    }
    /// 桌面选择与展示可见性只存在内存中，不写入未来任务数据库。
    pub fn new(
        webview_directory: PathBuf,
        service: opentdm_app::tasks::Application,
        bt: opentdm_app::bt::BtService,
        cloud: opentdm_app::metadata::cloud::CloudService,
    ) -> Self {
        Self {
            client: service.client(),
            service: tauri::async_runtime::Mutex::new(service),
            default_directory: crate::native::download_directory(),
            bt,
            cloud,
            playback: Default::default(),
            removing: Default::default(),
            playback_flush: Default::default(),
            cloud_login: Default::default(),
            torrent: Mutex::new(None),
            bt_stop: Default::default(),
            prompting: AtomicBool::new(false),
            selection: Mutex::new(DetailSelection::default()),
            window_operation: tauri::async_runtime::Mutex::new(()),
            closing: AtomicBool::new(false),
            details_closing: AtomicBool::new(false),
            list_hidden: AtomicBool::new(false),
            webview_directory,
        }
    }
}

/// 创建主窗口并沿用既有主题尺寸；前端资源只从应用内嵌文件加载。
pub fn create_main(app: &tauri::App) -> tauri::Result<()> {
    let state = app.state::<DesktopState>();
    let title = if cfg!(debug_assertions) {
        "OpenTDM V2 · 开发预览"
    } else {
        "OpenTDM V2"
    };
    WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title(title)
        .inner_size(1100.0, 720.0)
        .min_inner_size(760.0, 520.0)
        .data_directory(state.webview_directory.clone())
        .build()?;
    Ok(())
}

/// 串行创建或复用唯一详情窗口；异步命令调用，避免 Windows UI 线程同步等待死锁。
pub async fn open_details(app: &AppHandle, id: &str) -> Result<(), DesktopError> {
    let state = app.state::<DesktopState>();
    let _operation = state.window_operation.lock().await;
    if state.closing.load(Ordering::SeqCst) || state.details_closing.load(Ordering::SeqCst) {
        return Err(DesktopError::window());
    }
    let selection = state
        .selection
        .lock()
        .map_err(|_| DesktopError::window())?
        .select(id, false)?;
    let window = if let Some(existing) = app.get_webview_window("details") {
        existing
    } else {
        WebviewWindowBuilder::new(app, "details", WebviewUrl::App("details.html".into()))
            .title("下载详情 — OpenTDM V2")
            .inner_size(720.0, 560.0)
            .min_inner_size(520.0, 420.0)
            .data_directory(state.webview_directory.clone())
            .build()
            .map_err(|_| DesktopError::window())?
    };
    // 创建途中主窗口可能已退出，迟到详情不能让应用成为没有主窗口的残留进程。
    if state.closing.load(Ordering::SeqCst) {
        let _ = window.destroy();
        return Err(DesktopError::window());
    }
    // 原生关闭可能发生在异步创建／复用期间，不能将正在销毁的窗口当作成功打开。
    if state.details_closing.load(Ordering::SeqCst) {
        return Err(DesktopError::window());
    }
    window.show().map_err(|_| DesktopError::window())?;
    window.set_focus().map_err(|_| DesktopError::window())?;
    app.emit_to("details", "details:selected", selection)
        .map_err(|_| DesktopError::window())
}

/// 首次启动核对遗留意图，后续有界重试。退出可中止远端等待，持久责任留给下次启动。
pub fn maintain_cloud(app: AppHandle) {
    if !app.state::<DesktopState>().cloud.enabled() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let state = app.state::<DesktopState>();
        while !state.closing.load(Ordering::Acquire) {
            let work = state.service.lock().await.source_work();
            if let Ok(work) = work {
                tokio::select! {
                    biased;
                    _ = work.cancellation.cancelled() => break,
                    _ = state.cloud.maintain() => {}
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });
}

/// 订阅已有任务版本，等待变化才读取；限频期间合并更新，终态会在最后一次投递中出现。
pub fn publish_changes(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<DesktopState>();
        let mut revisions = state.client.watch_revision();
        let mut last = tokio::time::Instant::now();
        while revisions.changed().await.is_ok() {
            let wait = if state.list_hidden.load(Ordering::Acquire) {
                2000
            } else {
                500
            };
            tokio::time::sleep_until(last + std::time::Duration::from_millis(wait)).await;
            revisions.borrow_and_update();
            if state.closing.load(Ordering::Acquire) {
                break;
            }
            if let Ok(snapshot) = state.client.list().await {
                let _ = app.emit_to(
                    "main",
                    "downloads:snapshot",
                    crate::projection::list(snapshot, &state),
                );
                // 仅在业务版本变化时通知已打开的详情，无需永久轮询终态。
                if app.get_webview_window("details").is_some() {
                    let _ = app.emit_to("details", "downloads:changed", ());
                }
            } else {
                let _ = app.emit_to("main", "downloads:changed", ());
            }
            last = tokio::time::Instant::now();
        }
    });
}
/// 关闭确认检查快照：覆盖任务列表、在途新增探测、BT 实时会话与媒体播放。
struct CloseActivity<'a> {
    tasks: Option<&'a [opentdm_app::tasks::TaskView]>,
    inflight: Option<bool>,
    bt_rows: Option<&'a [opentdm_app::metadata::BtSummary]>,
    bt_live: bool,
    playing: bool,
}

/// 仅在存在活动传输、排队、收尾、在途探测、实时 BT 做种／解析、媒体播放或状态无法确认时提示关闭确认。
fn needs_close_confirmation(activity: CloseActivity<'_>) -> bool {
    if activity.bt_live || activity.playing {
        return true;
    }
    let std_active = match activity.tasks {
        Some(list) => list.iter().any(|t| {
            t.operation.is_some()
                || matches!(
                    t.state.as_str(),
                    "queued" | "downloading" | "finalizing" | "removing"
                )
        }),
        None => true,
    };
    let inflight = activity.inflight.unwrap_or(true);
    // 重启后历史 seed=1 任务尚未实际做种，仅在处于下载／删除中或实时会话活跃时要求确认。
    let bt_active = match activity.bt_rows {
        Some(rows) => rows
            .iter()
            .any(|r| matches!(r.state.as_str(), "downloading" | "removing")),
        None => true,
    };
    std_active || inflight || bt_active
}
/// 无活动任务时直接安全保存退出；存在活动传输、探测、做种或播放时先弹窗确认，失败保留窗口以便重试。
async fn save_and_close(app: AppHandle, owner: isize) {
    let state = app.state::<DesktopState>();
    if !state.closing.load(Ordering::Acquire) {
        let tasks = state.client.list().await.ok();
        let inflight = state.client.resources().await.ok().map(|res| {
            res.active > 0
                || res.preparing > 0
                || res.submitting > 0
                || res.queued > 0
                || res.pending_save > 0
        });
        let bt_rows = state.bt.rows().await.ok();
        let bt_live = state.bt.has_active_work();
        let playing = state
            .playback
            .lock()
            .await
            .as_ref()
            .is_some_and(|p| p.session.active());
        let should_confirm = needs_close_confirmation(CloseActivity {
            tasks: tasks.as_ref().map(|s| s.tasks.as_slice()),
            inflight,
            bt_rows: bt_rows.as_deref(),
            bt_live,
            playing,
        });
        if should_confirm
            && !tauri::async_runtime::spawn_blocking(move || crate::native::confirm(owner))
                .await
                .unwrap_or(false)
        {
            state.prompting.store(false, Ordering::Release);
            return;
        }
    }
    state.closing.store(true, Ordering::Release);
    let flush = {
        let playing = state.playback.lock().await;
        if playing.as_ref().is_some_and(|p| p.internal) {
            let (sender, receiver) = tokio::sync::oneshot::channel();
            *state.playback_flush.lock().await = Some(sender);
            Some(receiver)
        } else {
            None
        }
    };
    let _ = app.emit_to("main", "downloads:shutdown", ());
    if let Some(receiver) = flush {
        // 窗口已销毁时使用最近的周期保存，避免阻塞退出。
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), receiver).await;
        state.playback_flush.lock().await.take();
        if matches!(result, Ok(Ok(false))) {
            state.closing.store(false, Ordering::Release);
            state.prompting.store(false, Ordering::Release);
            let _ = app.emit_to("main", "downloads:shutdown", "saveFailed");
            return;
        }
    }
    state.stop_playback(None).await;
    // Timeout leaves the same in-flight stop owned by the desktop; a retry joins it.
    let bt_saved = {
        let mut pending = state.bt_stop.lock().await;
        let handle = pending.get_or_insert_with(|| {
            let bt = state.bt.clone();
            tokio::spawn(async move { bt.stop().await })
        });
        match tokio::time::timeout(std::time::Duration::from_secs(10), handle).await {
            Ok(done) => {
                pending.take();
                matches!(done, Ok(Ok(())))
            }
            Err(_) => false,
        }
    };
    if !bt_saved {
        state.prompting.store(false, Ordering::Release);
        let _ = app.emit_to("main", "downloads:shutdown", "saveFailed");
        return;
    }
    let result = state
        .service
        .lock()
        .await
        .shutdown(true, std::time::Duration::from_secs(15))
        .await;
    if result.is_err() {
        // 先开放重试再投递故障，用户收到提示后立即点击也不会被旧确认占位吞掉。
        state.prompting.store(false, Ordering::Release);
        let _ = app.emit_to("main", "downloads:shutdown", "saveFailed");
        return;
    }
    if let Some(details) = app.get_webview_window("details") {
        let _ = app.emit_to("details", "details:closing", ());
        let _ = details.destroy();
    }
    // 数据库已关闭后结束应用事件循环，避免末窗销毁再次进入原生确认回调。
    app.exit(0);
}
/// 原生标题栏与页面关闭共用确认和保存流程，详情窗口只清理自身。
pub fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    let state = window.state::<DesktopState>();
    match (window.label(), event) {
        ("main", tauri::WindowEvent::CloseRequested { api, .. }) => {
            api.prevent_close();
            if !state.prompting.swap(true, Ordering::AcqRel) {
                let app = window.app_handle().clone();
                let owner = crate::native::window_owner(window);
                tauri::async_runtime::spawn(save_and_close(app, owner));
            }
        }
        ("details", tauri::WindowEvent::CloseRequested { .. }) => {
            // 在关闭请求时作废旧选择，而非等待旧实例的 Destroyed 再清空新窗口选择。
            if !state.details_closing.swap(true, Ordering::SeqCst) {
                if let Ok(mut selection) = state.selection.lock() {
                    let _ = selection.select("", true);
                }
                let _ = window
                    .app_handle()
                    .emit_to("details", "details:closing", ());
            }
        }
        ("details", tauri::WindowEvent::Destroyed) => {
            state.details_closing.store(false, Ordering::SeqCst);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A→B→A、无变化读取和任务失效必须产生不同的版本关系，防止旧详情覆盖新选择。
    #[test]
    fn selection_revisions_preserve_identity() {
        let mut selection = DetailSelection::default();
        assert_eq!(selection.select("A", false).unwrap().revision, 1);
        assert_eq!(selection.select("A", false).unwrap().revision, 1);
        assert_eq!(selection.select("B", false).unwrap().revision, 2);
        assert_eq!(selection.select("A", false).unwrap().revision, 3);
        assert_eq!(selection.select("", true).unwrap().revision, 4);
    }
    /// 超出 JS 整数范围时保持旧选择不变，不先改身份再返回失败。
    #[test]
    fn unsafe_revision_does_not_mutate_selection() {
        let mut selection = DetailSelection {
            id: "A".into(),
            revision: MAX_SAFE_INTEGER,
        };
        assert!(selection.select("B", false).is_err());
        assert_eq!(selection.id, "A");
    }
    /// 空列表及仅含静止任务时无需弹窗打断关闭；存在下载、探测、实时做种、播放或查询失败时保留确认。
    #[test]
    fn close_confirmation_only_when_work_is_active() {
        let sample_bt = |state: &str, seed: bool| opentdm_app::metadata::BtSummary {
            id: "bt-1".into(),
            state: state.into(),
            generation: 1,
            folder_name: "demo".into(),
            info_hash: [0; 20],
            total: 100,
            saved: 100,
            seed,
            files: 1,
            selected_files: 1,
        };
        fn check(
            tasks: Option<&[opentdm_app::tasks::TaskView]>,
            inflight: Option<bool>,
            bt_rows: Option<&[opentdm_app::metadata::BtSummary]>,
            bt_live: bool,
            playing: bool,
        ) -> bool {
            needs_close_confirmation(CloseActivity {
                tasks,
                inflight,
                bt_rows,
                bt_live,
                playing,
            })
        }
        assert!(!check(Some(&[]), Some(false), Some(&[]), false, false));
        assert!(check(None, Some(false), Some(&[]), false, false));
        assert!(check(Some(&[]), None, Some(&[]), false, false));
        assert!(check(Some(&[]), Some(false), None, false, false));

        assert!(check(Some(&[]), Some(true), Some(&[]), false, false));
        assert!(check(Some(&[]), Some(false), Some(&[]), true, false));
        assert!(check(Some(&[]), Some(false), Some(&[]), false, true));

        assert!(!check(
            Some(&[]),
            Some(false),
            Some(&[sample_bt("completed", false)]),
            false,
            false
        ));
        assert!(!check(
            Some(&[]),
            Some(false),
            Some(&[sample_bt("paused", false)]),
            false,
            false
        ));
        // 重启后未实际做种的 seed=1 历史已完成任务不误弹窗，真正活跃做种由 bt_live 确认。
        assert!(!check(
            Some(&[]),
            Some(false),
            Some(&[sample_bt("completed", true)]),
            false,
            false
        ));
        assert!(check(
            Some(&[]),
            Some(false),
            Some(&[sample_bt("completed", true)]),
            true,
            false
        ));
        assert!(check(
            Some(&[]),
            Some(false),
            Some(&[sample_bt("downloading", false)]),
            false,
            false
        ));
    }
}
