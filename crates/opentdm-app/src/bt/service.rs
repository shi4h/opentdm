use super::{folder_name, relative_path, Error, Result};
use crate::{
    files::TargetDirectory,
    metadata::{BtAcceptance, BtFile, BtRegistration, BtRow, MetadataClient},
};
use opentdm_engine::bt::{Client, Listing, Source, State, Torrent};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::OnceCell, task::JoinHandle};

const METADATA_WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_secs(1);
const KEPT_LIMIT: usize = 100;

#[derive(Clone)]
pub enum BtSource {
    Magnet(String),
    Torrent(Vec<u8>),
}

impl BtSource {
    fn engine(&self) -> Source {
        match self {
            Self::Magnet(link) => Source::Magnet(link.clone()),
            Self::Torrent(bytes) => Source::File(bytes.clone()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct BtPreview {
    pub info_hash: [u8; 20],
    pub name: String,
    pub files: Vec<BtFile>,
    pub total: u64,
}

pub struct BtAdd {
    pub key: String,
    pub source: BtSource,
    pub directory: PathBuf,
    pub selected: Option<Vec<usize>>,
}

/// 删除报告：登记范围之外的未知内容被保留，路径相对任务子目录。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BtDeleteReport {
    pub kept: Vec<String>,
}

struct Live {
    torrent: Torrent,
    monitor: Option<JoinHandle<()>>,
}

struct Inner {
    meta: MetadataClient,
    client: OnceCell<Client>,
    output: PathBuf,
    peers: Vec<SocketAddr>,
    metadata_wait: Duration,
    poll: Duration,
    live: Mutex<HashMap<String, Live>>,
}

/// 会话在第一次需要时才创建，启动应用不监听端口也不连 DHT。
#[derive(Clone)]
pub struct BtService(Arc<Inner>);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn open_directory(path: &str, record: &str) -> Result<TargetDirectory> {
    let directory = TargetDirectory::open(Path::new(path)).map_err(|_| Error::Directory)?;
    let identity = serde_json::to_string(directory.identity()).map_err(|_| Error::Directory)?;
    if identity != record {
        return Err(Error::Directory);
    }
    Ok(directory)
}

fn describe(listing: &Listing) -> Result<(String, Vec<BtFile>, u64)> {
    let name = match listing.name.as_deref().map(folder_name) {
        Some(Ok(name)) => name,
        _ => hex(&listing.info_hash),
    };
    let mut seen = std::collections::HashSet::new();
    let mut files = Vec::with_capacity(listing.files.len());
    let mut total = 0u64;
    for file in &listing.files {
        let path = relative_path(&file.path)?;
        if !seen.insert(path.to_lowercase()) {
            return Err(Error::UnsafeName);
        }
        total = total.checked_add(file.size).ok_or(Error::UnsafeName)?;
        files.push(BtFile { path, size: file.size, selected: true });
    }
    if files.is_empty() {
        return Err(Error::Source);
    }
    Ok((name, files, total))
}

impl BtService {
    pub fn new(meta: MetadataClient, output: PathBuf) -> Self {
        Self::build(meta, output, OnceCell::new(), Vec::new(), METADATA_WAIT, POLL)
    }

    #[cfg(test)]
    pub fn with_client(meta: MetadataClient, output: PathBuf, client: Client, peers: Vec<SocketAddr>) -> Self {
        Self::build(meta, output, OnceCell::from(client), peers, Duration::from_secs(5), Duration::from_millis(100))
    }

    fn build(
        meta: MetadataClient,
        output: PathBuf,
        client: OnceCell<Client>,
        peers: Vec<SocketAddr>,
        metadata_wait: Duration,
        poll: Duration,
    ) -> Self {
        Self(Arc::new(Inner {
            meta,
            client,
            output,
            peers,
            metadata_wait,
            poll,
            live: Mutex::new(HashMap::new()),
        }))
    }

    async fn client(&self) -> Result<&Client> {
        self.0
            .client
            .get_or_try_init(|| Client::new(&self.0.output))
            .await
            .map_err(|_| Error::Engine)
    }

    /// 启动恢复：运行中的任务一律置为暂停，不在启动时联网。
    pub async fn recover(&self) -> Result<()> {
        Ok(self.0.meta.bt_recover()?.resolve().await?)
    }

    pub async fn rows(&self) -> Result<Vec<BtRow>> {
        Ok(self.0.meta.bt_list()?.resolve().await?)
    }

    pub async fn row(&self, id: &str) -> Result<BtRow> {
        Ok(self.0.meta.bt_row(id.to_owned())?.resolve().await?)
    }

    async fn list(&self, source: &BtSource) -> Result<Listing> {
        self.client()
            .await?
            .list(source.engine(), self.0.metadata_wait)
            .await
            .map_err(|_| Error::Source)
    }

    /// 只解析元数据，供选择文件；不创建目录也不登记。
    pub async fn preview(&self, source: &BtSource) -> Result<BtPreview> {
        let listing = self.list(source).await?;
        let (name, files, total) = describe(&listing)?;
        Ok(BtPreview { info_hash: listing.info_hash, name, files, total })
    }

    /// 登记并独占创建任务子目录；同一 key 重试返回同一任务，不重复创建。
    pub async fn add(&self, request: BtAdd) -> Result<(BtAcceptance, BtRow)> {
        let listing = self.list(&request.source).await?;
        let (name, mut files, _) = describe(&listing)?;
        let selected: Vec<usize> = match request.selected {
            None => (0..files.len()).collect(),
            Some(mut picked) => {
                picked.sort_unstable();
                picked.dedup();
                if picked.is_empty() || picked.last().is_some_and(|last| *last >= files.len()) {
                    return Err(Error::Source);
                }
                picked
            }
        };
        for (index, file) in files.iter_mut().enumerate() {
            file.selected = selected.binary_search(&index).is_ok();
        }
        let selected_total: u64 = files.iter().filter(|file| file.selected).map(|file| file.size).sum();

        let path = request.directory.clone();
        let folder = name.clone();
        let (directory, directory_path, record) = tokio::task::spawn_blocking(move || {
            let canonical = TargetDirectory::canonical(&path).map_err(|_| Error::Directory)?;
            let directory = TargetDirectory::open(&canonical).map_err(|_| Error::Directory)?;
            directory.check_name(&folder).map_err(|_| Error::Directory)?;
            let record = serde_json::to_string(directory.identity()).map_err(|_| Error::Directory)?;
            Ok::<_, Error>((directory, canonical, record))
        })
        .await
        .map_err(|_| Error::Directory)??;

        let target_key = format!("{:x}", Sha256::digest(format!("{record}\0{}", name.to_uppercase())));
        let mut fingerprint = Sha256::new();
        fingerprint.update(listing.info_hash);
        fingerprint.update(record.as_bytes());
        fingerprint.update(name.as_bytes());
        for index in &selected {
            fingerprint.update((*index as u64).to_le_bytes());
        }
        let magnet = match &request.source {
            BtSource::Magnet(link) => Some(link.clone()),
            BtSource::Torrent(_) => None,
        };
        let registration = BtRegistration {
            key: request.key,
            fingerprint: fingerprint.finalize().into(),
            id: uuid::Uuid::new_v4().simple().to_string(),
            source_identity: Sha256::digest(listing.info_hash).into(),
            info_hash: listing.info_hash,
            magnet,
            torrent: Some(listing.torrent.clone()),
            directory: directory_path.to_string_lossy().into_owned(),
            directory_record: record,
            folder_name: name.clone(),
            target_key,
            total: selected_total,
            files,
        };
        let (acceptance, row) = self.0.meta.bt_register(registration)?.resolve().await?;
        if let BtAcceptance::Accepted(_) = acceptance {
            let created = tokio::task::spawn_blocking(move || directory.create_subdirectory(&name))
                .await
                .map_err(|_| Error::Directory)?;
            if created.is_err() {
                let generation = self.0.meta.bt_begin_delete(row.id.clone())?.resolve().await?;
                self.0.meta.bt_finish_delete(row.id.clone(), generation)?.resolve().await?;
                return Err(Error::Directory);
            }
        }
        Ok((acceptance, row))
    }

    fn folder_of(row: &BtRow) -> PathBuf {
        Path::new(&row.directory).join(&row.folder_name)
    }

    async fn fail(&self, id: &str, generation: i64, reason: &'static str) -> Result<()> {
        let _ = self.0.meta.bt_transition(id.to_owned(), generation, "failed", Some(reason.into()))?.resolve().await?;
        Ok(())
    }

    /// 开始或继续；重启后会话中没有该种子，按保存的种子字节重新加入并由引擎校验已有数据。
    pub async fn start(&self, id: &str) -> Result<BtRow> {
        let row = self.row(id).await?;
        match row.state.as_str() {
            "paused" | "failed" => {}
            "downloading" if self.monitored(id) => return Ok(row),
            _ => return Err(Error::Metadata(crate::metadata::Error::InvalidState)),
        }
        let (path, record) = (row.directory.clone(), row.directory_record.clone());
        let folder = Self::folder_of(&row);
        tokio::task::spawn_blocking(move || {
            open_directory(&path, &record)?;
            match std::fs::symlink_metadata(&folder) {
                Ok(meta) if meta.is_dir() => Ok(()),
                _ => Err(Error::Directory),
            }
        })
        .await
        .map_err(|_| Error::Directory)??;

        let running = self.0.meta.bt_transition(id.to_owned(), row.generation, "downloading", None)?.resolve().await?;
        let client = self.client().await?;
        let existing = self.0.live.lock().unwrap().get(id).map(|live| live.torrent.clone());
        let torrent = match existing {
            Some(torrent) => client.resume(&torrent).await.map(|()| torrent),
            None => {
                let only: Vec<usize> = running
                    .files
                    .iter()
                    .enumerate()
                    .filter(|(_, file)| file.selected)
                    .map(|(index, _)| index)
                    .collect();
                let bytes = running.torrent.clone().ok_or(Error::Source)?;
                client
                    .add(Source::File(bytes), Self::folder_of(&running), Some(only), self.0.peers.clone())
                    .await
            }
        };
        let torrent = match torrent {
            Ok(torrent) => torrent,
            Err(_) => {
                self.fail(id, running.generation, "engine-start").await?;
                return Err(Error::Engine);
            }
        };
        let monitor = self.spawn_monitor(id.to_owned(), running.generation, torrent.clone());
        self.0.live.lock().unwrap().insert(id.to_owned(), Live { torrent, monitor: Some(monitor) });
        self.row(id).await
    }

    #[cfg(test)]
    pub(crate) fn live_count(&self) -> usize {
        self.0.live.lock().unwrap().len()
    }

    fn monitored(&self, id: &str) -> bool {
        self.0.live.lock().unwrap().get(id).is_some_and(|live| live.monitor.is_some())
    }

    fn spawn_monitor(&self, id: String, generation: i64, torrent: Torrent) -> JoinHandle<()> {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(service.0.poll).await;
                let progress = torrent.progress();
                let saved = match service.0.meta.bt_save_progress(id.clone(), generation, progress.saved) {
                    Ok(pending) => pending.resolve().await,
                    Err(error) => Err(error),
                };
                if saved.is_err() {
                    return;
                }
                if service.persist(&id, generation, &progress).await.is_err() {
                    return;
                }
                if progress.finished || progress.state == State::Failed {
                    return;
                }
            }
        })
    }

