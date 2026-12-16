//! Unix 逐组件相对目录句柄打开，持有工作文件锁，原子发布并同步父目录。
use crate::files::types::*;
#[cfg(target_os = "linux")]
use rustix::fs::ResolveFlags;
use rustix::fs::{self, AtFlags, FallocateFlags, FlockOperation, Mode, OFlags, RenameFlags};
use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod identity;
pub(in crate::files) use identity::{classify_volume, facts, volume};

/// 因文件系统不支持而退回稀疏文件的次数，供诊断读取。
static SPARSE_FALLBACKS: AtomicU64 = AtomicU64::new(0);

pub(in crate::files) fn sparse_fallbacks() -> u64 {
    SPARSE_FALLBACKS.load(Ordering::Relaxed)
}

/// Unix 允许路径经过挂载点，不要求每级与根同卷；每级身份仍逐次核对。
pub(in crate::files) const CHAIN_SAME_VOLUME: bool = false;

fn os_error(operation: Operation, errno: rustix::io::Errno) -> Error {
    io_error(
        operation,
        io::Error::from_raw_os_error(errno.raw_os_error()),
    )
}

/// 仅打开 `/`；后续路径逐组件相对已固定的父目录打开。
pub(in crate::files) fn open_root(root: &str) -> Result<File> {
    fs::open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(|errno| os_error(Operation::OpenDirectory, errno))
}

pub(in crate::files) enum OpenKind {
    InspectTarget,
    PublishedRead,
    SharedRead,
    Directory,
    NewWork,
    ExistingWork,
}

/// 相对已固定的父目录打开单组件；不跟随符号链接，工作文件持有非阻塞独占 flock。
pub(in crate::files) fn open_child(parent: &File, name: &OsStr, kind: OpenKind) -> Result<File> {
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(name);
    if bytes.is_empty()
        || bytes.len() > 255
        || bytes.contains(&b'/')
        || bytes.contains(&0)
        || bytes == b"."
        || bytes == b".."
    {
        return Err(Error::InvalidName);
    }
    let base = OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let (flags, mode, operation, lock) = match kind {
        OpenKind::PublishedRead => (
            OFlags::RDONLY | base,
            Mode::empty(),
            Operation::Inspect,
            false,
        ),
        OpenKind::SharedRead => (OFlags::RDONLY | base, Mode::empty(), Operation::Read, false),
        OpenKind::InspectTarget => {
            #[cfg(target_os = "linux")]
            let inspect = OFlags::PATH | base;
            // O_SYMLINK 打开链接本身，悬空链接也占用最终名字。
            #[cfg(target_os = "macos")]
            let inspect = OFlags::SYMLINK | OFlags::NONBLOCK | OFlags::CLOEXEC;
            return fs::openat(parent, name, inspect, Mode::empty())
                .map(File::from)
                .map_err(|errno| os_error(Operation::Inspect, errno));
        }
        OpenKind::Directory => (
            OFlags::RDONLY | OFlags::DIRECTORY | base,
            Mode::empty(),
            Operation::OpenDirectory,
            false,
        ),
        OpenKind::NewWork => (
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | base,
            Mode::from_raw_mode(0o666),
            Operation::Create,
            true,
        ),
        OpenKind::ExistingWork => (OFlags::RDWR | base, Mode::empty(), Operation::Reopen, true),
    };
    #[cfg(target_os = "linux")]
    let opened = fs::openat2(
        parent,
        name,
        flags,
        mode,
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS | ResolveFlags::BENEATH,
    );
    // name 已限定为单组件，NOFOLLOW 对每一级生效。
    #[cfg(target_os = "macos")]
    let opened = fs::openat(parent, name, flags | OFlags::NONBLOCK, mode);
    let file = opened.map(File::from).map_err(|errno| {
        if errno == rustix::io::Errno::LOOP {
            Error::ReparsePoint
        } else {
            os_error(operation, errno)
        }
    })?;
    if lock {
        fs::flock(&file, FlockOperation::NonBlockingLockExclusive)
            .map_err(|errno| os_error(operation, errno))?;
    }
    Ok(file)
}

pub(in crate::files) struct Facts {
    pub identity: ObjectIdentity,
    pub size: u64,
    pub links: u32,
}

/// rustix 在 Linux 使用 RENAME_NOREPLACE，在 macOS 使用 RENAME_EXCL；改名后核验最终名字并同步父目录。
pub(in crate::files) fn publish(file: &File, parent: &File, from: &str, name: &str) -> Result<()> {
    check_name_identity(file, parent, from, Operation::Publish)?;
    fs::renameat_with(parent, from, parent, name, RenameFlags::NOREPLACE).map_err(|errno| {
        if errno == rustix::io::Errno::EXIST {
            Error::TargetExists
        } else {
            os_error(Operation::Publish, errno)
        }
    })?;
    Ok(())
}
pub(in crate::files) fn confirm_rename(file: &File, parent: &File, name: &str) -> Result<()> {
    check_name_identity(file, parent, name, Operation::Publish)?;
    sync_directory(parent)
}

