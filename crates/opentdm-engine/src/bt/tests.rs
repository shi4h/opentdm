use super::*;
use librqbit::{spawn_utils::BlockingSpawner, create_torrent, CreateTorrentOptions};
use std::{net::Ipv4Addr, time::Duration};

/// 无 Tracker 的磁力没有备用入口，默认两台引导机都失联时仍应有其它选择。
#[test]
fn magnet_has_redundant_bootstrap_hosts() {
    let config = session_options().dht.unwrap();
    let hosts = config.bootstrap_addrs.unwrap_or_default();
    assert!(hosts.contains(&"dht.transmissionbt.com:6881".to_owned()));
    assert!(hosts.contains(&"dht.libtorrent.org:25401".to_owned()));
    assert!(hosts.iter().collect::<std::collections::HashSet<_>>().len() >= 4);
}

/// 隔离所有公网入口，复现无 Tracker、无可用节点时的等待，防止超时重新混入格式错误。
#[tokio::test]
async fn trackerless_magnet_timeout_is_distinct_from_invalid_input() {
    let dir = tempfile::tempdir().unwrap();
    let options = SessionOptions {
        dht: Some(librqbit::DhtSessionConfig {
            bootstrap_addrs: Some(Vec::new()),
            persistence: None,
            port: None,
        }),
        ..local_options()
    };
    // 使用真实的只读预览入口，超时预算缩短以便稳定回归。
    let client = Client(Session::new_with_opts(dir.path().into(), options).await.unwrap());
    let wait = Duration::from_millis(80);
    let bad = Source::Magnet("magnet:?xt=urn:btih:broken".into());
    assert_eq!(client.list(bad, wait).await.unwrap_err(), ListError::InvalidMagnet);

    // 大小写混合协议和中文显示名都不应影响哈希识别。
    let valid = Source::Magnet(
        "Magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=%E5%B0%8F.mp4".into(),
    );
    assert_eq!(client.list(valid, wait).await.unwrap_err(), ListError::MetadataTimeout);
}

/// 复现验收时只校验了首片的快照，暂停标记不改变校验字节的含义。
#[test]
fn initial_check_does_not_report_saved_bytes() {
    for paused in [false, true] {
        let progress = Progress::from_stats(librqbit::TorrentStats {
            state: TorrentStatsState::Initializing { paused },
            progress_bytes: 16_384,
            total_bytes: 65_536,
            uploaded_bytes: 0,
            finished: false,
            file_progress: vec![],
            error: None,
            live: None,
        });
        // 无论定时采样还是暂停时采样，都不能将校验量当成可保存的分片量。
        assert_eq!(progress.saved, None, "paused={paused}");
    }
}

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

