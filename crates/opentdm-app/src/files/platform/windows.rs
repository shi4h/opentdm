use crate::files::types::*;
use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io,
    mem::{offset_of, size_of},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    ptr,
};
use windows_sys::{
    Wdk::{Foundation::OBJECT_ATTRIBUTES, Storage::FileSystem as nt},
    Win32::{Foundation::UNICODE_STRING, Storage::FileSystem as win, System::IO::IO_STATUS_BLOCK},
};

/// 仅打开本地盘符根；后续路径逐组件相对句柄打开，不再次经盘符解析子路径。
pub(in crate::files) fn open_root(root: &str) -> Result<File> {
    OpenOptions::new()
        .access_mode(win::FILE_READ_ATTRIBUTES | win::FILE_TRAVERSE | win::SYNCHRONIZE)
        .share_mode(win::FILE_SHARE_READ | win::FILE_SHARE_WRITE)
        .custom_flags(win::FILE_FLAG_BACKUP_SEMANTICS | win::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root)
        .map_err(|error| io_error(Operation::OpenDirectory, error))
}

pub(in crate::files) enum OpenKind {
    InspectTarget,
    PublishedRead,
    SharedRead,
    Directory,
    NewWork,
    NewDirectory,
    RemoveDirectory,
    ExistingWork,
}

/// 相对已经固定的父目录打开单组件；不跟随重解析点，文件使用独占共享和 DELETE 权限。
pub(in crate::files) fn open_child(parent: &File, name: &OsStr, kind: OpenKind) -> Result<File> {
    let mut wide: Vec<u16> = name.encode_wide().collect();
    if wide.is_empty() || wide.len() > 255 || wide.contains(&0) {
        return Err(Error::InvalidName);
    }
    let length = (wide.len() * 2) as u16;
    let mut unicode = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &mut unicode,
        Attributes: 0x40,
        SecurityDescriptor: ptr::null_mut(),
        SecurityQualityOfService: ptr::null_mut(),
    };
    // 目录禁止删除共享以固定路径，工作文件不共享读写删除，保证一个实际写入所有者。
    let (access, share, disposition, options, operation) = match kind {
        // 恢复期间固定最终对象直到数据库确认，防止核验之后被替换或改写。
        OpenKind::PublishedRead => (
            win::FILE_GENERIC_READ,
            win::FILE_SHARE_READ,
            nt::FILE_OPEN,
            nt::FILE_NON_DIRECTORY_FILE,
            Operation::Inspect,
        ),
        // 媒体只读访问允许并发读取且不阻塞恢复写入或清理，调用方仍须核验文件身份。
        OpenKind::SharedRead => (
            win::FILE_GENERIC_READ,
            win::FILE_SHARE_READ | win::FILE_SHARE_WRITE | win::FILE_SHARE_DELETE,
            nt::FILE_OPEN,
            nt::FILE_NON_DIRECTORY_FILE,
            Operation::Read,
        ),
        OpenKind::InspectTarget => (
            win::FILE_READ_ATTRIBUTES | win::SYNCHRONIZE,
            win::FILE_SHARE_READ | win::FILE_SHARE_WRITE | win::FILE_SHARE_DELETE,
            nt::FILE_OPEN,
            0,
            Operation::Inspect,
        ),
        OpenKind::Directory => (
            win::FILE_READ_ATTRIBUTES | win::FILE_TRAVERSE | win::SYNCHRONIZE,
            win::FILE_SHARE_READ | win::FILE_SHARE_WRITE,
            nt::FILE_OPEN,
            nt::FILE_DIRECTORY_FILE,
            Operation::OpenDirectory,
        ),
        OpenKind::RemoveDirectory => (
            win::DELETE | win::FILE_READ_ATTRIBUTES | win::SYNCHRONIZE,
            win::FILE_SHARE_READ | win::FILE_SHARE_WRITE,
            nt::FILE_OPEN,
            nt::FILE_DIRECTORY_FILE,
            Operation::Remove,
        ),
        OpenKind::NewWork => (
            win::FILE_GENERIC_READ | win::FILE_GENERIC_WRITE | win::DELETE,
            0,
            nt::FILE_CREATE,
            nt::FILE_NON_DIRECTORY_FILE,
            Operation::Create,
        ),
        OpenKind::NewDirectory => (
            win::FILE_READ_ATTRIBUTES | win::FILE_TRAVERSE | win::SYNCHRONIZE,
            win::FILE_SHARE_READ | win::FILE_SHARE_WRITE,
            nt::FILE_CREATE,
            nt::FILE_DIRECTORY_FILE,
            Operation::Create,
        ),
        OpenKind::ExistingWork => (
            win::FILE_GENERIC_READ | win::FILE_GENERIC_WRITE | win::DELETE,
            0,
            nt::FILE_OPEN,
            nt::FILE_NON_DIRECTORY_FILE,
            Operation::Reopen,
        ),
    };
    let mut handle = ptr::null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // 所有结构与 UTF-16 缓冲在同步调用期间有效；FILE_SYNCHRONOUS_IO_NONALERT 不产生悬空异步 I/O。
    let status = unsafe {
        nt::NtCreateFile(
            &mut handle,
            access,
            &attributes,
            &mut status_block,
            ptr::null(),
            win::FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | nt::FILE_OPEN_REPARSE_POINT | nt::FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    if status < 0 {
        return Err(io_error(
            operation,
            io::Error::from_raw_os_error(unsafe {
                windows_sys::Win32::Foundation::RtlNtStatusToDosError(status)
            } as i32),
        ));
    }
    // 成功返回的句柄由 File 唯一持有，之后通过 RAII 关闭，不向调用者暴露复制句柄入口。
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// 相对已固定的父目录独占创建一级子目录；同名对象存在时返回 `TargetExists`。
pub(in crate::files) fn create_directory(parent: &File, name: &OsStr) -> Result<()> {
    match open_child(parent, name, OpenKind::NewDirectory) {
        Ok(_) => Ok(()),
        Err(Error::Io {
            kind: io::ErrorKind::AlreadyExists,
            ..
        }) => Err(Error::TargetExists),
        Err(error) => Err(error),
    }
}

pub(in crate::files) struct Facts {
    pub identity: ObjectIdentity,
    pub size: u64,
    pub links: u32,
}

/// 对句柄查询身份与类型，不通过可被替换的路径重新识别；文件链接数必须由上层核对。
pub(in crate::files) fn facts(file: &File, directory: bool) -> Result<Facts> {
    let mut attributes = win::FILE_ATTRIBUTE_TAG_INFO::default();
    let mut identity = win::FILE_ID_INFO::default();
    let mut basic = win::FILE_BASIC_INFO::default();
    let mut standard = win::FILE_STANDARD_INFO::default();
    // 每次调用的缓冲类型与信息类一一对应，失败时不读取未确认的输出。
    unsafe {
        query(file, win::FileAttributeTagInfo, &mut attributes)?;
        query(file, win::FileIdInfo, &mut identity)?;
        query(file, win::FileBasicInfo, &mut basic)?;
        query(file, win::FileStandardInfo, &mut standard)?;
    }
    if attributes.FileAttributes & win::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Error::ReparsePoint);
    }
    if standard.Directory != directory || standard.DeletePending || standard.EndOfFile < 0 {
        return Err(Error::IdentityMismatch);
    }
    Ok(Facts {
        identity: ObjectIdentity {
            volume_serial: identity.VolumeSerialNumber,
            file_id: identity.FileId.Identifier,
            created_at: basic.CreationTime,
        },
        size: standard.EndOfFile as u64,
        links: standard.NumberOfLinks,
    })
}