    async fn persist(&self, id: &str, generation: i64, progress: &opentdm_engine::bt::Progress) -> Result<()> {
        if progress.state == State::Failed {
            self.0.live.lock().unwrap().remove(id);
            return self.fail(id, generation, "engine-failed").await;
        }
        if !progress.finished {
            return Ok(());
        }
        let row = self.row(id).await?;
        if !row.seed {
            let torrent = self.0.live.lock().unwrap().remove(id).map(|live| live.torrent);
            if let (Some(torrent), Ok(client)) = (torrent, self.client().await) {
                let _ = client.forget(&torrent).await;
            }
        }
        self.0.meta.bt_transition(id.to_owned(), generation, "completed", None)?.resolve().await?;
        Ok(())
    }

    pub async fn pause(&self, id: &str) -> Result<BtRow> {
        let torrent = {
            let mut live = self.0.live.lock().unwrap();
            live.get_mut(id).map(|entry| {
                if let Some(monitor) = entry.monitor.take() {
                    monitor.abort();
                }
                entry.torrent.clone()
            })
        };
        if let Some(torrent) = torrent {
            self.client().await?.pause(&torrent).await.map_err(|_| Error::Engine)?;
        }
        let row = self.row(id).await?;
        if row.state == "downloading" {
            self.0.meta.bt_transition(id.to_owned(), row.generation, "paused", None)?.resolve().await?;
        }
        self.row(id).await
    }

