//! macOS 以本地 APFS 卷 UUID、inode 和创建时间识别工作对象。
use super::{os_error, Facts};
use crate::files::types::*;
use rustix::fs;
use std::{fs::File, io, os::fd::AsRawFd};
use uuid::Uuid;

/// 从已打开的对象读取卷 UUID，避免重新解析目录名或持久化随挂载变化的设备号。
fn volume_id(file: &File) -> Result<Uuid> {
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    #[repr(C)]
    struct Reply {
        length: u32,
        uuid: [u8; 16],
    }
    let mut reply = Reply {
        length: 0,
        uuid: [0; 16],
    };
    // SAFETY: 只请求一个固定长度的卷属性，输出为 4 字节长度和 16 字节 UUID。
    let rc = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            std::ptr::from_mut(&mut request).cast(),
            std::ptr::from_mut(&mut reply).cast(),
            size_of::<Reply>(),
            0,
        )
    };
    if rc != 0 {
        return Err(io_error(Operation::Inspect, io::Error::last_os_error()));
    }
    if reply.length as usize != size_of::<Reply>() || reply.uuid == [0; 16] {
        return Err(Error::UnsupportedFileSystem);
    }
    Ok(Uuid::from_bytes(reply.uuid))
}

pub(in crate::files) fn facts(file: &File, directory: bool) -> Result<Facts> {
    let stat = fs::fstat(file).map_err(|e| os_error(Operation::Inspect, e))?;
    let expected = if directory {
        libc::S_IFDIR
    } else {
        libc::S_IFREG
    };
    if stat.st_mode & libc::S_IFMT != expected || stat.st_nlink == 0 {
        return Err(Error::IdentityMismatch);
    }
    let (volume_serial, suffix) = volume_id(file)?.as_u64_pair();
    let mut file_id = [0; 16];
    file_id[..8].copy_from_slice(&stat.st_ino.to_le_bytes());
    file_id[8..].copy_from_slice(&suffix.to_le_bytes());
    Ok(Facts {
        identity: ObjectIdentity {
            volume_serial,
            file_id,
            created_at: stat
                .st_birthtime
                .wrapping_mul(1_000_000_000)
                .wrapping_add(stat.st_birthtime_nsec),
        },
        size: stat.st_size.try_into().map_err(|_| Error::Bounds)?,
        links: u32::from(stat.st_nlink),
    })
}

pub(in crate::files) fn volume(file: &File) -> Result<VolumeInfo> {
    let stat = fs::fstatfs(file).map_err(|e| os_error(Operation::Inspect, e))?;
    if stat.f_flags & libc::MNT_LOCAL as u32 == 0 {
        return Err(Error::UnsupportedLocation);
    }
    let name = stat.f_fstypename.map(|c| c as u8);
    let file_system =
        std::ffi::CStr::from_bytes_until_nul(&name).map_err(|_| Error::UnsupportedFileSystem)?;
    Ok(VolumeInfo {
        guid: format!("uuid:{}", volume_id(file)?),
        file_system: file_system.to_string_lossy().into_owned(),
        drive_type: 0,
    })
}

pub(in crate::files) fn classify_volume(info: &VolumeInfo) -> Result<()> {
    match info.file_system.as_str() {
        "apfs" => Ok(()),
        "nfs" | "smb" | "smbfs" | "fuse" | "9p" => Err(Error::UnsupportedLocation),
        _ => Err(Error::UnsupportedFileSystem),
    }
}
