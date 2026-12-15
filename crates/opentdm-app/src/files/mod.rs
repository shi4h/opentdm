//! 本地文件系统工作对象封装（Windows NTFS、Linux ext4/btrfs/xfs/ntfs3）；物理文件事实与数据库意图分离，由应用层串行安排发布／删除。
mod objects;
mod platform;
mod types;
pub use types::*;

use std::{ffi::OsStr, fs::File, io, path::Path, sync::Arc};

/// 因文件系统不支持 fallocate 而退回稀疏文件的累计次数，仅 Linux 有此情形。
#[cfg(unix)]
pub fn sparse_fallbacks() -> u64 {
    platform::sparse_fallbacks()
}

struct DirectoryHandles {
    chain: Vec<File>,
    identities: Vec<ObjectIdentity>,
    identity: DirectoryIdentity,
    volume: VolumeInfo,
}

/// 共享目录句柄只延长路径固定时间，不复制工作文件句柄，也不允许并发写入工作对象。
#[derive(Clone)]
pub struct TargetDirectory(Arc<DirectoryHandles>);

impl TargetDirectory {
    /// 在原目录中只读固定已发布对象，供恢复方核对摘要并在事务提交前保持句柄。
    pub(crate) fn published_reader(&self, record: &WorkRecord) -> Result<File> {
        validate_record(record)?;
        self.verify()?;
        if self.identity() != &record.directory {
            return Err(Error::IdentityMismatch);
        }
        let file = platform::open_child(
            self.handle(),
            OsStr::new(&record.final_name),
            platform::OpenKind::PublishedRead,
        )?;
        // 身份、长度和唯一链接一起绑定发布意图；同名同大小的替代文件不能通过。
        let facts = platform::facts(&file, false)?;
        if facts.identity != record.file || facts.size != record.expected_size || facts.links != 1 {
            return Err(Error::IdentityMismatch);
        }
        Ok(file)
    }
    /// 创建责任未绑定文件身份时，仅证明确定的内部名字不存在，存在则保留给用户处理。
    pub(crate) fn confirm_uncreated(&self, id: &str, generation: u64) -> Result<()> {
        let name = types::work_name(id, generation)?;
        self.verify()?;
        match platform::open_child(
            self.handle(),
            OsStr::new(&name),
            platform::OpenKind::InspectTarget,
        ) {
            Err(Error::Io {
                kind: io::ErrorKind::NotFound,
                ..
            }) => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(Error::IdentityMismatch),
        }
    }
    /// 先核对固定目录和最终单组件名称；只探测是否占用，不创建、覆盖或追随目标链接。
    pub fn ensure_target_available(&self, name: &str) -> Result<()> {
        self.check_name(name)?;
        self.verify()?;
        match platform::open_child(
            self.handle(),
            OsStr::new(name),
            platform::OpenKind::InspectTarget,
        ) {
            Ok(_) => Err(Error::TargetExists),
            Err(Error::Io {
                kind: std::io::ErrorKind::NotFound,
                ..
            }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    /// 独占创建一级子目录并同步父目录；名称按最终文件名规则检查，已有同名对象一律拒绝。
    pub fn create_subdirectory(&self, name: &str) -> Result<()> {
        self.check_name(name)?;
        self.verify()?;
        platform::create_directory(self.handle(), OsStr::new(name))?;
        platform::sync_directory(self.handle())
    }
    /// 逐组件相对句柄打开已存在目录；不自动创建或回退目录，默认目标也必须经过此入口。
    pub fn open(path: &Path) -> Result<Self> {
        let components = platform::directory_components(path)?;
        let root = platform::open_root(&components[0])?;
        let root_facts = platform::facts(&root, true)?;
        let mut chain = vec![root];
        let mut identities = vec![root_facts.identity];
        // 始终从已固定父对象打开下一层，拒绝 junction、符号链接和跨卷挂载重解析点。
        for name in &components[1..] {
            let child = platform::open_child(
                chain.last().unwrap(),
                OsStr::new(name),
                platform::OpenKind::Directory,
            )?;
            let facts = platform::facts(&child, true)?;
            if platform::CHAIN_SAME_VOLUME
                && facts.identity.volume_serial != identities[0].volume_serial
            {
                return Err(Error::IdentityMismatch);
            }
            identities.push(facts.identity);
            chain.push(child);
        }
        let volume = platform::volume(chain.last().unwrap())?;
        types::classify_volume(&volume)?;
        let identity = DirectoryIdentity {
            volume_guid: volume.guid.clone(),
            object: identities.last().unwrap().clone(),
        };
        Ok(Self(Arc::new(DirectoryHandles {
            chain,
            identities,
            identity,
            volume,
        })))
    }

    /// 选择目录时解析一次路径别名，之后的打开一律不跟随链接；Windows 原样返回。
    pub fn canonical(path: &Path) -> Result<std::path::PathBuf> {
        platform::canonical_directory(path)
    }

    /// NTFS 卷在任何平台上都沿用 Windows 文件名规则，其他文件系统只做基本检查。
    pub(crate) fn check_name(&self, name: &str) -> Result<()> {
        types::validate_final_name(name)?;
        if matches!(self.0.volume.file_system.as_str(), "NTFS" | "ntfs3") {
            types::validate_windows_name(name)?;
        }
        Ok(())
    }

    /// 返回实际卷信息用于诊断支持范围，不把固定盘测试冒充移动盘验证。
    pub fn volume(&self) -> &VolumeInfo {
        &self.0.volume
    }

    /// 目录身份应与任务登记一起持久保存；盘符或目录字符串不作为恢复依据。
    pub fn identity(&self) -> &DirectoryIdentity {
        &self.0.identity
    }

    /// 独占创建一个全新对象；失败保留同名未知文件，绝不根据工作名前缀接管或清理。
    pub fn create_work(&self, input: CreateWork) -> Result<WorkFile> {
        self.check_name(&input.final_name)?;
        let name = types::work_name(&input.task_id, input.generation)?;
        if input.expected_size > MAX_FILE_SIZE {
            return Err(Error::Bounds);
        }
        self.verify()?;
        let file = platform::open_child(
            self.handle(),
            OsStr::new(&name),
            platform::OpenKind::NewWork,
        )?;
        platform::sync_directory(self.handle())?;
        let facts = platform::facts(&file, false)?;
        if facts.links != 1 || facts.identity.volume_serial != self.identity().object.volume_serial
        {
            return Err(Error::IdentityMismatch);
        }
        // 创建不预设已下载量；调用方先登记身份，空间准备和实际写入随后显式执行。
        let record = WorkRecord {
            task_id: input.task_id,
            generation: input.generation,
            directory: self.identity().clone(),
            file: facts.identity,
            work_name: name,
            final_name: input.final_name,
            expected_size: input.expected_size,
        };
        Ok(WorkFile {
            file: Some(file),
            directory: self.clone(),
            record,
            state: WorkState::Working,
            dirty: true,
        })
    }

    /// 仅恢复精确登记的未发布文件；内容来源和已保存区间还须由应用恢复协议核验。
    pub fn reopen_work(&self, record: WorkRecord) -> Result<WorkFile> {
        validate_record(&record)?;
        if record.directory != *self.identity() {
            return Err(Error::IdentityMismatch);
        }
        self.verify()?;
        let file = platform::open_child(
            self.handle(),
            OsStr::new(&record.work_name),
            platform::OpenKind::ExistingWork,
        )?;
        let work = WorkFile {
            file: Some(file),
            directory: self.clone(),
            record,
            state: WorkState::Working,
            dirty: true,
        };
        work.verify()?;
        Ok(work)
    }

    /// 供暂停/失败态媒体只读复用：共享读权限且不持独占写锁，仍完整核验目录、对象身份与边界。
    pub(crate) fn read_work_at(
        &self,
        record: &WorkRecord,
        offset: u64,
        bytes: &mut [u8],
    ) -> Result<usize> {
        validate_record(record)?;
        if record.directory != *self.identity() {
            return Err(Error::IdentityMismatch);
        }
        check_bounds(offset, bytes.len(), record.expected_size)?;
        self.verify()?;
        let file = platform::open_child(
            self.handle(),
            OsStr::new(&record.work_name),
            platform::OpenKind::SharedRead,
        )?;
        let facts = platform::facts(&file, false)?;
        if facts.identity != record.file {
            return Err(Error::IdentityMismatch);
        }
        if facts.links != 1 {
            return Err(Error::MultipleLinks);
        }
        if facts.size > record.expected_size {
            return Err(Error::Bounds);
        }
        platform::read_at(&file, bytes, offset).map_err(|error| types::io_error(Operation::Read, error))
    }

    /// 按已核实的目标卷计算当前用户可用空间。
    #[cfg(unix)]
    pub(crate) fn available_bytes(&self) -> Option<u64> {
        let stats = rustix::fs::fstatvfs(self.handle()).ok()?;
        stats.f_bavail.checked_mul(stats.f_frsize)
    }
    #[cfg(windows)]
    pub(crate) fn available_bytes(&self) -> Option<u64> {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let path: Vec<u16> = self.volume().guid.encode_utf16().chain(Some(0)).collect();
        let mut free = 0;
        // SAFETY: NUL 结尾的卷路径和输出指针在调用期间有效。
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
    /// 只把最后一级目录句柄传给平台层，所有子对象操作都相对此对象完成。
    fn handle(&self) -> &File {
        self.0.chain.last().unwrap()
    }

    /// 保留祖先句柄期间仍检查对象属性，目录新变成重解析点时保守失败而不沿新位置写入。
    fn verify(&self) -> Result<()> {
        for (file, expected) in self.0.chain.iter().zip(&self.0.identities) {
            if platform::facts(file, true)?.identity != *expected {
                return Err(Error::IdentityMismatch);
            }
        }
        let volume = platform::volume(self.handle())?;
        types::classify_volume(&volume)?;
        if volume.guid != self.0.identity.volume_guid {
            return Err(Error::IdentityMismatch);
        }
        Ok(())
    }
}

/// 单一工作文件所有者。没有 Clone、裸句柄、通用路径删除或自动删除 Drop 能力。
pub struct WorkFile {
    file: Option<File>,
    directory: TargetDirectory,
    record: WorkRecord,
    state: WorkState,
    dirty: bool,
}

impl WorkFile {
    /// 把已核验的卷／目录／文件身份编码为内部键，供元数据和同步证明关联，不包含用户路径。
    pub fn identity_key(&self) -> String {
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        format!(
            "{}:{}:{:016x}:{}:{:016x}:{}:{:016x}",
            if cfg!(windows) { "ntfs" } else { "unix" },
            self.record.directory.volume_guid,
            self.record.file.volume_serial,
            hex(&self.record.file.file_id),
            self.record.file.created_at,
            hex(&self.record.directory.object.file_id),
            self.record.directory.object.created_at
        )
    }
    /// 取得待持久登记的身份快照；快照本身不包含已保存进度或内容校验证明。
    pub fn record(&self) -> &WorkRecord {
        &self.record
    }

    /// 发布成功即转为 Published，后续 SQL 失败也不能把该对象重新当作临时文件删除。
    pub fn state(&self) -> WorkState {
        self.state
    }

    /// 仅扩展到计划大小，不缩短已有内容；预设长度和零值都不增加任何耐久进度。
    pub fn prepare_length(&mut self) -> Result<()> {
        self.verify()?;
        self.dirty = true;
        platform::allocate(self.working_file()?, self.record.expected_size)
    }

    /// 显式偏移循环处理短写；只校验文件边界，区间预约、代次和消息顺序由 V2-06 控制。
    pub fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.verify()?;
        check_bounds(offset, bytes.len(), self.record.expected_size)?;
        // 先标脏再执行 I/O；中途失败也不能继续使用之前的同步成功状态发布。
        self.dirty = true;
        let file = self.working_file()?;
        write_all_at(offset, bytes, |position, part| {
            platform::write_at(file, part, position)
        })
        .map_err(|error| types::io_error(Operation::Write, error))
    }

    /// 在独占文件句柄上顺序读取整份工作内容，核验一次身份即可，避免每个缓冲块重复查询卷信息。
    pub(crate) fn digest(&mut self) -> Result<[u8; 32]> {
        use std::io::{Seek, SeekFrom};
        if self.actual_length()? != self.record.expected_size {
            return Err(Error::Bounds);
        }
        let mut file = self.working_file()?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| types::io_error(Operation::Read, e))?;
        content_digest(file)
    }

    /// 有界偏移读取供后续校验器使用，不提供一次性把整份下载内容载入内存的接口。
    pub fn read_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<usize> {
        self.verify()?;
        check_bounds(offset, bytes.len(), self.record.expected_size)?;
        platform::read_at(self.working_file()?, bytes, offset)
            .map_err(|error| types::io_error(Operation::Read, error))
    }

    /// 返回实际文件长度供恢复核验；它不等于已下载量，更不能替代区间账本。
    pub fn actual_length(&self) -> Result<u64> {
        self.verify()?;
        Ok(platform::facts(self.working_file()?, false)?.size)
    }

    /// 同步当前句柄的实际写入；成功只确认文件层屏障，SQLite 检查点仍需随后提交。
    pub fn sync_all(&mut self) -> Result<()> {
        self.verify()?;
        self.working_file()?
            .sync_all()
            .map_err(|error| types::io_error(Operation::Sync, error))?;
        self.dirty = false;
        Ok(())
    }

    /// 应用须先验证范围／摘要并持久化发布意图；此处仅保证同目录、同对象、不覆盖改名。
    pub fn publish(&mut self) -> Result<PublishedFile> {
        self.verify()?;
        if self.dirty {
            return Err(Error::NotSynced);
        }
        if platform::facts(self.working_file()?, false)?.size != self.record.expected_size {
            return Err(Error::Bounds);
        }
        platform::publish(
            self.working_file()?,
            self.directory.handle(),
            &self.record.work_name,
            &self.record.final_name,
        )?;
        // 改名成功已经越过发布边界，必须在任何后续处理前撤销写入和清理能力。
        self.state = WorkState::Published;
        let file = self.file.take().ok_or(Error::InvalidState)?;
        platform::confirm_rename(&file, self.directory.handle(), &self.record.final_name)?;
        Ok(PublishedFile {
            directory: self.record.directory.clone(),
            file: self.record.file.clone(),
            name: self.record.final_name.clone(),
            size: self.record.expected_size,
        })
    }

    /// 应用须先保存删除意图并停止生产者；只清理当前登记且仍未发布的单个对象。
    pub fn remove(&mut self) -> Result<()> {
        self.verify()?;
        platform::remove(
            self.working_file()?,
            self.directory.handle(),
            &self.record.work_name,
        )?;
        // 显式删除请求成功后立即关闭独占句柄；正常退出或错误 Drop 从不隐式删除文件。
        drop(self.file.take());
        self.state = WorkState::Removed;
        Ok(())
    }

    /// 状态检查优先于任何系统调用，避免发布后的旧句柄再次进入写入或清理路径。
    fn working_file(&self) -> Result<&File> {
        if self.state != WorkState::Working {
            return Err(Error::InvalidState);
        }
        self.file.as_ref().ok_or(Error::InvalidState)
    }

    /// 核对文件身份、独占链接和计划边界；硬链接别名可能指向外部用户内容，必须拒绝。
    fn verify(&self) -> Result<()> {
        let file = self.working_file()?;
        self.directory.verify()?;
        let facts = platform::facts(file, false)?;
        if facts.identity != self.record.file {
            return Err(Error::IdentityMismatch);
        }
        if facts.links != 1 {
            return Err(Error::MultipleLinks);
        }
        if facts.size > self.record.expected_size {
            return Err(Error::Bounds);
        }
        Ok(())
    }
}

/// 在受保护的工作或最终句柄上计算恢复摘要；固定缓冲不随内容大小增加。
pub(crate) fn content_digest(mut reader: impl io::Read) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 65536];
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|e| types::io_error(Operation::Read, e))?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(digest.finalize().into())
}

