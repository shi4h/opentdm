//! librqbit reads and writes already opened task files. It never reopens a path on resume.
use anyhow::{ensure, Context, Result};
use librqbit::{
    storage::{
        filesystem::OurFileExt, BoxStorageFactory, StorageFactory, StorageFactoryExt,
        TorrentStorage,
    },
    ManagedTorrentShared, TorrentMetadata,
};
use std::{
    fs::File,
    path::Path,
    sync::{Arc, Mutex, RwLock},
};

type Files = Vec<(String, File)>;
#[derive(Clone)]
pub(super) struct Factory(Arc<Mutex<Option<Files>>>);
impl Factory {
    pub fn from_handles(files: Files) -> BoxStorageFactory {
        Self(Arc::new(Mutex::new(Some(files)))).boxed()
    }
}
impl StorageFactory for Factory {
    type Storage = OpenFiles;
    fn create(&self, _: &ManagedTorrentShared, metadata: &TorrentMetadata) -> Result<OpenFiles> {
        let files = self
            .0
            .lock()
            .unwrap()
            .take()
            .context("storage already attached")?;
        ensure!(
            files.len() == metadata.file_infos.len(),
            "file count mismatch"
        );
        for ((name, _), info) in files.iter().zip(&metadata.file_infos) {
            ensure!(
                Path::new(name) == info.relative_filename,
                "file order mismatch"
            );
        }
        Ok(OpenFiles(RwLock::new(
            files.into_iter().map(|(_, f)| f).collect(),
        )))
    }
    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}
pub(super) struct OpenFiles(RwLock<Vec<File>>);
impl OpenFiles {
    fn with_file<T>(&self, index: usize, f: impl FnOnce(&File) -> Result<T>) -> Result<T> {
        let files = self.0.read().unwrap();
        f(files.get(index).context("storage unavailable")?)
    }
}
impl TorrentStorage for OpenFiles {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> Result<()> {
        Ok(())
    }
    fn pread_exact(&self, index: usize, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.with_file(index, |f| f.pread_exact(offset, buf))
    }
    fn pwrite_all(&self, index: usize, offset: u64, buf: &[u8]) -> Result<()> {
        self.with_file(index, |f| f.pwrite_all(offset, buf))
    }
    fn ensure_file_length(&self, index: usize, len: u64) -> Result<()> {
        self.with_file(index, |f| Ok(f.set_len(len)?))
    }
    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        let mut files = self.0.write().unwrap();
        for file in files.iter() {
            file.sync_all()?;
        }
        Ok(Box::new(Self(RwLock::new(std::mem::take(&mut *files)))))
    }
    fn remove_file(&self, _: usize, _: &Path) -> Result<()> {
        anyhow::bail!("application owns cleanup")
    }
    fn remove_directory_if_empty(&self, _: &Path) -> Result<()> {
        anyhow::bail!("application owns cleanup")
    }
}
