use std::path::{Component, PathBuf};

/// 启动路径集中传入，避免应用核心读取进程环境或依赖桌面宿主。
pub struct LaunchOptions {
    pub executable: PathBuf,
    pub data_directory: Option<PathBuf>,
    pub development: bool,
    /// 用户数据主目录（Linux 为 `$XDG_DATA_HOME`）；程序旁无 `data-v2` 时发布模式存于其下 `opentdm-v2/`。
    pub user_data_home: Option<PathBuf>,
}

/// 解析独立 V2 数据位置，不创建目录或读取已有库。
/// 开发模式必须显式指定；发布模式缺省为程序旁 data-v2，错误输入绝不回退 Go 数据。
pub fn resolve_data_directory(options: LaunchOptions) -> Result<PathBuf, String> {
    let directory = match options.data_directory {
        Some(path) => path,
        None if options.development => {
            return Err("开发运行必须显式指定 OPENTDM_V2_DATA_DIR 隔离目录".into());
        }
        #[cfg(target_os = "macos")]
        None => options
            .user_data_home
            .ok_or("无法确定 Application Support 目录")?
            .join("opentdm-v2/data-v2"),
        #[cfg(not(target_os = "macos"))]
        None => {
            let portable = options
                .executable
                .parent()
                .ok_or("无法确定程序目录")?
                .join("data-v2");
            match options.user_data_home {
                Some(home) if cfg!(unix) && !portable.exists() => {
                    home.join("opentdm-v2").join("data-v2")
                }
                _ => portable,
            }
        }
    };

    // 固定独立目录名并拒绝相对路径与回退段，防止错误配置落入现用 Go data。
    if !directory.is_absolute()
        || directory
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || directory.file_name().is_none_or(|name| name != "data-v2")
    {
        return Err("V2 数据目录必须是以 data-v2 结尾、无回退段的绝对路径".into());
    }

    // 桌面首发只接受本地盘符路径；不把 UNC 或网络共享当作可用 WAL 数据根。
    #[cfg(windows)]
    if !matches!(
        directory.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_))
    ) {
        return Err("V2 数据目录必须使用本地盘符路径".into());
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 使用当前目录构造绝对路径，不创建文件，测试不读取真实任务或凭据。
    fn options(development: bool, directory: Option<PathBuf>) -> LaunchOptions {
        LaunchOptions {
            executable: std::env::current_dir().unwrap().join("OpenTDM-V2.exe"),
            data_directory: directory,
            development,
            user_data_home: None,
        }
    }

    /// 发布缺省路径必须相对程序位置，不能被启动工作目录或 Go 标记文件改写。
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn release_uses_executable_sibling() {
        let mut launch = options(false, None);
        launch.executable = launch.executable.parent().unwrap().join("release/app.exe");
        let expected = launch.executable.parent().unwrap().join("data-v2");
        assert_eq!(resolve_data_directory(launch).unwrap(), expected);
    }

    /// 开发缺省和显式错误路径均直接失败，防止开发程序静默复用用户数据。
    #[test]
    fn development_requires_explicit_isolated_path() {
        assert!(resolve_data_directory(options(true, None)).is_err());
        for path in [
            PathBuf::new(),
            PathBuf::from("data-v2"),
            std::env::current_dir().unwrap().join("data"),
        ] {
            assert!(resolve_data_directory(options(true, Some(path))).is_err());
        }
    }

    /// 用户显式选择独立目录时保留原位置，但路径回退不得绕开隔离命名规则。
    #[test]
    fn explicit_path_rejects_traversal() {
        let directory = std::env::current_dir().unwrap().join("isolated/data-v2");
        assert_eq!(
            resolve_data_directory(options(true, Some(directory.clone()))).unwrap(),
            directory
        );
        let traversal = std::env::current_dir().unwrap().join("data/../data-v2");
        assert!(resolve_data_directory(options(false, Some(traversal))).is_err());
    }

    /// 网络路径不能因目录名正确就被误认作本地运行数据。
    #[cfg(windows)]
    #[test]
    fn unc_data_root_is_rejected() {
        assert!(resolve_data_directory(options(
            false,
            Some(PathBuf::from(r"\\server\share\data-v2"))
        ))
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_requires_user_storage_outside_signed_bundle() {
        let mut launch = options(false, None);
        launch.executable = "/Applications/OpenTDM V2.app/Contents/MacOS/OpenTDM-V2".into();
        assert!(resolve_data_directory(options(false, None)).is_err());
        let base = PathBuf::from("/Users/test/Library/Application Support");
        launch.user_data_home = Some(base.clone());
        assert_eq!(
            resolve_data_directory(launch).unwrap(),
            base.join("opentdm-v2/data-v2")
        );
    }

    /// 程序旁已有 data-v2 时保持便携；否则 Linux 使用用户数据主目录，Windows 忽略该参数。
    #[cfg(target_os = "linux")]
    #[test]
    fn xdg_default_and_portable_override() {
        let base = std::env::current_dir().unwrap().join("xdg-test");
        let mut launch = options(false, None);
        launch.user_data_home = Some(base.clone());
        assert_eq!(
            resolve_data_directory(launch).unwrap(),
            base.join("opentdm-v2/data-v2")
        );
        let temporary =
            std::env::temp_dir().join(format!("opentdm-portable-{}", std::process::id()));
        std::fs::create_dir_all(temporary.join("data-v2")).unwrap();
        let mut launch = options(false, None);
        launch.executable = temporary.join("opentdm");
        launch.user_data_home = Some(base);
        let resolved = resolve_data_directory(launch).unwrap();
        std::fs::remove_dir_all(&temporary).unwrap();
        assert_eq!(resolved, temporary.join("data-v2"));
    }
}
