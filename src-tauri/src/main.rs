#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
mod bt;
mod cloud_login;
mod commands;
mod desktop;
mod native;
mod playback;
mod projection;

/// 先独占打开任务库，再创建窗口；任务服务持有数据库，保存确认完成后才允许销毁窗口。
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let data_directory = opentdm_app::resolve_data_directory(opentdm_app::LaunchOptions {
        executable: std::env::current_exe()?,
        data_directory: std::env::var_os("OPENTDM_V2_DATA_DIR").map(PathBuf::from),
        development: cfg!(debug_assertions),
        user_data_home: native::data_home(),
    })?;
    let service = opentdm_app::tasks::Application::open(data_directory.clone())?;
    let cloud = service.client().cloud;
    let bt = opentdm_app::bt::BtService::new(
        service.metadata()?,
        PathBuf::from(native::download_directory()),
    );
    tauri::async_runtime::block_on(bt.recover()).map_err(|_| "BT 任务恢复失败")?;
    // 浏览器缓存子目录也可能已被替换成链接；检查真正写入位置及全部祖先后才启动。
    let webview_directory = data_directory.join("webview2");
    opentdm_app::prepare_runtime_directory(&webview_directory)?;
    // 命令权限按窗口划分，业务拒绝与真正的窗口能力分别交付。
    tauri::Builder::default()
        .manage(desktop::DesktopState::new(
            webview_directory,
            service,
            bt,
            cloud,
        ))
        .invoke_handler(tauri::generate_handler![
            commands::read_bootstrap_status,
            commands::add_download,
            commands::add_downloads,
            commands::control_tasks,
            commands::read_hf_credential_status,
            commands::save_hf_token,
            commands::clear_hf_token,
            commands::scheduling,
            playback::playback,
            commands::set_task_connections,
            commands::renew_task_source,
            commands::cloud_panel,
            commands::cloud_action,
            commands::cloud_files,
            commands::read_task_list,
            commands::set_list_visibility,
            commands::pause_task,
            commands::resume_task,
            commands::retry_task,
            commands::copy_task_diagnostic,
            commands::reveal_completed_file,
            commands::choose_download_directory,
            commands::open_task_details,
            commands::select_task_details,
            commands::read_current_details,
            commands::close_details,
            commands::request_app_close,
            bt::bt_choose_torrent,
            bt::bt_preview,
            bt::bt_add,
            bt::bt_list,
            bt::bt_control,
            bt::bt_receipt,
            bt::bt_trackers,
        ])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            native::install_menu(app)?;
            desktop::create_main(app)?;
            desktop::publish_changes(app.handle().clone());
            desktop::maintain_cloud(app.handle().clone());
            Ok(())
        })
        .on_window_event(desktop::on_window_event)
        .run(tauri::generate_context!())?;
    Ok(())
}

/// 将启动配置或宿主错误作为失败返回，不能让失败启动表现为可用空任务库。
fn main() {
    if let Err(error) = run() {
        eprintln!("OpenTDM V2 启动失败：{error}");
        // 发布版没有控制台，启动失败必须有可见反馈，不能无声退出让用户误以为已运行。
        #[cfg(all(target_os = "macos", not(debug_assertions)))]
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("OpenTDM V2 启动失败")
            .set_description(error.to_string())
            .show();
        #[cfg(all(windows, not(debug_assertions)))]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            let message: Vec<u16> = format!("OpenTDM V2 启动失败：{error}")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let title: Vec<u16> = "OpenTDM V2".encode_utf16().chain(Some(0)).collect();
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    message.as_ptr(),
                    title.as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
        std::process::exit(1);
    }
}
