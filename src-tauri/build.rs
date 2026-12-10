/// 为全部桥接命令生成 ACL；窗口仅授予自身实际需要的能力。
fn main() {
    let manifest = tauri_build::AppManifest::new().commands(&[
        "read_bootstrap_status",
        "add_download",
        "add_downloads",
        "control_tasks",
        "read_hf_credential_status",
        "save_hf_token",
        "clear_hf_token",
        "set_task_connections",
        "read_task_list",
        "set_list_visibility",
        "pause_task",
        "resume_task",
        "retry_task",
        "copy_task_diagnostic",
        "reveal_completed_file",
        "choose_download_directory",
        "open_task_details",
        "select_task_details",
        "read_current_details",
        "close_details",
        "request_app_close",
        "bt_choose_torrent",
        "bt_preview",
        "bt_add",
        "bt_list",
        "bt_control",
        "bt_receipt",
        "bt_trackers",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("生成桌面资源及权限失败");
}
