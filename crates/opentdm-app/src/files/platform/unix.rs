//! Linux 文件对象：逐组件相对目录句柄打开，不跟随符号链接；身份由文件系统 UUID、inode、btime 构成。
use crate::files::types::*;
use rustix::fs::{
    self, AtFlags, FallocateFlags, FlockOperation, Mode, OFlags, RenameFlags, ResolveFlags,
    StatxFlags,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::File,
    io,
    os::{fd::AsFd, unix::fs::FileExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
};

const EXT4_MAGIC: i64 = 0xEF53;
const BTRFS_MAGIC: i64 = 0x9123_683E;
const XFS_MAGIC: i64 = 0x5846_5342;
const NTFS3_MAGIC: i64 = 0x7366_746e;
const TMPFS_MAGIC: i64 = 0x0102_1994;
const NFS_MAGIC: i64 = 0x6969;
const SMB_MAGIC: i64 = 0x517B;
const CIFS_MAGIC: i64 = 0xFF53_4D42;
const SMB2_MAGIC: i64 = 0xFE53_4D42;
const FUSE_MAGIC: i64 = 0x6573_5546;
const NINEP_MAGIC: i64 = 0x0102_1997;
const BTRFS_IOC_INO_LOOKUP: libc::c_ulong = 0xD000_9412;

/// 因文件系统不支持而退回稀疏文件的次数，供诊断读取。
static SPARSE_FALLBACKS: AtomicU64 = AtomicU64::new(0);

pub(in crate::files) fn sparse_fallbacks() -> u64 {
    SPARSE_FALLBACKS.load(Ordering::Relaxed)
}

/// Linux 允许路径经过挂载点，不要求每级与根同卷；每级身份仍逐次核对。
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
        OpenKind::SharedRead => (
            OFlags::RDONLY | base,
            Mode::empty(),
            Operation::Read,
            false,
        ),
        OpenKind::InspectTarget => {
            return fs::openat(parent, name, OFlags::PATH | base, Mode::empty())
                .map(File::from)
                .map_err(|errno| os_error(Operation::Inspect, errno))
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
    let file = fs::openat2(
        parent,
        name,
        flags,
        mode,
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS | ResolveFlags::BENEATH,
    )
    .map(File::from)
    .map_err(|errno| {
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

struct Basics {
    dev: u64,
    ino: u64,
    mode: u32,
    size: u64,
    links: u32,
    btime: i64,
    f_type: i64,
    fsid: [i32; 2],
}

fn basics(file: &File) -> Result<Basics> {
    let stat = fs::statx(
        file,
        "",
        AtFlags::EMPTY_PATH,
        StatxFlags::TYPE
            | StatxFlags::INO
            | StatxFlags::SIZE
            | StatxFlags::NLINK
            | StatxFlags::BTIME,
    )
    .map_err(|errno| os_error(Operation::Inspect, errno))?;
    let fs_info = fs::fstatfs(file).map_err(|errno| os_error(Operation::Inspect, errno))?;
    let btime = if stat.stx_mask & StatxFlags::BTIME.bits() != 0 {
        stat.stx_btime.tv_sec * 1_000_000_000 + i64::from(stat.stx_btime.tv_nsec)
    } else {
        0
    };
    let fsid: [i32; 2] = unsafe { std::mem::transmute_copy(&fs_info.f_fsid) };
    Ok(Basics {
        dev: (u64::from(stat.stx_dev_major) << 32) | u64::from(stat.stx_dev_minor),
        ino: stat.stx_ino,
        mode: u32::from(stat.stx_mode),
        size: stat.stx_size,
        links: stat.stx_nlink,
        btime,
        f_type: fs_info.f_type as i64,
        fsid,
    })
}

/// btrfs 子卷间 inode 可能重复，查询所在子卷 ID 并并入文件标识。
fn subvolume(file: &File) -> Result<u64> {
    #[repr(C)]
    struct Args {
        treeid: u64,
        objectid: u64,
        name: [u8; 4080],
    }
    let mut args = Args {
        treeid: 0,
        objectid: 256,
        name: [0; 4080],
    };
    // 结构布局与内核 btrfs_ioctl_ino_lookup_args 一致，调用期间缓冲有效。
    let result = unsafe {
        libc::ioctl(
            std::os::fd::AsRawFd::as_raw_fd(&file.as_fd()),
            BTRFS_IOC_INO_LOOKUP,
            &mut args,
        )
    };
    if result < 0 {
        return Err(io_error(Operation::Inspect, io::Error::last_os_error()));
    }
    Ok(args.treeid)
}

fn file_system_name(f_type: i64) -> &'static str {
    match f_type {
        EXT4_MAGIC => "ext4",
        BTRFS_MAGIC => "btrfs",
        XFS_MAGIC => "xfs",
        NTFS3_MAGIC => "ntfs3",
        TMPFS_MAGIC => "tmpfs",
        NFS_MAGIC => "nfs",
        SMB_MAGIC | CIFS_MAGIC | SMB2_MAGIC => "smb",
        FUSE_MAGIC => "fuse",
        NINEP_MAGIC => "9p",
        _ => "other",
    }
}

struct VolumeEntry {
    f_type: i64,
    fsid: [i32; 2],
    guid: String,
    serial: u64,
}

fn cache() -> &'static Mutex<HashMap<u64, VolumeEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, VolumeEntry>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// 由挂载表取得块设备，再按 /dev/disk/by-uuid 反查文件系统 UUID；失败时退回 f_fsid。
fn resolve_guid(dev: u64, fsid: [i32; 2]) -> String {
    let (major, minor) = ((dev >> 32) as u32, dev as u32);
    let wanted = format!("{major}:{minor}");
    let source = std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|table| {
            table.lines().find_map(|line| {
                let (left, right) = line.split_once(" - ")?;
                if left.split(' ').nth(2)? != wanted {
                    return None;
                }
                right.split(' ').nth(1).map(str::to_owned)
            })
        })
        .and_then(|source| std::fs::canonicalize(source).ok());
    if let Some(device) = source {
        if let Ok(entries) = std::fs::read_dir("/dev/disk/by-uuid") {
            for entry in entries.flatten() {
                if std::fs::canonicalize(entry.path()).ok().as_ref() == Some(&device) {
                    return format!("uuid:{}", entry.file_name().to_string_lossy());
                }
            }
        }
    }
    format!("fsid:{:08x}{:08x}", fsid[0] as u32, fsid[1] as u32)
}

/// 缓存键为运行期设备号，并以 f_type／f_fsid 复核，挂载变化时重新解析。
fn volume_entry(facts: &Basics) -> (String, u64) {
    let mut map = cache().lock().expect("卷缓存");
    if let Some(entry) = map.get(&facts.dev) {
        if entry.f_type == facts.f_type && entry.fsid == facts.fsid {
            return (entry.guid.clone(), entry.serial);
        }
    }
    let guid = resolve_guid(facts.dev, facts.fsid);
    let serial = u64::from_le_bytes(
        Sha256::digest(guid.as_bytes())[..8]
            .try_into()
            .expect("八字节"),
    );
    map.insert(
        facts.dev,
        VolumeEntry {
            f_type: facts.f_type,
            fsid: facts.fsid,
            guid: guid.clone(),
            serial,
        },
    );
    (guid, serial)
}

/// 对句柄查询身份与类型；已被取消链接的对象视为身份不符。
pub(in crate::files) fn facts(file: &File, directory: bool) -> Result<Facts> {
    let basic = basics(file)?;
    let kind = basic.mode & libc::S_IFMT;
    let expected = if directory {
        libc::S_IFDIR
    } else {
        libc::S_IFREG
    };
    if kind == libc::S_IFLNK {
        return Err(Error::ReparsePoint);
    }
    if kind != expected || (!directory && basic.links == 0) {
        return Err(Error::IdentityMismatch);
    }
    let subvolume = if basic.f_type == BTRFS_MAGIC {
        subvolume(file)?
    } else {
        0
    };
    let mut file_id = [0u8; 16];
    file_id[..8].copy_from_slice(&basic.ino.to_le_bytes());
    file_id[8..].copy_from_slice(&subvolume.to_le_bytes());
    let (_, serial) = volume_entry(&basic);
    Ok(Facts {
        identity: ObjectIdentity {
            volume_serial: serial,
            file_id,
            created_at: basic.btime,
        },
        size: basic.size,
        links: basic.links,
    })
}

/// 读取句柄所在文件系统的 UUID 与类型，不通过路径重新识别。
pub(in crate::files) fn volume(file: &File) -> Result<VolumeInfo> {
    let basic = basics(file)?;
    let (guid, _) = volume_entry(&basic);
    Ok(VolumeInfo {
        guid,
        file_system: file_system_name(basic.f_type).to_owned(),
        drive_type: 0,
    })
}

/// 只接受 ext4、btrfs、xfs 与 ntfs3；网络和 FUSE 文件系统明确拒绝为不支持的位置。
pub(in crate::files) fn classify_volume(info: &VolumeInfo) -> Result<()> {
    match info.file_system.as_str() {
        "ext4" | "btrfs" | "xfs" | "ntfs3" => Ok(()),
        "nfs" | "smb" | "fuse" | "9p" => Err(Error::UnsupportedLocation),
        _ => Err(Error::UnsupportedFileSystem),
    }
}

/// renameat2(RENAME_NOREPLACE) 由内核原子拒绝目标抢占；改名后核验最终名字并同步父目录。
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