/// 调用者必须保证 T 与 class 的 Win32 结构匹配；该辅助函数只在本模块内使用。
unsafe fn query<T>(
    file: &File,
    class: win::FILE_INFO_BY_HANDLE_CLASS,
    target: &mut T,
) -> Result<()> {
    if unsafe {
        win::GetFileInformationByHandleEx(
            file.as_raw_handle(),
            class,
            ptr::from_mut(target).cast(),
            size_of::<T>() as u32,
        )
    } == 0
    {
        return Err(io_error(Operation::Inspect, io::Error::last_os_error()));
    }
    Ok(())
}

/// 从真实句柄取得卷 GUID 和文件系统，再按 GUID 核对本地驱动器类型，避免盘符映射误判。
pub(in crate::files) fn volume(file: &File) -> Result<VolumeInfo> {
    let mut path = vec![0u16; 32768];
    let length = unsafe {
        win::GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            win::VOLUME_NAME_GUID,
        )
    };
    if length == 0 {
        return Err(io_error(Operation::Inspect, io::Error::last_os_error()));
    }
    if length as usize >= path.len() {
        return Err(Error::InvalidPath);
    }
    let path = String::from_utf16(&path[..length as usize]).map_err(|_| Error::InvalidPath)?;
    let end = path.find("}\\").ok_or(Error::UnsupportedLocation)? + 2;
    let guid = path[..end].to_owned();
    if !guid.starts_with(r"\\?\Volume{") {
        return Err(Error::UnsupportedLocation);
    }
    // GUID 根来自已打开对象，不能用用户选择时的盘符代替实际卷分类。
    let wide: Vec<u16> = guid.encode_utf16().chain(Some(0)).collect();
    let drive_type = unsafe { win::GetDriveTypeW(wide.as_ptr()) };
    let mut name = [0u16; 32];
    let success = unsafe {
        win::GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if success == 0 {
        return Err(io_error(Operation::Inspect, io::Error::last_os_error()));
    }
    let length = name
        .iter()
        .position(|unit| *unit == 0)
        .ok_or(Error::UnsupportedFileSystem)?;
    Ok(VolumeInfo {
        guid,
        file_system: String::from_utf16(&name[..length])
            .map_err(|_| Error::UnsupportedFileSystem)?,
        drive_type,
    })
}