    /// 退出前暂停全部运行中的任务，持久化进度后再关闭数据库。
    pub async fn stop(&self) -> Result<()> {
        let ids: Vec<String> = self.0.live.lock().unwrap().keys().cloned().collect();
        let mut failed = false;
        for id in ids {
            failed |= self.pause(&id).await.is_err();
        }
        if failed {
            return Err(Error::Engine);
        }
        Ok(())
    }

    pub async fn set_seed(&self, id: &str, seed: bool) -> Result<()> {
        Ok(self.0.meta.bt_set_seed(id.to_owned(), seed)?.resolve().await?)
    }

    /// 先持久化删除责任，再停止会话中的种子，只清理登记过的文件；未知内容保留并报告。
    pub async fn delete(&self, id: &str) -> Result<BtDeleteReport> {
        let generation = self.0.meta.bt_begin_delete(id.to_owned())?.resolve().await?;
        let live = self.0.live.lock().unwrap().remove(id);
        if let Some(live) = live {
            if let Some(monitor) = live.monitor {
                monitor.abort();
            }
            self.client().await?.forget(&live.torrent).await.map_err(|_| Error::Engine)?;
        }
        let row = self.row(id).await?;
        let report = tokio::task::spawn_blocking(move || cleanup(&row))
            .await
            .map_err(|_| Error::Directory)??;
        self.0.meta.bt_finish_delete(id.to_owned(), generation)?.resolve().await?;
        Ok(report)
    }
}

