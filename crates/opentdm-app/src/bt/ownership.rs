//! Indexed by validated torrent-relative names. Creation grants ownership, mere presence never does.
use super::{BtDeleteReport, Error, Result};
use crate::{
    files::{self, DirectoryIdentity, ObjectIdentity, TargetDirectory},
    metadata::BtRow,
};
use std::{collections::BTreeMap, fs::File, io::ErrorKind, path::Path};

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub(super) struct Manifest {
    dirs: BTreeMap<String, DirectoryIdentity>,
    files: BTreeMap<String, ObjectIdentity>,
}
fn parts(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}
fn missing(error: &files::Error) -> bool {
    matches!(
        error,
        files::Error::Io {
            kind: ErrorKind::NotFound,
            ..
        }
    )
}
fn occupied(error: &files::Error) -> bool {
    matches!(
        error,
        files::Error::Io {
            kind: ErrorKind::DirectoryNotEmpty,
            ..
        }
    )
}
fn checked(row: &BtRow) -> Result<TargetDirectory> {
    super::service::open_directory(&row.directory, &row.directory_record)
}

impl Manifest {
    pub fn create(&mut self, row: &BtRow, parent: TargetDirectory) -> Result<()> {
        let folder = parent
            .child_directory(&row.folder_name, true)
            .map_err(|_| Error::Directory)?;
        self.dirs.insert(String::new(), folder.identity().clone());
        for entry in &row.files {
            let mut dir = folder.clone();
            let mut prefix = String::new();
            let mut names = entry.path.split('/').peekable();
            while let Some(name) = names.next() {
                if names.peek().is_none() {
                    let (_, id) = dir.owned_file(name, None).map_err(|_| Error::Directory)?;
                    self.files.insert(entry.path.clone(), id);
                } else {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(name);
                    let expected = self.dirs.get(&prefix);
                    dir = dir
                        .child_directory(name, expected.is_none())
                        .map_err(|_| Error::Directory)?;
                    if expected.is_some_and(|id| id != dir.identity()) {
                        return Err(Error::Directory);
                    }
                    self.dirs.insert(prefix.clone(), dir.identity().clone());
                }
            }
        }
        Ok(())
    }
    pub fn owns_root(&self) -> bool {
        self.dirs.contains_key("")
    }
    fn directory(&self, root: &TargetDirectory, relative: &str) -> files::Result<TargetDirectory> {
        let mut dir = root.clone();
        let mut prefix = String::new();
        for name in relative.split('/').filter(|s| !s.is_empty()) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(name);
            dir = dir.child_directory(name, false)?;
            if self.dirs.get(&prefix) != Some(dir.identity()) {
                return Err(files::Error::IdentityMismatch);
            }
        }
        Ok(dir)
    }
    fn root(&self, parent: &TargetDirectory, row: &BtRow) -> files::Result<TargetDirectory> {
        let dir = parent.child_directory(&row.folder_name, false)?;
        if self.dirs.get("") != Some(dir.identity()) {
            return Err(files::Error::IdentityMismatch);
        }
        Ok(dir)
    }
    pub fn open_files(&self, row: &BtRow) -> Result<Vec<(String, File)>> {
        let root = self
            .root(&checked(row)?, row)
            .map_err(|_| Error::Directory)?;
        row.files
            .iter()
            .map(|entry| {
                let (parent, name) = parts(&entry.path);
                let dir = self
                    .directory(&root, parent)
                    .map_err(|_| Error::Directory)?;
                let expected = self.files.get(&entry.path).ok_or(Error::Directory)?;
                let (file, _) = dir
                    .owned_file(name, Some(expected))
                    .map_err(|_| Error::Directory)?;
                Ok((entry.path.clone(), file))
            })
            .collect()
    }
    /// 共享只读打开全部已登记文件，供暂停/已完成态的逐片校验媒体读取，不争抢独占写锁。
    pub fn open_files_shared(&self, row: &BtRow) -> Result<Vec<(String, File)>> {
        let root = self
            .root(&checked(row)?, row)
            .map_err(|_| Error::Directory)?;
        row.files
            .iter()
            .map(|entry| {
                let (parent, name) = parts(&entry.path);
                let dir = self
                    .directory(&root, parent)
                    .map_err(|_| Error::Directory)?;
                let expected = self.files.get(&entry.path).ok_or(Error::Directory)?;
                let file = dir
                    .owned_file_reader(name, expected)
                    .map_err(|_| Error::Directory)?;
                Ok((entry.path.clone(), file))
            })
            .collect()
    }
    pub fn cleanup(row: &BtRow, manifest: Option<Self>) -> Result<BtDeleteReport> {
        // Parent identity is required even to acknowledge a missing child on removable media.
        let parent = checked(row)?;
        let Some(manifest) = manifest else {
            // Schema 3 and interrupted creations have no trustworthy file identities.
            return Ok(BtDeleteReport {
                kept: vec![row.folder_name.clone()],
            });
        };
        let root = match manifest.root(&parent, row) {
            Ok(root) => root,
            Err(e) if missing(&e) => return Ok(BtDeleteReport::default()),
            Err(_) => return Err(Error::Directory),
        };
        for (path, id) in &manifest.files {
            let (dir, name) = parts(path);
            let result = manifest
                .directory(&root, dir)
                .and_then(|dir| dir.unlink_owned(name, id));
            if let Err(e) = result {
                if !missing(&e) {
                    return Err(Error::Directory);
                }
            }
        }
        for (path, id) in manifest.dirs.iter().rev().filter(|(p, _)| !p.is_empty()) {
            let (dir, name) = parts(path);
            let result = manifest
                .directory(&root, dir)
                .and_then(|dir| dir.remove_owned_directory(name, id));
            if let Err(e) = result {
                if !missing(&e) && !occupied(&e) {
                    return Err(Error::Directory);
                }
            }
        }
        let root_id = root.identity().clone();
        drop(root);
        match parent.remove_owned_directory(&row.folder_name, &root_id) {
            Ok(()) => Ok(BtDeleteReport::default()),
            Err(e) if occupied(&e) => {
                let mut kept = Vec::new();
                let folder = Path::new(&row.directory).join(&row.folder_name);
                // Only enumerate verified directories. Unknown directories are reported intact.
                for relative in manifest.dirs.keys() {
                    let root = manifest.root(&parent, row).map_err(|_| Error::Directory)?;
                    match manifest.directory(&root, relative) {
                        Err(e) if missing(&e) => continue,
                        Err(_) => return Err(Error::Directory),
                        Ok(_dir) => {
                            for entry in std::fs::read_dir(folder.join(relative))
                                .map_err(|_| Error::Directory)?
                            {
                                let name = entry
                                    .map_err(|_| Error::Directory)?
                                    .file_name()
                                    .to_string_lossy()
                                    .into_owned();
                                let path = if relative.is_empty() {
                                    name
                                } else {
                                    format!("{relative}/{name}")
                                };
                                if !manifest.dirs.contains_key(&path) {
                                    kept.push(path);
                                }
                                if kept.len() == 100 {
                                    return Ok(BtDeleteReport { kept });
                                }
                            }
                        }
                    }
                }
                kept.sort();
                Ok(BtDeleteReport { kept })
            }
            Err(_) => Err(Error::Directory),
        }
    }
}
