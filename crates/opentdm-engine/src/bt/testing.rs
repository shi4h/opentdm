//! 回环测试辅助：不使用 DHT 与公网端口，在本机构造种子文件和做种端。
use super::Client;
use librqbit::{
    create_torrent, spawn_utils::BlockingSpawner, AddTorrent, AddTorrentOptions, CreateTorrentOptions,
    ListenerOptions, ManagedTorrent, Session, SessionOptions,
};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
    time::Duration,
};

fn local_options() -> SessionOptions {
    SessionOptions {
        dht: None,
        disable_local_service_discovery: true,
        listen: Some(ListenerOptions {
            listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
            ..ListenerOptions::default()
        }),
        ..SessionOptions::default()
    }
}

/// 只监听回环地址、不连 DHT 的下载端。
pub async fn loopback_client(default_output: &Path) -> Client {
    let session = Session::new_with_opts(default_output.to_owned(), local_options())
        .await
        .expect("loopback session");
    Client::from_session(session)
}

/// 为文件或目录生成 .torrent 字节。
pub async fn make_torrent(root: &Path, piece_length: u32) -> Vec<u8> {
    create_torrent(
        root,
        CreateTorrentOptions { piece_length: Some(piece_length), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await
    .expect("create torrent")
    .as_bytes()
    .expect("torrent bytes")
    .to_vec()
}

/// 已完成校验的做种端；丢弃后会话随之关闭。
pub struct Seeder {
    _session: Arc<Session>,
    _handle: Arc<ManagedTorrent>,
    address: SocketAddr,
}

impl Seeder {
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

/// `content` 是已有完整内容的目录（多文件）或其父目录（单文件）。
pub async fn seed(torrent: Vec<u8>, content: &Path) -> Seeder {
    let session = Session::new_with_opts(content.to_owned(), local_options())
        .await
        .expect("seeder session");
    let handle = session
        .add_torrent(
            AddTorrent::TorrentFileBytes(torrent.into()),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(content.to_string_lossy().into_owned()),
                ..AddTorrentOptions::default()
            }),
        )
        .await
        .expect("seed add")
        .into_handle()
        .expect("seed handle");
    tokio::time::timeout(Duration::from_secs(20), async {
        while !handle.stats().finished {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("seeder never became complete");
    let address = session.listen_addr().expect("seeder listen address");
    Seeder { _session: session, _handle: handle, address }
}