/// 通过源文件句柄和固定父目录改名，ReplaceIfExists=false 由内核原子拒绝目标抢占。
pub(in crate::files) fn publish(file: &File, parent: &File, _from: &str, name: &str) -> Result<()> {
    let wide: Vec<u16> = name.encode_utf16().collect();
    let bytes = offset_of!(nt::FILE_RENAME_INFORMATION, FileName) + (wide.len() + 1) * 2;
    // 用 usize 缓冲保证结构对齐，并为可变长 UTF-16 尾部及终止零留足空间。
    let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<nt::FILE_RENAME_INFORMATION>();
    let mut status_block = IO_STATUS_BLOCK::default();
    unsafe {
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).RootDirectory = parent.as_raw_handle();
        (*info).FileNameLength = (wide.len() * 2) as u32;
        ptr::copy_nonoverlapping(
            wide.as_ptr(),
            ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            wide.len(),
        );
        // 本机 Win32 包装对相对目录句柄返回错误 87；直接使用支持 RootDirectory 的 NT 接口，
        // 保持同一目录对象和单组件名字，不能回退到可能被重新映射的绝对路径改名。
        let status = nt::NtSetInformationFile(
            file.as_raw_handle(),
            &mut status_block,
            info.cast(),
            bytes as u32,
            nt::FileRenameInformation,
        );
        if status < 0 {
            let error = io::Error::from_raw_os_error(
                windows_sys::Win32::Foundation::RtlNtStatusToDosError(status) as i32,
            );
            if matches!(error.raw_os_error(), Some(80 | 183)) {
                return Err(Error::TargetExists);
            }
            return Err(io_error(Operation::Publish, error));
        }
    }
    Ok(())
}

/// 仅在明确清理调用中标记这个已核验句柄，并由上层马上关闭；普通 Drop 从不触发删除。
pub(in crate::files) fn remove(file: &File, _parent: &File, _name: &str) -> Result<()> {
    let info = win::FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        win::SetFileInformationByHandle(
            file.as_raw_handle(),
            win::FileDispositionInfo,
            ptr::from_ref(&info).cast(),
            size_of::<win::FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io_error(Operation::Remove, io::Error::last_os_error()));
    }
    Ok(())
}

/// Windows 的文件系统在句柄创建和改名时已由内核持久化元数据，不需要额外的目录同步。
pub(in crate::files) fn sync_directory(_parent: &File) -> Result<()> {
    Ok(())
}

/// 仅扩展到计划大小，不缩短已有内容。
pub(in crate::files) fn allocate(file: &File, size: u64) -> Result<()> {
    file.set_len(size)
        .map_err(|error| io_error(Operation::Resize, error))
}

pub(in crate::files) fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, bytes, offset)
}

pub(in crate::files) fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, bytes, offset)
}

/// Windows 要求目录链上每一级与根在同一卷，拒绝跨卷挂载重解析点。
pub(in crate::files) const CHAIN_SAME_VOLUME: bool = true;

/// 只接受本地固定盘或移动盘上的 NTFS。
pub(in crate::files) fn classify_volume(info: &VolumeInfo) -> Result<()> {
    if !matches!(info.drive_type, 2 | 3) {
        return Err(Error::UnsupportedLocation);
    }
    if info.file_system != "NTFS" {
        return Err(Error::UnsupportedFileSystem);
    }
    Ok(())
}

/// 拒绝 UNC、设备路径、相对路径和折叠组件；内部以句柄访问，不依赖字符串 canonicalize。
pub(in crate::files) fn directory_components(path: &std::path::Path) -> Result<Vec<String>> {
    let text = path.to_str().ok_or(Error::InvalidPath)?.replace('/', "\\");
    let bytes = text.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || bytes[2] != b'\\'
        || text.encode_utf16().count() >= 32760
    {
        return Err(Error::InvalidPath);
    }
    let mut parts = vec![text[..3].to_owned()];
    let tail = text[3..].trim_end_matches('\\');
    if !tail.is_empty() {
        for name in tail.split('\\') {
            validate_windows_name(name)?;
            parts.push(name.to_owned());
        }
    }
    Ok(parts)
}

/// Windows 路径在选择时无需额外规范化。
pub(in crate::files) fn canonical_directory(path: &std::path::Path) -> Result<std::path::PathBuf> {
    Ok(path.to_path_buf())
}

pub(in crate::files) fn new_directory(parent: &File, name: &OsStr) -> Result<File> {
    open_child(parent, name, OpenKind::NewDirectory)
}
pub(in crate::files) fn remove_directory(
    parent: &File,
    name: &str,
    expected: &DirectoryIdentity,
) -> Result<()> {
    let file = open_child(parent, OsStr::new(name), OpenKind::RemoveDirectory)?;
    if facts(&file, true)?.identity != expected.object
        || volume(&file)?.guid != expected.volume_guid
    {
        return Err(Error::IdentityMismatch);
    }
    remove(&file, parent, name)
}

pub(in crate::files) fn confirm_rename(_: &File, _: &File, _: &str) -> Result<()> {
    Ok(())
}
