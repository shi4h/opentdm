//! BT 引擎窄封装：会话、添加种子或磁力、进度与暂停。存储与续传交给 librqbit，不进入单工作文件账本。
pub mod media;
mod storage;
pub mod trackers;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerOptions, ManagedTorrent, Session,
    SessionOptions, TorrentStatsState,
};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(any(test, feature = "loopback-test"))]
pub mod testing;
#[cfg(test)]
mod tests;

pub const TORRENT_PEERS: u32 = 32;
// librqbit 9.1.0 dht_utils::read_metainfo_from_peer_receiver uses its own semaphore.
pub const MAGNET_PEERS: u32 = 128;
pub const UPLOAD_BYTES_PER_SECOND: u32 = 1024 * 1024;

/// 无 Tracker 的磁力完全依赖 DHT。保留库的引导地址，补充入口以降低冷启动时的失联概率。
fn session_options() -> SessionOptions {
    let hosts = librqbit::dht::DHT_BOOTSTRAP
        .iter()
        .copied()
        .chain(["router.bittorrent.com:6881", "router.utorrent.com:6881"])
        .map(str::to_owned)
        .collect();
    SessionOptions {
        // 仅引导入网，不把公共 Tracker 注入已有任务或私有种子。
        dht: Some(librqbit::DhtSessionConfig {
            bootstrap_addrs: Some(hosts),
            ..Default::default()
        }),
        ratelimits: librqbit::limits::LimitsConfig {
            upload_bps: std::num::NonZeroU32::new(UPLOAD_BYTES_PER_SECOND),
            ..Default::default()
        },
        disable_local_service_discovery: true,
        listen: Some(ListenerOptions {
            mode: librqbit::ListenerMode::TcpAndUtp,
            ..Default::default()
        }),
        ..SessionOptions::default()
    }
}

/// 预览只传递可安全展示的错误类别，防止底层异常带出完整磁力与 Tracker 密钥。
#[derive(Debug, PartialEq, Eq)]
pub enum ListError {
    InvalidMagnet,
    Source,
    MetadataTimeout,
}

/// BT 任务的粗粒度状态，不暴露底层库类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Initializing,
    Live,
    Paused,
    Failed,
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub state: State,
    pub finished: bool,
    /// 有分片统计时才提供已保存字节数，缺少统计时调用方应保留原值。
    pub saved: Option<u64>,
    pub total: u64,
    pub uploaded: u64,
}

/// 一个已加入会话的种子；克隆共享同一个底层句柄。
#[derive(Clone)]
pub struct Torrent(Arc<ManagedTorrent>);

impl Torrent {
    /// 一次读取同一时刻的状态与字节数，避免跨越初始校验和下载的切换点。
    pub fn progress(&self) -> Progress {
        Progress::from_stats(self.0.stats())
    }
}

impl Progress {
    /// 将引擎快照转换成业务进度，供定时保存和暂停时共用。
    fn from_stats(stats: librqbit::TorrentStats) -> Self {
        // librqbit 初始化时即使已请求暂停，progress_bytes 仍是扫描量，写入会虚增或冲掉续传进度。
        let (state, saved) = match stats.state {
            TorrentStatsState::Initializing { .. } => (State::Initializing, None),
            // 只有分片统计可用时，零值才表示校验后确实没有有效分片。
            TorrentStatsState::Live => (State::Live, Some(stats.progress_bytes)),
            TorrentStatsState::Paused => (State::Paused, Some(stats.progress_bytes)),
            TorrentStatsState::Error => (State::Failed, None),
        };
        Progress {
            state,
            finished: stats.finished,
            saved,
            total: stats.total_bytes,
            uploaded: stats.uploaded_bytes,
        }
    }
}

/// 默认保守：保留 DHT，关闭 UPnP 与本地发现；做种由调用方在完成后停止。
pub struct Client(Arc<Session>);

impl Client {
    pub fn set_rates(&self, download: u32, upload: u32) {
        use std::num::NonZeroU32;
        let limits = &self.0.ratelimits;
        let download = NonZeroU32::new(download);
        let upload = NonZeroU32::new(upload);
        if limits.get_download_bps() != download {
            limits.set_download_bps(download);
        }
        if limits.get_upload_bps() != upload {
            limits.set_upload_bps(upload);
        }
    }
    #[cfg(any(test, feature = "loopback-test"))]
    pub(crate) fn from_session(session: Arc<Session>) -> Self {
        Self(session)
    }

    /// 创建下载会话。另一实例占用上次的 DHT 端口时，改用临时端口且不覆盖它的缓存。
    pub async fn new(default_output: &Path) -> Result<Self, String> {
        let first = Session::new_with_opts(default_output.to_owned(), session_options()).await;
        let session = match first {
            Err(error)
                if matches!(
                    error.downcast_ref::<librqbit::dht::Error>(),
                    Some(librqbit::dht::Error::Bind(_))
                ) =>
            {
                // 只对绑定失败重试一次，其他初始化错误原样交给应用层。
                let mut options = session_options();
                if let Some(dht) = &mut options.dht {
                    dht.persistence = None;
                }
                Session::new_with_opts(default_output.to_owned(), options).await
            }
            result => result,
        };
        session.map(Self).map_err(|error| format!("{error:#}"))
    }

