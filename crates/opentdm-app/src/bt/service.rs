use super::{folder_name, ownership::Manifest, relative_path, Error, Result};
use crate::{
    files::TargetDirectory,
    metadata::{BtAcceptance, BtFile, BtRegistration, BtRow, BtSummary, MetadataClient},
};
use opentdm_engine::bt::{Client, ListError, Listing, Source, State, Torrent};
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
/// 与桌面桥接和 SQLite 共享的安全整数上限，防止超出 JS 精度或 i64 范围。
const MAX_SAFE_BYTES: u64 = 9_007_199_254_740_991;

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
    pub trackers_truncated: bool,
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
    generation: i64,
    slot: Option<crate::tasks::scheduling::Slot>,
    torrent: Torrent,
    _peers: tokio::sync::OwnedSemaphorePermit,
    monitor: Option<JoinHandle<()>>,
}

/// 文件已停写并移出引擎，保留同一代次的最后快照直到事务提交。
#[derive(Clone, Copy)]
struct PendingStop {
    generation: i64,
    saved: Option<u64>,
    state: &'static str,
    error: Option<&'static str>,
}

struct Inner {
    // 只保留最近一次预览，按完整磁力摘要匹配，防止串用同一哈希下不同的 Tracker 凭据。
    preview: Mutex<Option<MagnetPreview>>,
    meta: MetadataClient,
    client: OnceCell<Client>,
    output: PathBuf,
    peers: Vec<SocketAddr>,
    metadata_wait: Duration,
    poll: Duration,
    operations: tokio::sync::Mutex<()>,
    stopping: std::sync::atomic::AtomicBool,
    cancel: opentdm_engine::http::CancellationToken,
    inflight_lists: std::sync::atomic::AtomicUsize,
    list_done: tokio::sync::Notify,
    live: Mutex<HashMap<String, Live>>,
    pending_stops: Mutex<HashMap<String, PendingStop>>,
    /// 记录当前新增预约中的瞬态任务 ID，配合版本号无锁过滤，避免 rows() 争抢长耗时操作锁。
    reserving: Mutex<std::collections::HashSet<String>>,
    reserving_epoch: std::sync::atomic::AtomicU64,
    peer_pool: Arc<tokio::sync::Semaphore>,
}

/// 跟踪新增预约周期；结束时递增版本号，确保并发 rows() 不会返回过时的预约快照。
struct ReserveGuard {
    inner: Arc<Inner>,
    id: String,
}
impl Drop for ReserveGuard {
    fn drop(&mut self) {
        self.inner.reserving.lock().unwrap().remove(&self.id);
        self.inner
            .reserving_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

/// 跟踪正在进行的元数据解析数量，便于保存退出时取消并等待联网请求收尾。
struct ListGuard(Arc<Inner>);
impl Drop for ListGuard {
    fn drop(&mut self) {
        if self
            .0
            .inflight_lists
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
            == 1
        {
            self.0.list_done.notify_waiters();
        }
    }
}

struct MagnetPreview {
    key: [u8; 32],
    listing: Arc<Listing>,
}

/// 会话在第一次需要时才创建，启动应用不监听端口也不连 DHT。
#[derive(Clone)]
pub struct BtService(Arc<Inner>);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn open_directory(path: &str, record: &str) -> Result<TargetDirectory> {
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
        if file.size > MAX_SAFE_BYTES {
            return Err(Error::Source);
        }
        total = total
            .checked_add(file.size)
            .filter(|sum| *sum <= MAX_SAFE_BYTES)
            .ok_or(Error::Source)?;
        files.push(BtFile {
            path,
            size: file.size,
            selected: true,
        });
    }
    if files.is_empty() {
        return Err(Error::Source);
    }
    Ok((name, files, total))
}

impl BtService {
    pub fn new(meta: MetadataClient, output: PathBuf) -> Self {
        Self::build(
            meta,
            output,
            OnceCell::new(),
            Vec::new(),
            METADATA_WAIT,
            POLL,
        )
    }