fn cleanup(row: &BtRow) -> Result<BtDeleteReport> {
    let folder = Path::new(&row.directory).join(&row.folder_name);
    match std::fs::symlink_metadata(&folder) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BtDeleteReport::default()),
        Err(_) => return Err(Error::Directory),
        Ok(meta) if !meta.is_dir() => return Err(Error::Directory),
        Ok(_) => {}
    }
    open_directory(&row.directory, &row.directory_record)?;
    let mut parents = std::collections::BTreeSet::new();
    for file in &row.files {
        let path = folder.join(&file.path);
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.is_file() {
                std::fs::remove_file(&path).map_err(|_| Error::Directory)?;
            }
        }
        let mut parent = path.parent();
        while let Some(dir) = parent {
            if dir == folder {
                break;
            }
            parents.insert(std::cmp::Reverse((dir.components().count(), dir.to_path_buf())));
            parent = dir.parent();
        }
    }
    for std::cmp::Reverse((_, dir)) in parents {
        let _ = std::fs::remove_dir(&dir);
    }
    if std::fs::remove_dir(&folder).is_ok() {
        return Ok(BtDeleteReport::default());
    }
    let mut kept = Vec::new();
    collect(&folder, &folder, &mut kept);
    Ok(BtDeleteReport { kept })
}

fn collect(base: &Path, dir: &Path, kept: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if kept.len() >= KEPT_LIMIT {
            return;
        }
        let path = entry.path();
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_dir {
            collect(base, &path, kept);
        } else if let Ok(relative) = path.strip_prefix(base) {
            let normalized = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            kept.push(normalized);
        }
    }
    kept.sort();
}