fn check_name_identity(file: &File, parent: &File, name: &str, op: Operation) -> Result<()> {
    let current =
        fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| os_error(op, e))?;
    let owned = fs::fstat(file).map_err(|e| os_error(op, e))?;
    if current.st_ino != owned.st_ino || current.st_dev != owned.st_dev {
        return Err(Error::IdentityMismatch);
    }
    Ok(())
}

pub(in crate::files) fn remove(file: &File, parent: &File, name: &str) -> Result<()> {
    check_name_identity(file, parent, name, Operation::Remove)?;
    fs::unlinkat(parent, name, AtFlags::empty())
        .map_err(|errno| os_error(Operation::Remove, errno))?;
    sync_directory(parent)
}

/// 创建、改名和删除只有在父目录同步后才持久。
/// 相对已固定的父目录独占创建一级子目录；同名对象存在时返回 `TargetExists`，不跟随也不接管。
pub(in crate::files) fn create_directory(parent: &File, name: &OsStr) -> Result<()> {
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(name);
    if bytes.is_empty()
        || bytes.len() > 255
        || bytes.contains(&b'/')
        || bytes.contains(&0)
        || bytes == b"."
        || bytes == b".."
    {
        return Err(Error::InvalidName);
    }
    match fs::mkdirat(parent, name, Mode::from_raw_mode(0o777)) {
        Ok(()) => Ok(()),
        Err(errno) if errno == rustix::io::Errno::EXIST => Err(Error::TargetExists),
        Err(errno) => Err(os_error(Operation::Create, errno)),
    }
}

pub(in crate::files) fn sync_directory(parent: &File) -> Result<()> {
    fs::fsync(parent).map_err(|errno| os_error(Operation::Sync, errno))
}

/// 用 fallocate 提前暴露空间不足；文件系统明确不支持时才退回稀疏并计数。
pub(in crate::files) fn allocate(file: &File, size: u64) -> Result<()> {
    if size == 0 {
        return Ok(());
    }
    // Darwin 的 F_PREALLOCATE 从物理末尾追加分配，恢复时避免重复预留整份空间。
    #[cfg(target_os = "macos")]
    if file
        .metadata()
        .map_err(|e| io_error(Operation::Resize, e))?
        .len()
        > 0
    {
        return file
            .set_len(size)
            .map_err(|e| io_error(Operation::Resize, e));
    }
    match fs::fallocate(file, FallocateFlags::empty(), 0, size) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::OPNOTSUPP) => {
            SPARSE_FALLBACKS.fetch_add(1, Ordering::Relaxed);
            file.set_len(size)
                .map_err(|error| io_error(Operation::Resize, error))
        }
        Err(errno) => Err(os_error(Operation::Resize, errno)),
    }
}

pub(in crate::files) fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<usize> {
    file.write_at(bytes, offset)
}

pub(in crate::files) fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<usize> {
    file.read_at(bytes, offset)
}

/// 只接受绝对且不含 `.`／`..` 的路径；以 `/` 为根逐组件打开，不依赖字符串规范化。
pub(in crate::files) fn directory_components(path: &Path) -> Result<Vec<String>> {
    use std::path::Component;
    let text = path.to_str().ok_or(Error::InvalidPath)?;
    if !text.starts_with('/')
        || text[1..]
            .trim_end_matches('/')
            .split('/')
            .any(|segment| segment.is_empty() && text.len() > 1 || matches!(segment, "." | ".."))
    {
        return Err(Error::InvalidPath);
    }
    let mut parts = vec!["/".to_owned()];
    for part in path.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                let name = name.to_str().ok_or(Error::InvalidPath)?;
                validate_basic_name(name)?;
                parts.push(name.to_owned());
            }
            _ => return Err(Error::InvalidPath),
        }
    }
    Ok(parts)
}

/// 目录选择时解析一次符号链接并保存规范路径；此后打开一律不跟随链接。
pub(in crate::files) fn canonical_directory(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path).map_err(|error| io_error(Operation::OpenDirectory, error))
}

pub(in crate::files) fn new_directory(parent: &File, name: &OsStr) -> Result<File> {
    create_directory(parent, name)?;
    open_child(parent, name, OpenKind::Directory)
}
pub(in crate::files) fn remove_directory(
    parent: &File,
    name: &str,
    expected: &DirectoryIdentity,
) -> Result<()> {
    let file = open_child(parent, OsStr::new(name), OpenKind::Directory)?;
    if facts(&file, true)?.identity != expected.object
        || volume(&file)?.guid != expected.volume_guid
    {
        return Err(Error::IdentityMismatch);
    }
    check_name_identity(&file, parent, name, Operation::Remove)?;
    fs::unlinkat(parent, name, AtFlags::REMOVEDIR).map_err(|e| os_error(Operation::Remove, e))?;
    sync_directory(parent)
}
