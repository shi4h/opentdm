//! Linux 与 macOS 共用文件对话框和剪贴板。
use crate::desktop::DesktopError;
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use std::{path::PathBuf, process::Command};
type Result<T> = std::result::Result<T, DesktopError>;

/// 默认使用系统下载目录，无法解析时由表单要求选择。
pub fn download_directory() -> String {
    dirs::download_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}
/// 有效的现有目录作为初始位置；用户取消返回空串，不修改页面输入。
pub fn directory(_owner: isize, current: String) -> Result<String> {
    let mut dialog = FileDialog::new();
    if !current.is_empty() && std::path::Path::new(&current).is_dir() {
        dialog = dialog.set_directory(&current);
    }
    Ok(dialog
        .pick_folder()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default())
}
pub fn player_file(_owner: isize) -> Result<Option<PathBuf>> {
    let dialog = FileDialog::new().set_title("选择外部播放器程序");
    #[cfg(target_os = "linux")]
    return Ok(dialog.set_directory("/usr/bin").pick_file());
    #[cfg(target_os = "macos")]
    {
        let Some(path) = dialog.set_directory("/Applications").pick_file() else {
            return Ok(None);
        };
        if !path.is_dir() || path.extension().is_none_or(|ext| ext != "app") {
            return Ok(Some(path));
        }
        // 只接受用户选中的应用包内的单组件可执行文件名。
        let output = Command::new("/usr/bin/plutil")
            .args(["-extract", "CFBundleExecutable", "raw", "-o", "-"])
            .arg(path.join("Contents/Info.plist"))
            .output()
            .map_err(|_| DesktopError::window())?;
        let name = std::str::from_utf8(&output.stdout)
            .map_err(|_| DesktopError::window())?
            .trim_end();
        if !output.status.success() || std::path::Path::new(name).file_name() != Some(name.as_ref())
        {
            return Err(DesktopError::window());
        }
        Ok(Some(path.join("Contents/MacOS").join(name)))
    }
}
/// 选择 `.torrent` 文件；用户取消返回 None。
pub fn torrent_file(_owner: isize) -> Result<Option<PathBuf>> {
    Ok(FileDialog::new()
        .add_filter("种子文件", &["torrent"])
        .pick_file())
}
/// 在文件管理器中打开已核验最终文件所在目录；不同桌面环境没有统一的“选中文件”接口，故只打开目录。
#[cfg(target_os = "linux")]
pub fn reveal(path: PathBuf) -> Result<()> {
    let folder = path
        .parent()
        .map(PathBuf::from)
        .ok_or_else(DesktopError::window)?;
    Command::new("xdg-open")
        .arg(folder)
        .spawn()
        .map(|_| ())
        .map_err(|_| DesktopError::window())
}
#[cfg(target_os = "macos")]
pub fn reveal(path: PathBuf) -> Result<()> {
    Command::new("/usr/bin/open")
        .arg("-R")
        .arg(path)
        .status()
        .ok()
        .filter(|status| status.success())
        .map(|_| ())
        .ok_or_else(DesktopError::window)
}
/// 诊断文本在后端构造；Wayland 下剪贴板内容需由进程保持，故在 arboard 实例存活期内设置。
pub fn copy(_owner: isize, text: &str) -> Result<()> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text.to_owned()))
        .map_err(|_| DesktopError::window())
}
/// 主窗口确认期间服务继续工作；只有明确选择“是”才返回 true。
pub fn confirm(_owner: isize) -> bool {
    // rfd 的 Linux 消息框使用 Zenity。KDE 发行版通常提供 KDialog。
    #[cfg(target_os = "linux")]
    if std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .any(|d| d.eq_ignore_ascii_case("KDE"))
    {
        match Command::new("kdialog")
            .args([
                "--title",
                "保存并退出",
                "--yesno",
                "保存当前任务进度并退出 OpenTDM？",
            ])
            .status()
        {
            Ok(status) => return status.success(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    MessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title("保存并退出")
        .set_description("保存当前任务进度并退出 OpenTDM？")
        .set_buttons(MessageButtons::YesNo)
        .show()
        == MessageDialogResult::Yes
}
/// rfd 对话框不使用 Windows 窗口句柄。
pub fn webview_owner(_window: &tauri::WebviewWindow) -> Result<isize> {
    Ok(0)
}
/// rfd 对话框不使用 Windows 窗口句柄。
pub fn window_owner(_window: &tauri::Window) -> isize {
    0
}

/// macOS 使用 Application Support，Linux 遵循 `$XDG_DATA_HOME`，缺省 `~/.local/share`。
pub fn data_home() -> Option<PathBuf> {
    dirs::data_dir()
}

/// 缺少自动音频输出组件会导致 WebKit 在初始化媒体管线时卡住。
#[cfg(target_os = "linux")]
pub async fn media_available() -> bool {
    static AVAILABLE: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    *AVAILABLE
        .get_or_init(|| async {
            tokio::task::spawn_blocking(|| {
                use std::process::{Command, Stdio};
                Command::new("/usr/bin/gst-inspect-1.0")
                    .arg("autoaudiosink")
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map_or(true, |status| status.success())
            })
            .await
            .unwrap_or(true)
        })
        .await
}

/// Cmd+Q 和主窗口关闭共用保存流程。AppKit 默认的 terminate: 会直接退出进程。
#[cfg(target_os = "macos")]
pub fn install_menu(app: &tauri::App) -> tauri::Result<()> {
    use tauri::{
        menu::{Menu, MenuItem, SubmenuBuilder},
        Manager,
    };
    let quit = MenuItem::with_id(app, "save-quit", "退出 OpenTDM V2", true, Some("Cmd+Q"))?;
    let application = SubmenuBuilder::new(app, "OpenTDM V2")
        .about(None)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .separator()
        .item(&quit)
        .build()?;
    let edit = SubmenuBuilder::new(app, "编辑")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let window = SubmenuBuilder::new(app, "窗口")
        .minimize()
        .maximize()
        .separator()
        .close_window()
        .build()?;
    app.set_menu(Menu::with_items(app, &[&application, &edit, &window])?)?;
    app.on_menu_event(|app, event| {
        if event.id() == "save-quit" {
            if let Some(main) = app.get_webview_window("main") {
                let _ = main.close();
            }
        }
    });
    Ok(())
}
