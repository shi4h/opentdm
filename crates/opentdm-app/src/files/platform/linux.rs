//! Linux 文件系统、子卷和文件身份。
use super::{os_error, Facts};
use crate::files::types::*;
use rustix::fs::{self, AtFlags, StatxFlags};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io,
    os::fd::AsFd,
    sync::{Mutex, OnceLock},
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