/// 恢复记录仍按不可信输入核验；不能把最终文件名或任意路径伪装为工作名。
fn validate_record(record: &WorkRecord) -> Result<()> {
    if record.work_name != types::work_name(&record.task_id, record.generation)?
        || record.expected_size > MAX_FILE_SIZE
    {
        return Err(Error::InvalidRecord);
    }
    types::validate_final_name(&record.final_name)
}

/// 先做加法溢出及末端检查，确保错误写入在发生第一个字节 I/O 前就被拒绝。
fn check_bounds(offset: u64, length: usize, maximum: u64) -> Result<()> {
    if offset
        .checked_add(length as u64)
        .is_none_or(|end| end > maximum)
    {
        return Err(Error::Bounds);
    }
    Ok(())
}

/// 独立短写循环供真实 FileExt 和确定性短写故障共用，保留部分写入后的真实偏移。
fn write_all_at(
    mut offset: u64,
    mut bytes: &[u8],
    mut write: impl FnMut(u64, &[u8]) -> io::Result<usize>,
) -> io::Result<()> {
    while !bytes.is_empty() {
        match write(offset, bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(length) if length <= bytes.len() => {
                offset += length as u64;
                bytes = &bytes[length..];
            }
            Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

/// 只读目标卷的寻道特征。虚拟卷未提供特征时由写入反馈调节。
#[cfg(target_os = "linux")]
pub(crate) fn mechanical(path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let dev = meta.dev();
    let link = format!("/sys/dev/block/{}:{}", libc::major(dev), libc::minor(dev));
    let Ok(device) = std::fs::canonicalize(link) else {
        return false;
    };
    device
        .ancestors()
        .take(2)
        .find_map(|dir| std::fs::read_to_string(dir.join("queue/rotational")).ok())
        .is_some_and(|s| s.trim() == "1")
}
#[cfg(windows)]
pub(crate) fn mechanical(path: &str) -> bool {
    use std::{
        fs::OpenOptions,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };
    let Ok(dir) = TargetDirectory::open(std::path::Path::new(path)) else {
        return false;
    };
    let Ok(volume) = OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .open(dir.volume().guid.trim_end_matches('\\'))
    else {
        return false;
    };
    // IOCTL_STORAGE_QUERY_PROPERTY，StorageDeviceSeekPenaltyProperty，标准查询。
    let query = [7u32, 0, 0];
    let mut result = [0u8; 12];
    let mut used = 0;
    let ok = unsafe {
        windows_sys::Win32::System::IO::DeviceIoControl(
            volume.as_raw_handle(),
            0x002d1400,
            query.as_ptr().cast(),
            12,
            result.as_mut_ptr().cast(),
            12,
            &mut used,
            std::ptr::null_mut(),
        )
    };
    ok != 0 && used >= 9 && result[8] != 0
}
#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) fn mechanical(_: &str) -> bool {
    false
}
