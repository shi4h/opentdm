use crate::metadata::{Error, Result};
use std::{
    fs::{File, OpenOptions},
    path::Path,
};

/// 检查所有现存祖先及实际驱动器；缓存和数据库共用规则，避免链接把写入导向旧数据。
pub fn prepare_runtime_directory(directory: &Path) -> Result<()> {
    check_path(directory)?;
    std::fs::create_dir_all(directory)?;
    check_path(directory)
}

/// 已存在的重解析点和非普通文件一律拒绝；不存在的叶节点可由调用者独占创建。
pub(crate) fn check_path(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(Error::InvalidInput);
    }
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes()
                        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                        != 0
                    {
                        return Err(Error::UnsafePath);
                    }
                }
                if metadata.file_type().is_symlink() || (!metadata.is_dir() && !metadata.is_file())
                {
                    return Err(Error::UnsafePath);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    // 盘符可能是映射网络盘，不能仅凭路径格式允许 WAL 数据根。
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        if !matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
        {
            return Err(Error::UnsafePath);
        }
        let root: Vec<u16> = path
            .ancestors()
            .last()
            .ok_or(Error::UnsafePath)?
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        // 缓冲以零结尾并在同步调用期间保持有效，2/3 分别为本地移动盘和固定盘。
        if !matches!(
            unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) },
            2 | 3
        ) {
            return Err(Error::UnsafePath);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(existing) = path.ancestors().find(|ancestor| ancestor.exists()) {
        let stat = rustix::fs::statfs(existing).map_err(std::io::Error::from)?;
        if stat.f_flags & libc::MNT_LOCAL as u32 == 0 {
            return Err(Error::UnsafePath);
        }
    }
    #[cfg(target_os = "linux")]
    {
        const REMOTE_MAGIC: [u64; 6] = [
            0x6969,
            0x517B,
            0xFF53_4D42,
            0xFE53_4D42,
            0x6573_5546,
            0x0102_1997,
        ];
        if let Some(existing) = path.ancestors().find(|ancestor| ancestor.exists()) {
            let stat = rustix::fs::statfs(existing).map_err(std::io::Error::from)?;
            if REMOTE_MAGIC.contains(&(stat.f_type as u64)) {
                return Err(Error::UnsafePath);
            }
        }
    }
    Ok(())
}

/// 持有系统文件锁到连接关闭；锁文件永不删除，避免两个实例锁到不同文件对象。
pub(crate) fn lock_root(directory: &Path) -> Result<File> {
    if directory.file_name().is_none_or(|name| name != "data-v2") {
        return Err(Error::InvalidInput);
    }
    prepare_runtime_directory(directory)?;
    let path = directory.join("instance.lock");
    check_path(&path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    // 禁止删除共享，防止持锁期间锁文件被改名后出现第二把锁。
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(3);
    }
    let file = options.open(path)?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => Error::AlreadyRunning,
        std::fs::TryLockError::Error(error) => error.into(),
    })?;
    Ok(file)
}
