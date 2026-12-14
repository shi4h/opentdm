//! 原生能力只处理已验证的任务输出与本窗口的目录选择，不暴露任意 Shell 命令。
use crate::desktop::DesktopError;
use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::*,
        System::{Com::*, DataExchange::*, Memory::*},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};
type Result<T> = std::result::Result<T, DesktopError>;

/// 默认目录使用 Windows 下载已知文件夹，支持用户重定向，无法解析时由表单要求选择。
pub fn download_directory() -> String {
    unsafe {
        let Ok(path) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) else {
            return String::new();
        };
        let value = path.to_string().unwrap_or_default();
        CoTaskMemFree(Some(path.0.cast()));
        value
    }
}
/// 阻塞线程配对初始化 STA；所有 COM 对象在退出该线程单元前释放。
fn apartment<T>(work: impl FnOnce() -> windows::core::Result<T>) -> Result<T> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(|_| DesktopError::window())?;
    }
    let result = work();
    unsafe {
        CoUninitialize();
    }
    result.map_err(|_| DesktopError::window())
}
/// 原生选择器将有效的现有目录用作初始位置，用户取消返回空串，不修改页面输入。
pub fn directory(owner: isize, current: String) -> Result<String> {
    apartment(|| unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_PICKFOLDERS
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_NOCHANGEDIR,
        )?;
        if !current.is_empty() && std::path::Path::new(&current).is_dir() {
            if let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(current), None)
            {
                let _ = dialog.SetFolder(&item);
            }
        }
        // 只有用户取消是正常空结果，系统调用失败须返回错误。
        if let Err(err) = dialog.Show(Some(HWND(owner as _))) {
            if err.code() == windows::core::HRESULT::from_win32(1223) {
                return Ok(String::new());
            }
            return Err(err);
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(text?)
    })
}
/// 选择 `.torrent` 文件；用户取消返回 None，系统调用失败返回错误。
pub fn torrent_file(owner: isize) -> Result<Option<std::path::PathBuf>> {
    pick_file(owner, false)
}
pub fn player_file(owner: isize) -> Result<Option<std::path::PathBuf>> {
    pick_file(owner, true)
}
fn pick_file(owner: isize, player: bool) -> Result<Option<std::path::PathBuf>> {
    apartment(|| unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR,
        )?;
        let filters = [windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC {
            pszName: if player {
                w!("播放器程序")
            } else {
                w!("种子文件")
            },
            pszSpec: if player { w!("*.exe") } else { w!("*.torrent") },
        }];
        dialog.SetFileTypes(&filters)?;
        if let Err(err) = dialog.Show(Some(HWND(owner as _))) {
            if err.code() == windows::core::HRESULT::from_win32(1223) {
                return Ok(None);
            }
            return Err(err);
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(std::path::PathBuf::from(text?)))
    })
}
/// 使用系统 PIDL 选择磁盘上已核验的最终文件，避免路径转义和命令行参数歧义。
pub fn reveal(path: std::path::PathBuf) -> Result<()> {
    apartment(|| unsafe {
        let mut pidl = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut pidl, 0, None)?;
        let result = SHOpenFolderAndSelectItems(pidl, None, 0);
        CoTaskMemFree(Some(pidl.cast()));
        result
    })
}
/// 诊断文本在后端构造；剪贴板接收成功才移交内存所有权，失败回收原分配。
pub fn copy(owner: isize, text: &str) -> Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        OpenClipboard(Some(HWND(owner as _))).map_err(|_| DesktopError::window())?;
        let result = (|| -> windows::core::Result<()> {
            let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2)?;
            let ptr = GlobalLock(mem);
            if ptr.is_null() {
                let _ = GlobalFree(Some(mem));
                return Err(windows::core::Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast(), wide.len());
            let _ = GlobalUnlock(mem);
            // Windows 接管成功的 HGLOBAL，关闭剪贴板后其他程序才能读取。
            let transfer = EmptyClipboard().and_then(|_| SetClipboardData(13, Some(HANDLE(mem.0))));
            if transfer.is_err() {
                let _ = GlobalFree(Some(mem));
            }
            transfer.map(|_| ())
        })();
        let closed = CloseClipboard();
        result.and(closed).map_err(|_| DesktopError::window())
    }
}
/// 主窗口确认期间服务继续工作，默认按钮指向取消，避免误触后停止传输。
pub fn confirm(owner: isize) -> bool {
    unsafe {
        MessageBoxW(
            Some(HWND(owner as _)),
            w!("保存当前任务进度并退出 OpenTDM？"),
            w!("保存并退出"),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES
    }
}
/// 取得所属窗口句柄，供原生对话框作为父窗口。
pub fn webview_owner(window: &tauri::WebviewWindow) -> Result<isize> {
    window
        .hwnd()
        .map(|handle| handle.0 as isize)
        .map_err(|_| DesktopError::window())
}
/// 窗口事件中取得句柄；失败时返回 0，由系统对话框无父窗口显示。
pub fn window_owner(window: &tauri::Window) -> isize {
    window
        .hwnd()
        .map(|handle| handle.0 as isize)
        .unwrap_or_default()
}

/// Windows 发布版使用程序旁 `data-v2`，不使用用户数据主目录。
pub fn data_home() -> Option<std::path::PathBuf> {
    None
}
