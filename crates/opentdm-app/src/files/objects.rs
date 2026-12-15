//! 任务子对象只通过已固定的目录句柄操作。跨运行打开时必须提供原创建身份。
use super::*;
impl TargetDirectory {
    pub(crate) fn child_directory(&self, name: &str, create: bool) -> Result<Self> {
        self.check_name(name)?;
        self.verify()?;
        let file = if create {
            platform::new_directory(self.handle(), OsStr::new(name))?
        } else {
            platform::open_child(
                self.handle(),
                OsStr::new(name),
                platform::OpenKind::Directory,
            )?
        };
        let facts = platform::facts(&file, true)?;
        if facts.identity.volume_serial != self.identity().object.volume_serial {
            return Err(Error::IdentityMismatch);
        }
        let volume = platform::volume(&file)?;
        if volume.guid != self.identity().volume_guid {
            return Err(Error::IdentityMismatch);
        }
        let mut chain = self
            .0
            .chain
            .iter()
            .map(File::try_clone)
            .collect::<io::Result<Vec<_>>>()
            .map_err(|e| types::io_error(Operation::OpenDirectory, e))?;
        chain.push(file);
        let mut identities = self.0.identities.clone();
        identities.push(facts.identity.clone());
        let identity = DirectoryIdentity {
            volume_guid: volume.guid.clone(),
            object: facts.identity,
        };
        if create {
            platform::sync_directory(self.handle())?;
        }
        Ok(Self(Arc::new(DirectoryHandles {
            chain,
            identities,
            identity,
            volume,
        })))
    }
    pub(crate) fn owned_file(
        &self,
        name: &str,
        expected: Option<&ObjectIdentity>,
    ) -> Result<(File, ObjectIdentity)> {
        self.check_name(name)?;
        self.verify()?;
        let kind = if expected.is_some() {
            platform::OpenKind::ExistingWork
        } else {
            platform::OpenKind::NewWork
        };
        let file = platform::open_child(self.handle(), OsStr::new(name), kind)?;
        let facts = platform::facts(&file, false)?;
        if facts.links != 1
            || facts.identity.volume_serial != self.identity().object.volume_serial
            || expected.is_some_and(|id| *id != facts.identity)
        {
            return Err(Error::IdentityMismatch);
        }
        if expected.is_none() {
            platform::sync_directory(self.handle())?;
        }
        Ok((file, facts.identity))
    }
    /// 只读共享打开已登记的子文件，用于非活跃 BT 媒体读取，避免并发 Range 或外部预览争抢独占锁。
    pub(crate) fn owned_file_reader(
        &self,
        name: &str,
        expected: &ObjectIdentity,
    ) -> Result<File> {
        self.check_name(name)?;
        self.verify()?;
        let file = platform::open_child(self.handle(), OsStr::new(name), platform::OpenKind::SharedRead)?;
        let facts = platform::facts(&file, false)?;
        if facts.links != 1
            || facts.identity.volume_serial != self.identity().object.volume_serial
            || facts.identity != *expected
        {
            return Err(Error::IdentityMismatch);
        }
        Ok(file)
    }
    pub(crate) fn unlink_owned(&self, name: &str, expected: &ObjectIdentity) -> Result<()> {
        let (file, _) = self.owned_file(name, Some(expected))?;
        platform::remove(&file, self.handle(), name)
    }
    pub(crate) fn remove_owned_directory(
        &self,
        name: &str,
        expected: &DirectoryIdentity,
    ) -> Result<()> {
        self.check_name(name)?;
        self.verify()?;
        platform::remove_directory(self.handle(), name, expected)
    }
    pub(crate) fn conversion_output(&self, name: &str) -> Result<File> {
        // Internal random names only, not a user-supplied component.
        types::validate_name(name)?;
        self.verify()?;
        platform::open_child(self.handle(), OsStr::new(name), platform::OpenKind::NewWork)
    }
    pub(crate) fn publish_output(&self, file: &File, temp: &str, target: &str) -> Result<()> {
        self.check_name(target)?;
        self.verify()?;
        if let Err(error) = platform::publish(file, self.handle(), temp, target) {
            // rename has not succeeded. Only the original temporary object can be removed.
            let _ = self.discard_output(file, temp);
            return Err(error);
        }
        platform::confirm_rename(file, self.handle(), target)
    }
    pub(crate) fn discard_output(&self, file: &File, name: &str) -> Result<()> {
        platform::remove(file, self.handle(), name)
    }
}