    #[cfg(test)]
    pub fn with_client(
        meta: MetadataClient,
        output: PathBuf,
        client: Client,
        peers: Vec<SocketAddr>,
    ) -> Self {
        Self::build(
            meta,
            output,
            OnceCell::from(client),
            peers,
            Duration::from_secs(5),
            Duration::from_millis(100),
        )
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
            preview: Mutex::new(None),
            meta,
            client,
            output,
            peers,
            metadata_wait,
            poll,
            operations: Default::default(),
            stopping: Default::default(),
            cancel: opentdm_engine::http::CancellationToken::new(),
            inflight_lists: Default::default(),
            list_done: tokio::sync::Notify::new(),
            live: Mutex::new(HashMap::new()),
            pending_stops: Mutex::new(HashMap::new()),
            reserving: Mutex::new(std::collections::HashSet::new()),
            reserving_epoch: Default::default(),
            peer_pool: Arc::new(tokio::sync::Semaphore::new(256)),
        }))
    }

    /// 返回当前是否存在实时运行中的下载、做种或在途磁力解析，供关闭确认精确判断。
    pub fn has_active_work(&self) -> bool {
        !self.0.live.lock().unwrap().is_empty()
            || !self.0.pending_stops.lock().unwrap().is_empty()
            || self
                .0
                .inflight_lists
                .load(std::sync::atomic::Ordering::Acquire)
                > 0
    }

    pub fn refresh_rates(&self) {
        if let Some(client) = self.0.client.get() {
            let config = self.0.meta.admission.config();
            client.set_rates(config.download_kib * 1024, config.upload_kib * 1024);
        }
    }
    async fn client(&self) -> Result<&Client> {
        let client = self
            .0
            .client
            .get_or_try_init(|| Client::new(&self.0.output))
            .await
            .map_err(|_| Error::Engine)?;
        self.refresh_rates();
        Ok(client)
    }

    /// 启动恢复：运行中的任务一律置为暂停，不在启动时联网。
    pub async fn recover(&self) -> Result<()> {
        Ok(self.0.meta.bt_recover()?.resolve().await?)
    }

    pub async fn rows(&self) -> Result<Vec<BtSummary>> {
        // 不持有 operations 长锁，通过预约集合与完成版本号无锁过滤进行中的新增预约行。
        loop {
            let epoch = self
                .0
                .reserving_epoch
                .load(std::sync::atomic::Ordering::Acquire);
            let mut rows = self.0.meta.bt_list()?.resolve().await?;
            let reserving = self.0.reserving.lock().unwrap();
            let current = self
                .0
                .reserving_epoch
                .load(std::sync::atomic::Ordering::Acquire);
            if current != epoch {
                drop(reserving);
                continue;
            }
            if !reserving.is_empty() {
                rows.retain(|row| !reserving.contains(&row.id));
            }
            return Ok(rows);
        }
    }

    pub async fn receipt(
        &self,
        id: String,
        generation: i64,
        start: u32,
    ) -> Result<Vec<(u32, BtFile)>> {
        Ok(self
            .0
            .meta
            .bt_receipt(id, generation, start)?
            .resolve()
            .await?)
    }

    pub async fn row(&self, id: &str) -> Result<BtRow> {
        Ok(self.0.meta.bt_row(id.to_owned())?.resolve().await?)
    }

    pub(super) fn reserve_peers(&self, count: u32) -> Result<tokio::sync::OwnedSemaphorePermit> {
        self.0
            .peer_pool
            .clone()
            .try_acquire_many_owned(count)
            .map_err(|_| Error::PeerCapacity)
    }

    /// 只为实际联网的磁力预留连接。超时可重试，必须与格式错误分开反馈，并响应应用退出取消。
    async fn list(&self, source: &BtSource) -> Result<Listing> {
        if self.0.stopping.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Engine);
        }
        self.0
            .inflight_lists
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let _inflight = ListGuard(self.0.clone());
        if self.0.stopping.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Engine);
        }
        let _peers = match source {
            BtSource::Magnet(_) => Some(self.reserve_peers(opentdm_engine::bt::MAGNET_PEERS)?),
            BtSource::Torrent(_) => None,
        };
        let work = async {
            self.client()
                .await?
                .list(source.engine(), self.0.metadata_wait)
                .await
                .map_err(|error| match error {
                    ListError::MetadataTimeout => Error::MetadataTimeout,
                    ListError::InvalidMagnet => Error::InvalidMagnet,
                    ListError::Source => Error::Source,
                })
        };
        tokio::select! {
            biased;
            _ = self.0.cancel.cancelled() => Err(Error::Engine),
            result = work => result,
        }
    }

    /// 只解析元数据，供选择文件；不创建目录也不登记。
    pub async fn preview(&self, source: &BtSource) -> Result<BtPreview> {
        let listing = self.list(source).await?;
        let (name, files, total) = describe(&listing)?;
        let info_hash = listing.info_hash;
        let (_, trackers_truncated) =
            opentdm_engine::bt::trackers::extract_with_limit(&listing.torrent)
                .ok_or(Error::Source)?;
        // 预览和确认之间节点可能离线。仅在清单通过路径检查后暂存，避免提交时再次发现。
        *self.0.preview.lock().map_err(|_| Error::Engine)? = match source {
            BtSource::Magnet(link) => Some(MagnetPreview {
                key: Sha256::digest(link.as_bytes()).into(),
                listing: Arc::new(listing),
            }),
            BtSource::Torrent(_) => None,
        };
        Ok(BtPreview {
            trackers_truncated,
            info_hash,
            name,
            files,
            total,
        })
    }

    /// 目录校验可能失败，先共享清单供重试，成功后才释放，锁不跨越联网或文件操作。
    fn cached_preview(&self, source: &BtSource) -> Result<Option<Arc<Listing>>> {
        let BtSource::Magnet(link) = source else {
            return Ok(None);
        };
        let key: [u8; 32] = Sha256::digest(link.as_bytes()).into();
        let preview = self.0.preview.lock().map_err(|_| Error::Engine)?;
        // 完整来源匹配后再共享，不能仅凭相同的信息哈希使用旧 Tracker。
        Ok(preview
            .as_ref()
            .filter(|item| item.key == key)
            .map(|item| item.listing.clone()))
    }

    /// 登记并独占创建任务子目录；同一 key 重试返回同一任务，不重复创建。
    pub async fn add(&self, request: BtAdd) -> Result<(BtAcceptance, BtRow)> {
        let listing = match self.cached_preview(&request.source)? {
            Some(preview) => preview,
            None => Arc::new(self.list(&request.source).await?),
        };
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
        let selected_total: u64 = files
            .iter()
            .filter(|file| file.selected)
            .map(|file| file.size)
            .sum();

        let path = request.directory.clone();
        let folder = name.clone();
        let (directory, directory_path, record) = tokio::task::spawn_blocking(move || {
            let canonical = TargetDirectory::canonical(&path).map_err(|_| Error::Directory)?;
            let directory = TargetDirectory::open(&canonical).map_err(|_| Error::Directory)?;
            directory
                .check_name(&folder)
                .map_err(|_| Error::Directory)?;
            let record =
                serde_json::to_string(directory.identity()).map_err(|_| Error::Directory)?;
            Ok::<_, Error>((directory, canonical, record))
        })
        .await
        .map_err(|_| Error::Directory)??;

        let target_key = format!(
            "{:x}",
            Sha256::digest(format!("{record}\0{}", name.to_uppercase()))
        );
        let mut fingerprint = Sha256::new();
        fingerprint.update(listing.info_hash);
        fingerprint.update(record.as_bytes());
        fingerprint.update(name.as_bytes());
        for index in &selected {
            fingerprint.update((*index as u64).to_le_bytes());
        }
        let trackers =
            opentdm_engine::bt::trackers::extract(&listing.torrent).ok_or(Error::Source)?;
        let torrent =
            opentdm_engine::bt::trackers::replace(&listing.torrent, &[]).ok_or(Error::Source)?;
        let registration = BtRegistration {
            trackers,
            key: request.key,
            fingerprint: fingerprint.finalize().into(),
            id: uuid::Uuid::new_v4().simple().to_string(),
            source_identity: Sha256::digest(listing.info_hash).into(),
            info_hash: listing.info_hash,
            magnet: None,
            torrent: Some(torrent),
            directory: directory_path.to_string_lossy().into_owned(),
            directory_record: record,
            folder_name: name.clone(),
            target_key,
            total: selected_total,
            files,
        };
        let _guard = self.operation().await?;
        let reserved_id = registration.id.clone();
        self.0.reserving.lock().unwrap().insert(reserved_id.clone());
        let _reserving = ReserveGuard {
            inner: self.0.clone(),
            id: reserved_id,
        };
        let (acceptance, mut row) = self.0.meta.bt_reserve(registration)?.resolve().await?;
        if let BtAcceptance::Accepted(_) = acceptance {
            let creating = row.clone();
            let (objects, created) = tokio::task::spawn_blocking(move || {
                let mut objects = Manifest::default();
                let created = objects.create(&creating, directory);
                (objects, created)
            })
            .await
            .map_err(|_| Error::Directory)?;
            let bound = self.bind_objects(&row.id, &objects, created.is_ok()).await;
            if let Err(error) = created.and(bound) {
                // 预约事务已持久化 removing，入队失败与执行失败都用本次创建证明清理。
                // 未知提交结果可能已使任务可启动，需等重开数据库核实，不能据此删文件。
                if matches!(
                    error,
                    Error::Metadata(crate::metadata::Error::ResultUnknown)
                ) {
                    return Err(error);
                }
                let id = row.id.clone();
                if objects.owns_root() {
                    tokio::task::spawn_blocking(move || Manifest::cleanup(&row, Some(objects)))
                        .await
                        .map_err(|_| Error::Directory)??;
                }
                self.0.meta.bt_abort_register(id)?.resolve().await?;
                return Err(error);
            }
            row.state = "paused".into();
            row.error = None;
        }
        // 登记期间可能已产生另一份预览，只释放本次使用的对象，清理失败不改变已接收的结果。
        if let Ok(mut preview) = self.0.preview.lock() {
            preview.take_if(|item| Arc::ptr_eq(&item.listing, &listing));
        }
        Ok((acceptance, row))
    }
    async fn bind_objects(&self, id: &str, objects: &Manifest, complete: bool) -> Result<()> {
        if !objects.owns_root() {
            return Err(Error::Directory);
        }
        let encoded = serde_json::to_string(objects).map_err(|_| Error::Directory)?;
        self.0
            .meta
            .bt_bind_objects(id.into(), encoded, complete)?
            .resolve()
            .await?;
        Ok(())
    }

    async fn operation(&self) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        let guard = self.0.operations.lock().await;
        if self.0.stopping.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Engine);
        }
        Ok(guard)
    }
    async fn objects(&self, id: &str) -> Result<Option<Manifest>> {
        self.0
            .meta
            .bt_objects(id.to_owned())?
            .resolve()
            .await?
            .map(|text| serde_json::from_str(&text).map_err(|_| Error::Directory))
            .transpose()
    }
    async fn tracker_urls(&self, row: &BtRow) -> Result<Vec<String>> {
        if let Some(urls) = self
            .0
            .meta
            .bt_tracker_urls(row.id.clone())?
            .resolve()
            .await?
        {
            return Ok(urls);
        }
        opentdm_engine::bt::trackers::extract(row.torrent.as_deref().ok_or(Error::Source)?)
            .ok_or(Error::Source)
    }

    pub async fn tracker_labels(&self, id: &str, generation: i64) -> Result<Vec<String>> {
        let _guard = self.operation().await?;
        let row = self.row(id).await?;
        if row.generation != generation || !matches!(row.state.as_str(), "paused" | "failed") {
            return Err(Error::Metadata(crate::metadata::Error::InvalidState));
        }
        self.tracker_urls(&row)
            .await?
            .iter()
            .map(|u| opentdm_engine::bt::trackers::label(u).ok_or(Error::Source))
            .collect()
    }

    pub async fn edit_trackers(
        &self,
        id: &str,
        generation: i64,
        keep: Vec<usize>,
        add: Vec<String>,
    ) -> Result<()> {
        let _guard = self.operation().await?;
        let row = self.row(id).await?;
        if row.generation != generation
            || !matches!(row.state.as_str(), "paused" | "failed")
            || keep.len().saturating_add(add.len()) > opentdm_engine::bt::trackers::MAX_TRACKERS
        {
            return Err(Error::Metadata(crate::metadata::Error::InvalidState));
        }
        let old = self.tracker_urls(&row).await?;
        let mut urls = Vec::new();
        for index in keep {
            let url = old.get(index).ok_or(Error::Source)?;
            if !urls.contains(url) {
                urls.push(url.clone());
            }
        }
        for value in add {
            let url = opentdm_engine::bt::trackers::address(&value)
                .ok_or(Error::Source)?
                .to_string();
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        let stripped = opentdm_engine::bt::trackers::replace(
            row.torrent.as_deref().ok_or(Error::Source)?,
            &[],
        )
        .ok_or(Error::Source)?;
        self.0
            .meta
            .bt_save_trackers(id.into(), generation, urls, stripped)?
            .resolve()
            .await?;
        Ok(())
    }

    async fn attach(&self, row: &BtRow) -> Result<Torrent> {
        let objects = self.objects(&row.id).await?.ok_or(Error::Directory)?;
        let opening = row.clone();
        let writing = self.0.meta.media.files(&row.id).write_owned().await;
        let files = tokio::task::spawn_blocking(move || {
            let _writing = writing;
            objects.open_files(&opening)
        })
            .await
            .map_err(|_| Error::Directory)??;
        let only = row
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.selected)
            .map(|(i, _)| i)
            .collect();
        let bytes = match self
            .0
            .meta
            .bt_tracker_urls(row.id.clone())?
            .resolve()
            .await?
        {
            Some(urls) => opentdm_engine::bt::trackers::replace(
                row.torrent.as_deref().ok_or(Error::Source)?,
                &urls,
            )
            .ok_or(Error::Source)?,
            None => row.torrent.clone().ok_or(Error::Source)?,
        };
        self.client()
            .await?
            .add_owned(
                Source::File(bytes),
                Self::folder_of(row),
                only,
                self.0.peers.clone(),
                files,
            )
            .await
            .map_err(|_| Error::Engine)
    }
    pub(crate) async fn media_block(
        &self,
        id: &str,
        generation: i64,
        index: usize,
        offset: u64,
        len: usize,
    ) -> std::result::Result<Vec<u8>, crate::media::Error> {
        use crate::media::Error as MediaError;
        // 在查询代次前登记读锁，离线校验由阻塞线程持锁至所有分片文件关闭。
        let reading = self.0.meta.media.files(id).read_owned().await;
        let row = self.row(id).await.map_err(|_| MediaError::Changed)?;
        let file = row.files.get(index).ok_or(MediaError::Changed)?;
        let completed = row.generation == generation + 1 && row.state == "completed";
        if (!completed && row.generation != generation)
            || !file.selected
            || row.state == "removing"
        {
            return Err(MediaError::Changed);
        }
        if offset >= file.size {
            return Err(MediaError::Unavailable);
        }
        let live = self
            .0
            .live
            .lock()
            .unwrap()
            .get(id)
            .map(|live| live.torrent.clone());
        if let Some(torrent) = live {
            drop(reading);
            return torrent
                .read_verified(index, offset, file.size, len)
                .await
                // 停止做种时引擎可能正在撤销流，重新检查代次和已发布文件。
                .ok_or(MediaError::Finalizing);
        }
        if !matches!(row.state.as_str(), "paused" | "failed" | "completed") {
            // detach 先于完成事务。短暂切换不能进入只等待用户恢复的暂停分支。
            return Err(MediaError::Finalizing);
        }
        let manifest = self
            .objects(id)
            .await
            .map_err(|_| MediaError::Unavailable)?
            .ok_or(MediaError::Unavailable)?;
        let is_completed = row.state == "completed";
        tokio::task::spawn_blocking(move || {
            let _reading = reading;
            let files = manifest
                .open_files_shared(&row)
                .map_err(|_| MediaError::Unavailable)?;
            let torrent = row.torrent.as_deref().ok_or(MediaError::Unavailable)?;
            opentdm_engine::bt::media::verified_block(
                torrent,
                row.info_hash,
                &files,
                index,
                offset,
                len,
            )
            .ok_or(if is_completed {
                MediaError::Unavailable
            } else {
                MediaError::Gap
            })
        })
        .await
        .map_err(|_| MediaError::Unavailable)?
    }
    fn folder_of(row: &BtRow) -> PathBuf {
        Path::new(&row.directory).join(&row.folder_name)
    }

    /// 开始或继续；重启后会话中没有该种子，按保存的种子字节重新加入并由引擎校验已有数据。
    pub async fn start(&self, id: &str) -> Result<BtRow> {
        let _guard = self.operation().await?;
        let row = self.row(id).await?;
        // 若上一轮停机提交在返回 ResultUnknown 后实际已落库，清除已过期的快照避免阻断新监控或暂停。
        self.clear_stale_pending_stop(id, row.generation, &row.state);
        match row.state.as_str() {
            "paused" | "failed" => {}
            "downloading" if self.monitored(id, row.generation) => return Ok(row),
            _ => return Err(Error::Metadata(crate::metadata::Error::InvalidState)),
        }
        let slot = self
            .0
            .meta
            .admission
            .reserve(crate::tasks::scheduling::Protocol::Bt)
            .ok_or(Error::TaskCapacity)?;
        let peers = self.reserve_peers(opentdm_engine::bt::TORRENT_PEERS)?;
        let running = self
            .0
            .meta
            .bt_transition(id.to_owned(), row.generation, "downloading", None)?
            .resolve()
            .await?;
        let torrent = match self.attach(&running).await {
            Ok(torrent) => torrent,
            Err(error) => {
                self.detach_and_save(
                    id,
                    PendingStop {
                        generation: running.generation,
                        state: "failed",
                        error: Some("engine-start"),
                        saved: None,
                    },
                )
                .await?;
                return Err(error);
            }
        };
        let monitor = self.spawn_monitor(id.to_owned(), running.generation, torrent.clone());
        self.0.live.lock().unwrap().insert(
            id.to_owned(),
            Live {
                generation: running.generation,
                torrent,
                _peers: peers,
                slot: Some(slot),
                monitor: Some(monitor),
            },
        );
        self.row(id).await
    }

    #[cfg(test)]
    pub(crate) fn live_count(&self) -> usize {
        self.0.live.lock().unwrap().len()
    }

    fn monitored(&self, id: &str, generation: i64) -> bool {
        self.0
            .live
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|live| live.generation == generation && live.monitor.is_some())
    }

    /// 按任务代次轮询同一引擎句柄，直到终态落库或暂停操作取消监控。
    fn spawn_monitor(&self, id: String, generation: i64, torrent: Torrent) -> JoinHandle<()> {
        let weak = Arc::downgrade(&self.0);
        let poll = self.0.poll;
        tokio::spawn(async move {
            loop {
                // 空闲等待不占用操作锁，也不延长服务生命周期。
                tokio::time::sleep(poll).await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let service = BtService(inner);
                // 与暂停、删除串行采样，避免旧快照覆盖新状态。
                let _guard = service.0.operations.lock().await;
                // 已移出会话后不能再采样旧句柄。删除、手动暂停或新代次会接管保存责任。
                if let Some(pending) = service.pending_stop(&id) {
                    if pending.generation == generation {
                        if service.commit_stop(&id, pending).await.is_ok()
                            || service.pending_stop(&id).is_none()
                        {
                            return;
                        }
                        continue;
                    }
                    if pending.generation > generation {
                        return;
                    }
                    // 低于当前监控代次的快照已过时，清理后继续监控本轮下载。
                    service.remove_pending_stop(&id, pending.generation);
                }
                if !service.monitored(&id, generation) {
                    return;
                }
                let progress = torrent.progress();
                if service.persist(&id, generation, &progress).await.is_err() {
                    // 暂时写入失败时保留监控，下轮重新采样并提交。
                    continue;
                }
                if progress.finished || progress.state == State::Failed {
                    return;
                }
            }
        })
    }

    /// 定时采样和暂停共用同一写入规则，沿用代次检查以拒绝迟到的有效分片统计。
    pub(super) async fn save_progress(
        &self,
        id: &str,
        generation: i64,
        saved: Option<u64>,
    ) -> Result<()> {
        // 初始校验中暂停时没有分片统计，跳过写入可保留续传进度，不能用零覆盖。
        if let Some(bytes) = saved {
            let pending = self.0.meta.bt_save_progress(id.into(), generation, bytes)?;
            pending.resolve().await?;
        }
        Ok(())
    }

    fn pending_stop(&self, id: &str) -> Option<PendingStop> {
        self.0.pending_stops.lock().unwrap().get(id).copied()
    }

    fn remove_pending_stop(&self, id: &str, generation: i64) {
        let mut stops = self.0.pending_stops.lock().unwrap();
        if stops.get(id).is_some_and(|item| item.generation == generation) {
            stops.remove(id);
        }
    }

    fn clear_stale_pending_stop(&self, id: &str, generation: i64, state: &str) {
        let mut stops = self.0.pending_stops.lock().unwrap();
        if stops
            .get(id)
            .is_some_and(|item| item.generation != generation || state != "downloading")
        {
            stops.remove(id);
        }
    }

    #[cfg(test)]
    pub(super) fn inject_stale_pending_stop_for_test(&self, id: &str, generation: i64) {
        self.0.pending_stops.lock().unwrap().insert(
            id.into(),
            PendingStop {
                generation,
                saved: Some(0),
                state: "paused",
                error: None,
            },
        );
    }

    #[cfg(test)]
    pub(super) async fn hold_operations_for_test(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.0.operations.lock().await
    }

    async fn commit_stop(&self, id: &str, snapshot: PendingStop) -> Result<BtRow> {
        let result = self
            .0
            .meta
            .bt_transition_with_progress(
                id.into(),
                snapshot.generation,
                snapshot.state,
                snapshot.error.map(String::from),
                snapshot.saved,
            )?
            .resolve()
            .await;
        match result {
            Ok(row) => {
                self.remove_pending_stop(id, snapshot.generation);
                Ok(row)
            }
            Err(
                error @ (crate::metadata::Error::StaleGeneration
                | crate::metadata::Error::NotFound),
            ) => {
                // 代次已推进或任务已不存在，旧快照不可能再提交，立即清理以防卡死暂停与退出。
                self.remove_pending_stop(id, snapshot.generation);
                Err(error.into())
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn detach_and_save(&self, id: &str, snapshot: PendingStop) -> Result<BtRow> {
        self.detach(id).await?;
        self.0
            .pending_stops
            .lock()
            .unwrap()
            .insert(id.into(), snapshot);
        self.commit_stop(id, snapshot).await
    }

    async fn persist(
        &self,
        id: &str,
        generation: i64,
        progress: &opentdm_engine::bt::Progress,
    ) -> Result<()> {
        let failed = progress.state == State::Failed;
        if !failed && !progress.finished {
            return self.save_progress(id, generation, progress.saved).await;
        }
        let snapshot = PendingStop {
            generation,
            saved: progress.saved,
            state: if failed { "failed" } else { "completed" },
            error: failed.then_some("engine-failed"),
        };
        if failed || !self.row(id).await?.seed {
            self.detach_and_save(id, snapshot).await?;
        } else {
            self.commit_stop(id, snapshot).await?;
            if let Some(live) = self.0.live.lock().unwrap().get_mut(id) {
                live.slot = None;
            }
        }
        Ok(())
    }
    // Caller holds operations, including while waiting for the engine and metadata.
    async fn detach(&self, id: &str) -> Result<()> {
        let torrent = self
            .0
            .live
            .lock()
            .unwrap()
            .get(id)
            .map(|l| l.torrent.clone());
        if let Some(torrent) = torrent {
            let client = self.client().await?;
            if torrent.progress().state != State::Failed {
                client.pause(&torrent).await.map_err(|_| Error::Engine)?;
            }
            client.forget(&torrent).await.map_err(|_| Error::Engine)?;
            self.0.live.lock().unwrap().remove(id);
        }
        Ok(())
    }
    fn cancel_monitor(&self, id: &str) {
        if let Some(monitor) = self
            .0
            .live
            .lock()
            .unwrap()
            .get_mut(id)
            .and_then(|l| l.monitor.take())
        {
            monitor.abort();
        }
    }
    /// 持有操作锁时暂停指定任务，返回落库后的任务行；保存退出也复用此流程。
    async fn pause_locked(&self, id: &str) -> Result<BtRow> {
        let row = match self.row(id).await {
            Ok(row) => row,
            Err(Error::Metadata(crate::metadata::Error::NotFound)) => {
                self.0.pending_stops.lock().unwrap().remove(id);
                return Err(Error::Metadata(crate::metadata::Error::NotFound));
            }
            Err(error) => return Err(error),
        };
        if let Some(snapshot) = self.pending_stop(id) {
            if snapshot.generation == row.generation && row.state == "downloading" {
                return self.commit_stop(id, snapshot).await;
            }
            // 上一轮 ResultUnknown 实际已提交时，清除过期快照并按当前库状态继续处理。
            self.remove_pending_stop(id, snapshot.generation);
        }
        self.cancel_monitor(id);
        if row.state != "downloading" {
            self.detach(id).await?;
            return Ok(row);
        }
        let torrent = self
            .0
            .live
            .lock()
            .unwrap()
            .get(id)
            .map(|l| l.torrent.clone());
        let mut snapshot = PendingStop {
            generation: row.generation,
            saved: None,
            state: "paused",
            error: None,
        };
        if let Some(t) = torrent {
            if t.progress().state != State::Failed
                && self.client().await?.pause(&t).await.is_err()
                && t.progress().state != State::Failed
            {
                return Err(Error::Engine);
            }
            let progress = t.progress();
            if progress.state == State::Failed {
                snapshot.state = "failed";
                snapshot.error = Some("engine-failed");
            }
            snapshot.saved = progress.saved;
        }
        self.detach_and_save(id, snapshot).await
    }
    pub async fn pause(&self, id: &str) -> Result<BtRow> {
        let _guard = self.operation().await?;
        self.pause_locked(id).await
    }
    pub async fn stop(&self) -> Result<()> {
        self.0
            .stopping
            .store(true, std::sync::atomic::Ordering::Release);
        self.0.cancel.cancel();
        // 先等待已取消的在途磁力解析退出，防止退出后仍遗留后台联网任务。
        loop {
            let notified = self.0.list_done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self
                .0
                .inflight_lists
                .load(std::sync::atomic::Ordering::Acquire)
                == 0
            {
                break;
            }
            notified.await;
        }
        let _guard = self.0.operations.lock().await;
        let mut ids: std::collections::BTreeSet<_> =
            self.0.live.lock().unwrap().keys().cloned().collect();
        ids.extend(self.0.pending_stops.lock().unwrap().keys().cloned());
        for row in self.0.meta.bt_list()?.resolve().await? {
            if row.state == "downloading" {
                ids.insert(row.id);
            }
        }
        for id in ids {
            self.pause_locked(&id).await?;
        }
        Ok(())
    }
    pub async fn set_seed(&self, id: &str, seed: bool) -> Result<()> {
        let _guard = self.operation().await?;
        let row = self.row(id).await?;
        if row.state == "completed" {
            if !seed {
                self.detach(id).await?;
            } else if !self.0.live.lock().unwrap().contains_key(id) {
                let peers = self.reserve_peers(opentdm_engine::bt::TORRENT_PEERS)?;
                let t = self.attach(&row).await?;
                self.0.live.lock().unwrap().insert(
                    id.into(),
                    Live {
                        generation: row.generation,
                        torrent: t,
                        _peers: peers,
                        slot: None,
                        monitor: None,
                    },
                );
            }
        }
        let saved = self.0.meta.bt_set_seed(id.into(), seed)?.resolve().await;
        if saved.is_err() && seed && row.state == "completed" {
            self.detach(id).await?;
        }
        Ok(saved?)
    }
    pub async fn delete(&self, id: &str) -> Result<BtDeleteReport> {
        let _guard = self.operation().await?;
        let generation = self.0.meta.bt_begin_delete(id.into())?.resolve().await?;
        self.0.pending_stops.lock().unwrap().remove(id);
        self.cancel_monitor(id);
        self.detach(id).await?;
        let row = self.row(id).await?;
        let objects = self.objects(id).await?;
        let writing = self.0.meta.media.files(id).write_owned().await;
        let report = tokio::task::spawn_blocking(move || {
            let _writing = writing;
            Manifest::cleanup(&row, objects)
        })
            .await
            .map_err(|_| Error::Directory)??;
        self.0
            .meta
            .bt_finish_delete(id.into(), generation)?
            .resolve()
            .await?;
        Ok(report)
    }
}