    /// `source` 为磁力链接，或 .torrent 文件字节；`folder` 是本任务独占的输出目录。
    pub async fn add(
        &self,
        source: Source,
        folder: PathBuf,
        only_files: Option<Vec<usize>>,
        peers: Vec<SocketAddr>,
    ) -> Result<Torrent, String> {
        self.add_impl(source, folder, only_files, peers, None).await
    }
    pub async fn add_owned(
        &self,
        source: Source,
        folder: PathBuf,
        only_files: Vec<usize>,
        peers: Vec<SocketAddr>,
        files: Vec<(String, std::fs::File)>,
    ) -> Result<Torrent, String> {
        self.add_impl(
            source,
            folder,
            Some(only_files),
            peers,
            Some(storage::Factory::from_handles(files)),
        )
        .await
    }
    async fn add_impl(
        &self,
        source: Source,
        folder: PathBuf,
        only_files: Option<Vec<usize>>,
        peers: Vec<SocketAddr>,
        storage_factory: Option<librqbit::storage::BoxStorageFactory>,
    ) -> Result<Torrent, String> {
        let add = match source {
            Source::Magnet(link) => AddTorrent::Url(link.into()),
            Source::File(bytes) => AddTorrent::TorrentFileBytes(bytes.into()),
        };
        let options = AddTorrentOptions {
            output_folder: Some(folder.to_string_lossy().into_owned()),
            only_files,
            peer_limit: Some(TORRENT_PEERS as usize),
            storage_factory,
            overwrite: false,
            initial_peers: (!peers.is_empty()).then_some(peers),
            ..AddTorrentOptions::default()
        };
        match self.0.add_torrent(add, Some(options)).await {
            Ok(AddTorrentResponse::Added(_, handle)) => Ok(Torrent(handle)),
            Ok(AddTorrentResponse::AlreadyManaged(_, _)) => Err("torrent already attached".into()),
            Ok(AddTorrentResponse::ListOnly(_)) => Err("unexpected list-only response".into()),
            Err(error) => Err(format!("{error:#}")),
        }
    }

    /// 暂停指定任务并返回引擎回执。重复暂停保持幂等，以便保存进度后移出会话。
    pub async fn pause(&self, torrent: &Torrent) -> Result<(), String> {
        // 初始校验被暂停后可能一直停留在 Initializing，等待初始化完成会卡住删除和退出。
        // librqbit 同步标记暂停，后续 forget 通过存储层取走并同步已登记的文件句柄。
        if !torrent.0.is_paused() {
            self.0.pause(&torrent.0).await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub async fn resume(&self, torrent: &Torrent) -> Result<(), String> {
        self.0
            .unpause(&torrent.0)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    /// 移出会话并停止上传，保留磁盘文件；用于完成后默认不做种和删除任务前。
    pub async fn forget(&self, torrent: &Torrent) -> Result<(), String> {
        self.0
            .delete(librqbit::api::TorrentIdOrHash::Id(torrent.0.id()), false)
            .await
            .map_err(|error| format!("{error:#}"))
    }

    /// 只请求文件清单。先核对引擎支持的 v1 哈希，避免把对端超时误报为链接格式错误。
    pub async fn list(
        &self,
        source: Source,
        wait: std::time::Duration,
    ) -> Result<Listing, ListError> {
        let magnet = matches!(source, Source::Magnet(_));
        let add = match source {
            Source::Magnet(mut link) => {
                // 桌面端允许协议名大小写混排，库只识别小写前缀，参数原文必须保留。
                if let Some(prefix) = link.get_mut(..7) {
                    prefix.make_ascii_lowercase();
                }
                librqbit_core::magnet::Magnet::parse(&link)
                    .ok()
                    .and_then(|m| m.as_id20())
                    .ok_or(ListError::InvalidMagnet)?;
                AddTorrent::Url(link.into())
            }
            Source::File(bytes) => AddTorrent::TorrentFileBytes(bytes.into()),
        };
        // 保持只读预览，只有用户确认文件选择后才能创建任务。
        let options = AddTorrentOptions {
            list_only: true,
            ..AddTorrentOptions::default()
        };
        let response = tokio::time::timeout(wait, self.0.add_torrent(add, Some(options)))
            .await
            .map_err(|_| {
                if magnet {
                    ListError::MetadataTimeout
                } else {
                    ListError::Source
                }
            })?
            .map_err(|_| ListError::Source)?;
        let AddTorrentResponse::ListOnly(listed) = response else {
            return Err(ListError::Source);
        };
        // 清单的路径安全与大小汇总由应用层统一校验。
        let files = listed
            .info
            .iter_file_details()
            .map(|detail| ListedFile {
                path: detail.filename.to_vec(),
                size: detail.len,
            })
            .collect();
        Ok(Listing {
            info_hash: listed.info_hash.0,
            name: listed.info.name().map(|name| name.into_owned()),
            torrent: listed.torrent_bytes.to_vec(),
            files,
        })
    }
}

pub enum Source {
    Magnet(String),
    File(Vec<u8>),
}

/// 只列文件的结果：路径分量未经清洗，由应用层负责拒绝或净化。
#[derive(Debug, Clone)]
pub struct Listing {
    pub info_hash: [u8; 20],
    pub name: Option<String>,
    pub torrent: Vec<u8>,
    pub files: Vec<ListedFile>,
}

#[derive(Debug, Clone)]
pub struct ListedFile {
    pub path: Vec<String>,
    pub size: u64,
}