#[tokio::test(flavor = "multi_thread")]
async fn loopback_peer_downloads_a_single_file_torrent() {
    single_file(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn utp_only_peer_downloads_exact_bytes() { single_file(true).await; }

async fn single_file(utp: bool) {
    let options = || {
        let mut options = local_options();
        if utp {
            options.listen.as_mut().unwrap().mode = librqbit::ListenerMode::UtpOnly;
            options.connect = Some(librqbit::ConnectionOptions { enable_tcp: false, ..Default::default() });
        }
        options
    };
    let temp = tempfile::tempdir().unwrap();
    let seed_dir = temp.path().join("seed");
    let out_dir = temp.path().join("out");
    std::fs::create_dir(&seed_dir).unwrap();
    std::fs::create_dir(&out_dir).unwrap();
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let source = seed_dir.join("payload.bin");
    std::fs::write(&source, &data).unwrap();
    let created = create_torrent(
        &source,
        CreateTorrentOptions { piece_length: Some(16384), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await
    .unwrap();
    let torrent_bytes = created.as_bytes().unwrap();

    let seeder = Session::new_with_opts(temp.path().join("unused"), options()).await.unwrap();
    let handle = seeder
        .add_torrent(
            AddTorrent::TorrentFileBytes(torrent_bytes.clone()),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(seed_dir.to_string_lossy().into_owned()),
                ..AddTorrentOptions::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !handle.stats().finished {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("seeder never became complete");
    let address = seeder.listen_addr().expect("seeder listen address");

    let session = Session::new_with_opts(temp.path().join("unused2"), options()).await.unwrap();
    let client = Client(session);
    let torrent = client
        .add(Source::File(torrent_bytes.to_vec()), out_dir.clone(), None, vec![address])
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while !torrent.progress().finished {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("download never finished");
    let progress = torrent.progress();
    assert_eq!(progress.total, data.len() as u64);
    // 传输完成后应提供实际分片字节数，不能继续沿用初始化时的未知值。
    assert_eq!(progress.saved, Some(data.len() as u64));
    assert_eq!(std::fs::read(out_dir.join("payload.bin")).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread")]
async fn list_reports_files_of_a_multi_file_torrent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("album");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.bin"), vec![1u8; 20_000]).unwrap();
    std::fs::write(root.join("sub").join("b.bin"), vec![2u8; 5_000]).unwrap();
    let created = create_torrent(
        &root,
        CreateTorrentOptions { piece_length: Some(16384), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await
    .unwrap();
    let bytes = created.as_bytes().unwrap();
    let session = Session::new_with_opts(temp.path().join("unused"), local_options()).await.unwrap();
    let client = Client(session);
    let listing = client
        .list(Source::File(bytes.to_vec()), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(listing.name.as_deref(), Some("album"));
    let mut files: Vec<(String, u64)> =
        listing.files.iter().map(|file| (file.path.join("/"), file.size)).collect();
    files.sort();
    assert_eq!(
        files,
        vec![("a.bin".to_string(), 20_000), ("sub/b.bin".to_string(), 5_000)]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn loopback_multi_file_selection_layout() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("album");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let first: Vec<u8> = (0..32_768u32).map(|i| (i % 13) as u8).collect();
    let second: Vec<u8> = (0..32_768u32).map(|i| (i % 7) as u8).collect();
    std::fs::write(root.join("a.bin"), &first).unwrap();
    std::fs::write(root.join("sub").join("b.bin"), &second).unwrap();
    let created = create_torrent(
        &root,
        CreateTorrentOptions { piece_length: Some(16384), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await
    .unwrap();
    let bytes = created.as_bytes().unwrap();
    let seeder = Session::new_with_opts(temp.path().join("unused"), local_options()).await.unwrap();
    let handle = seeder
        .add_torrent(
            AddTorrent::TorrentFileBytes(bytes.clone()),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(root.to_string_lossy().into_owned()),
                ..AddTorrentOptions::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !handle.stats().finished {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("seeder never became complete");
    let address = seeder.listen_addr().unwrap();

    let out_dir = temp.path().join("out");
    std::fs::create_dir(&out_dir).unwrap();
    let session = Session::new_with_opts(temp.path().join("unused2"), local_options()).await.unwrap();
    let client = Client(session);
    let listing = client.list(Source::File(bytes.to_vec()), Duration::from_secs(5)).await.unwrap();
    let index = listing.files.iter().position(|file| file.path == vec!["a.bin".to_string()]).unwrap();
    let torrent = client
        .add(Source::File(bytes.to_vec()), out_dir.clone(), Some(vec![index]), vec![address])
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while !torrent.progress().finished {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("download never finished");
    let mut found = Vec::new();
    fn walk(path: &Path, base: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap().path();
            if entry.is_dir() {
                walk(&entry, base, found);
            } else {
                let normalized = entry
                    .strip_prefix(base)
                    .unwrap()
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                found.push(normalized);
            }
        }
    }
    walk(&out_dir, &out_dir, &mut found);
    found.sort();
    assert_eq!(found, vec!["a.bin".to_string(), "sub/b.bin".to_string()]);
    let skipped = std::fs::read(out_dir.join("sub").join("b.bin")).unwrap();
    let chosen = std::fs::read(out_dir.join("a.bin")).unwrap();
    assert!(chosen == first);
    assert_eq!(skipped.len(), 0);
    client.forget(&torrent).await.unwrap();
}

#[tokio::test]
async fn session_upload_budget_allows_initial_burst_and_then_paces_bytes() {
    use std::num::NonZeroU32;
    let temp = tempfile::tempdir().unwrap();
    let mut options = local_options();
    options.ratelimits = session_options().ratelimits;
    let session = Session::new_with_opts(temp.path().into(), options).await.unwrap();
    let burst = NonZeroU32::new(UPLOAD_BYTES_PER_SECOND).unwrap();
    let half = NonZeroU32::new(UPLOAD_BYTES_PER_SECOND / 2).unwrap();
    let start = std::time::Instant::now();
    session.ratelimits.prepare_for_upload(burst).await.unwrap();
    session.ratelimits.prepare_for_upload(half).await.unwrap();
    assert!(start.elapsed() >= Duration::from_millis(450));
}

/// 私有种子经 Tracker 替换重建信封后，info_hash 与 private=1 标记必须原样保留。
#[test]
fn private_torrent_envelope_preserves_info_hash_and_private_flag() {
    let info = b"d6:lengthi16384e4:name8:priv.bin12:piece lengthi16384e6:pieces20:012345678901234567897:privatei1ee";
    let mut raw = Vec::new();
    raw.extend_from_slice(b"d8:announce31:http://old.example/announce/key4:info");
    raw.extend_from_slice(info);
    raw.push(b'e');

    let original = librqbit::torrent_from_bytes(&raw).unwrap();
    assert_eq!(original.info.raw_bytes.as_ref(), info.as_slice());

    let updated = trackers::replace(
        &raw,
        &["https://new.example:8443/announce/secret".to_owned()],
    )
    .unwrap();
    assert!(!updated.windows(11).any(|w| w == b"old.example"));
    let parsed = librqbit::torrent_from_bytes(&updated).unwrap();
    assert_eq!(parsed.info_hash, original.info_hash);
    assert_eq!(parsed.info.raw_bytes.as_ref(), info.as_slice());
    assert_eq!(
        trackers::extract(&updated).unwrap(),
        vec!["https://new.example:8443/announce/secret".to_owned()]
    );
}

/// 公共种子附带超过 128 个 Tracker 时截断保留前 128 个有效地址，不整份拒绝。
#[test]
fn extract_caps_large_tracker_list_at_128_without_rejecting() {
    let info = b"d6:lengthi16384e4:name5:a.bin12:piece lengthi16384e6:pieces20:01234567890123456789e";
    let mut raw = Vec::new();
    raw.extend_from_slice(b"d13:announce-listll");
    for i in 0..150 {
        let url = format!("http://tracker-{i}.example:8080/announce");
        raw.extend(url.len().to_string().bytes());
        raw.push(b':');
        raw.extend(url.bytes());
    }
    raw.extend_from_slice(b"ee4:info");
    raw.extend_from_slice(info);
    raw.push(b'e');

    let (mut urls, truncated) = trackers::extract_with_limit(&raw).unwrap();
    assert!(truncated);
    assert_eq!(urls.len(), 128);
    assert_eq!(urls[0], "http://tracker-0.example:8080/announce");
    assert_eq!(urls[127], "http://tracker-127.example:8080/announce");
    urls.push(urls[0].clone());
    urls.push("invalid".into());
    let exact = trackers::replace(&raw, &urls).unwrap();
    let (urls, truncated) = trackers::extract_with_limit(&exact).unwrap();
    assert_eq!(urls.len(), 128);
    assert!(!truncated);
}
