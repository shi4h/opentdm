use super::*;
use crate::metadata::BtRow;
use crate::metadata::{BtAcceptance, MetadataStore};
use opentdm_engine::bt::testing::{loopback_client, make_torrent, seed, Seeder};
use std::path::PathBuf;
use std::{path::Path, time::Duration};

struct Fixture {
    _temp: tempfile::TempDir,
    _store: MetadataStore,
    _seeder: Seeder,
    service: BtService,
    downloads: PathBuf,
    torrent: Vec<u8>,
    first: Vec<u8>,
    second: Vec<u8>,
}

async fn fixture() -> Fixture {
    fixture_with((0..32_768u32).map(|i| (i % 13) as u8).collect()).await
}
async fn fixture_with(first: Vec<u8>) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let content = temp.path().join("album");
    std::fs::create_dir_all(content.join("sub")).unwrap();
    let second: Vec<u8> = (0..32_768u32).map(|i| (i % 7) as u8).collect();
    std::fs::write(content.join("a.bin"), &first).unwrap();
    std::fs::write(content.join("sub").join("b.bin"), &second).unwrap();
    let torrent = make_torrent(&content, 16_384).await;
    let seeder = seed(torrent.clone(), &content).await;

    let root = temp.path().join("data-v2");
    std::fs::create_dir(&root).unwrap();
    let store = MetadataStore::open(root).unwrap();
    let downloads = temp.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    let client = loopback_client(&temp.path().join("unused")).await;
    let service = BtService::with_client(
        store.client(),
        downloads.clone(),
        client,
        vec![seeder.address()],
    );
    Fixture {
        _temp: temp,
        _store: store,
        _seeder: seeder,
        service,
        downloads,
        torrent,
        first,
        second,
    }
}

fn request(fixture: &Fixture, key: &str, selected: Option<Vec<usize>>) -> BtAdd {
    BtAdd {
        key: key.into(),
        source: BtSource::Torrent(fixture.torrent.clone()),
        directory: fixture.downloads.clone(),
        selected,
    }
}

async fn finished(service: &BtService, id: &str) -> BtRow {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let row = service.row(id).await.unwrap();
            if row.state == "completed" || row.state == "failed" {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("task never finished")
}

fn files_in(base: &Path) -> Vec<String> {
    fn walk(dir: &Path, base: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, base, found);
            } else {
                let normalized = path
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
    let mut found = Vec::new();
    walk(base, base, &mut found);
    found.sort();
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_lists_files_without_touching_disk() {
    let fixture = fixture().await;
    let preview = fixture
        .service
        .preview(&BtSource::Torrent(fixture.torrent.clone()))
        .await
        .unwrap();
    assert_eq!(preview.name, "album");
    assert_eq!(preview.total, 65_536);
    assert_eq!(preview.files.len(), 2);
    assert!(std::fs::read_dir(&fixture.downloads)
        .unwrap()
        .next()
        .is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_file_downloads_and_completed_task_leaves_the_session() {
    let fixture = fixture().await;
    let preview = fixture
        .service
        .preview(&BtSource::Torrent(fixture.torrent.clone()))
        .await
        .unwrap();
    let index = preview
        .files
        .iter()
        .position(|file| file.path == "a.bin")
        .unwrap();
    let (acceptance, row) = fixture
        .service
        .add(request(&fixture, "key-one", Some(vec![index])))
        .await
        .unwrap();
    assert!(matches!(acceptance, BtAcceptance::Accepted(_)));
    assert_eq!(row.state, "paused");
    assert_eq!(row.total, 32_768);
    fixture.service.start(&row.id).await.unwrap();
    let done = finished(&fixture.service, &row.id).await;
    assert_eq!(done.state, "completed");
    assert_eq!(done.saved, 32_768);
    let folder = fixture.downloads.join("album");
    assert_eq!(std::fs::read(folder.join("a.bin")).unwrap(), fixture.first);
    assert_ne!(
        std::fs::read(folder.join("sub").join("b.bin")).unwrap(),
        fixture.second
    );
    assert!(fixture.service.live_count() == 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn retrying_the_same_key_returns_the_same_task() {
    let fixture = fixture().await;
    let (_, first) = fixture
        .service
        .add(request(&fixture, "key-two", None))
        .await
        .unwrap();
    let (acceptance, again) = fixture
        .service
        .add(request(&fixture, "key-two", None))
        .await
        .unwrap();
    assert_eq!(acceptance, BtAcceptance::Existing(first.id.clone()));
    assert_eq!(again.id, first.id);
    assert_eq!(fixture.service.rows().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_folder_is_never_adopted() {
    let fixture = fixture().await;
    std::fs::create_dir(fixture.downloads.join("album")).unwrap();
    std::fs::write(fixture.downloads.join("album").join("mine.txt"), b"keep").unwrap();
    let result = fixture
        .service
        .add(request(&fixture, "key-three", None))
        .await;
    assert_eq!(result.err(), Some(Error::Directory));
    assert!(fixture.service.rows().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_removes_registered_files_and_keeps_unknown_ones() {
    let fixture = fixture().await;
    let (_, row) = fixture
        .service
        .add(request(&fixture, "key-four", None))
        .await
        .unwrap();
    fixture.service.start(&row.id).await.unwrap();
    assert_eq!(finished(&fixture.service, &row.id).await.state, "completed");
    let folder = fixture.downloads.join("album");
    assert_eq!(
        std::fs::read(folder.join("sub").join("b.bin")).unwrap(),
        fixture.second
    );
    std::fs::write(folder.join("sub").join("notes.txt"), b"mine").unwrap();

    let report = fixture.service.delete(&row.id).await.unwrap();
    assert_eq!(report.kept, vec!["sub/notes.txt".to_string()]);
    assert_eq!(files_in(&folder), vec!["sub/notes.txt".to_string()]);
    assert!(fixture.service.rows().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_of_untouched_task_removes_its_empty_folder() {
    let fixture = fixture().await;
    let (_, row) = fixture
        .service
        .add(request(&fixture, "key-five", None))
        .await
        .unwrap();
    assert!(fixture.downloads.join("album").is_dir());
    let report = fixture.service.delete(&row.id).await.unwrap();
    assert!(report.kept.is_empty());
    assert!(!fixture.downloads.join("album").exists());
}

/// 用隔离任务库验证校验期的未知量不会覆盖新任务或续传任务，校验后的真实零值仍可纠偏。
#[tokio::test(flavor = "multi_thread")]
async fn initial_check_preserves_saved_bytes_until_piece_stats_arrive() {
    let fixture = fixture().await;
    let service = &fixture.service;
    let (_, row) = service
        .add(request(&fixture, "key-check", None))
        .await
        .unwrap();

    // 按采样顺序模拟初次校验、传输两片、重新校验及校验后无有效分片。
    for (sample, expected) in [
        (None, 0),
        (Some(32_768), 32_768),
        (None, 32_768),
        (Some(0), 0),
    ] {
        // 每次都从库里回读，防止后续真实进度掩盖中间的错误写入。
        service
            .save_progress(&row.id, row.generation, sample)
            .await
            .unwrap();
        assert_eq!(service.row(&row.id).await.unwrap().saved, expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_resume_and_stop_manage_live_session_state() {
    let fixture = fixture().await;
    // 无初始 peer 时任务停留在 downloading，便于稳定验证进程内 pause -> start 复用与 stop 停机暂停。
    let idle_client = loopback_client(&fixture._temp.path().join("idle-unused")).await;
    let service = BtService::with_client(
        fixture._store.client(),
        fixture.downloads.clone(),
        idle_client,
        Vec::new(),
    );
    let (_, added) = service
        .add(request(&fixture, "key-pause", None))
        .await
        .unwrap();
    let started = service.start(&added.id).await.unwrap();
    assert_eq!(started.state, "downloading");
    assert_eq!(service.live_count(), 1);

    let paused = service.pause(&added.id).await.unwrap();
    assert_eq!(paused.state, "paused");
    assert_eq!(service.live_count(), 0);

    let resumed = service.start(&added.id).await.unwrap();
    assert_eq!(resumed.state, "downloading");
    assert_eq!(service.live_count(), 1);

    service.stop().await.unwrap();
    assert_eq!(service.row(&added.id).await.unwrap().state, "paused");
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_recovers_to_paused_and_resumes_existing_pieces() {
    let temp = tempfile::tempdir().unwrap();
    let content = temp.path().join("album");
    std::fs::create_dir_all(content.join("sub")).unwrap();
    let first: Vec<u8> = (0..32_768u32).map(|i| (i % 13) as u8).collect();
    let second: Vec<u8> = (0..32_768u32).map(|i| (i % 7) as u8).collect();
    std::fs::write(content.join("a.bin"), &first).unwrap();
    std::fs::write(content.join("sub").join("b.bin"), &second).unwrap();
    let torrent = make_torrent(&content, 16_384).await;
    let seeder = seed(torrent.clone(), &content).await;

    let root = temp.path().join("data-v2");
    std::fs::create_dir(&root).unwrap();
    let downloads = temp.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();

    // 第一阶段：登记并进入 downloading，且子目录已存在部分完整文件，随后直接丢弃服务模拟进程重启。
    let task_id = {
        let store = MetadataStore::open(root.clone()).unwrap();
        let client = loopback_client(&temp.path().join("first-unused")).await;
        let service = BtService::with_client(store.client(), downloads.clone(), client, Vec::new());
        let (_, added) = service
            .add(BtAdd {
                key: "key-restart".into(),
                source: BtSource::Torrent(torrent.clone()),
                directory: downloads.clone(),
                selected: None,
            })
            .await
            .unwrap();
        std::fs::write(downloads.join("album").join("a.bin"), &first).unwrap();
        let running = service.start(&added.id).await.unwrap();
        assert_eq!(running.state, "downloading");
        service.stop().await.unwrap();
        // Durable interrupted state, after releasing the previous process's OS handles.
        let paused = service.row(&added.id).await.unwrap();
        store
            .client()
            .bt_transition(added.id.clone(), paused.generation, "downloading", None)
            .unwrap()
            .resolve()
            .await
            .unwrap();
        added.id
    };

    // 第二阶段：重开数据库与全新 BT 会话，recover() 将运行中任务置为暂停，start() 校验已有分片并续传完成。
    let store = MetadataStore::open(root).unwrap();
    let client = loopback_client(&temp.path().join("second-unused")).await;
    let service = BtService::with_client(
        store.client(),
        downloads.clone(),
        client,
        vec![seeder.address()],
    );
    service.recover().await.unwrap();
    assert_eq!(service.row(&task_id).await.unwrap().state, "paused");

    service.start(&task_id).await.unwrap();
    let done = finished(&service, &task_id).await;
    assert_eq!(done.state, "completed");
    assert_eq!(done.saved, 65_536);
    assert_eq!(
        std::fs::read(downloads.join("album").join("a.bin")).unwrap(),
        first
    );
    assert_eq!(
        std::fs::read(downloads.join("album").join("sub").join("b.bin")).unwrap(),
        second
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn substituted_file_is_neither_opened_for_download_nor_removed() {
    let f = fixture().await;
    let (_, row) = f.service.add(request(&f, "swap", None)).await.unwrap();
    let path = f.downloads.join("album/a.bin");
    let original = f.downloads.join("original");
    std::fs::rename(&path, &original).unwrap();
    std::fs::write(&path, b"my file").unwrap();
    assert_eq!(f.service.start(&row.id).await.err(), Some(Error::Directory));
    assert_eq!(
        f.service.delete(&row.id).await.err(),
        Some(Error::Directory)
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"my file");
    assert_eq!(f.service.row(&row.id).await.unwrap().state, "removing");
    std::fs::rename(&path, f.downloads.join("kept")).unwrap();
    std::fs::rename(original, path).unwrap();
    f.service.delete(&row.id).await.unwrap();
    assert!(f.service.add(request(&f, "swap", None)).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_parent_keeps_deletion_pending_until_retry() {
    let f = fixture().await;
    let (_, row) = f.service.add(request(&f, "offline", None)).await.unwrap();
    let offline = f._temp.path().join("offline");
    std::fs::rename(&f.downloads, &offline).unwrap();
    assert_eq!(
        f.service.delete(&row.id).await.err(),
        Some(Error::Directory)
    );
    assert_eq!(f.service.row(&row.id).await.unwrap().state, "removing");
    std::fs::rename(offline, &f.downloads).unwrap();
    assert!(f.service.delete(&row.id).await.unwrap().kept.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn completed_seed_toggle_attaches_and_detaches_the_session() {
    let f = fixture().await;
    let (_, row) = f.service.add(request(&f, "seed", None)).await.unwrap();
    f.service.set_seed(&row.id, true).await.unwrap();
    f.service.start(&row.id).await.unwrap();
    assert_eq!(finished(&f.service, &row.id).await.state, "completed");
    assert_eq!(f.service.live_count(), 1);
    f.service.set_seed(&row.id, false).await.unwrap();
    assert_eq!(f.service.live_count(), 0);
    f.service.set_seed(&row.id, true).await.unwrap();
    assert_eq!(f.service.live_count(), 1);
    f.service.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_start_and_delete_leave_no_engine_handle() {
    let f = fixture().await;
    let (_, row) = f.service.add(request(&f, "race", None)).await.unwrap();
    let (_, deleted) = tokio::join!(f.service.start(&row.id), f.service.delete(&row.id));
    deleted.unwrap();
    assert_eq!(f.service.live_count(), 0);
    assert!(!f.downloads.join("album").exists());
    assert!(f.service.rows().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_seeding_and_magnet_resolution_contend_for_one_budget() {
    let fixture = fixture().await;
    let service = &fixture.service;
    // Leave precisely one live torrent's allocation available.
    let _other = service
        .reserve_peers(256 - opentdm_engine::bt::TORRENT_PEERS)
        .unwrap();
    let (_, first) = service
        .add(request(&fixture, "budget-first", None))
        .await
        .unwrap();
    let path = fixture._temp.path().join("other.bin");
    std::fs::write(&path, [42; 16384]).unwrap();
    let second_torrent = make_torrent(&path, 16384).await;
    let (_, second) = service
        .add(BtAdd {
            source: BtSource::Torrent(second_torrent),
            ..request(&fixture, "budget-second", None)
        })
        .await
        .unwrap();
    service.set_seed(&first.id, true).await.unwrap();
    service.start(&first.id).await.unwrap();
    assert_eq!(
        service.start(&second.id).await.err(),
        Some(Error::PeerCapacity)
    );
    assert_eq!(service.row(&second.id).await.unwrap().state, "paused");
    assert_eq!(
        service
            .preview(&BtSource::Magnet("magnet:?xt=synthetic".into()))
            .await
            .err(),
        Some(Error::PeerCapacity)
    );
    assert_eq!(finished(service, &first.id).await.state, "completed");
    assert_eq!(
        service.start(&second.id).await.err(),
        Some(Error::PeerCapacity)
    );
    service.set_seed(&first.id, false).await.unwrap();
    service.start(&second.id).await.unwrap();
    service.pause(&second.id).await.unwrap();
    service.set_seed(&first.id, true).await.unwrap();
    service.delete(&first.id).await.unwrap();
    service.start(&second.id).await.unwrap();
    service.delete(&second.id).await.unwrap();

    let _available = service
        .reserve_peers(opentdm_engine::bt::TORRENT_PEERS)
        .unwrap();
}

/// 预览已校验过文件清单。即使确认时网络名额已满，也不能为同一磁力再次找节点。
#[tokio::test(flavor = "multi_thread")]
async fn magnet_add_reuses_only_the_exact_preview() {
    let f = fixture().await;
    let (url, mut hits) = tracker(f._seeder.address()).await;
    // 用临时做种端完成真实磁力交换，避免把公开资源可用性当作验收条件。
    let expected = f.service.preview(&BtSource::Torrent(f.torrent.clone())).await.unwrap().info_hash;
    let hash: String = expected.iter().map(|b| format!("{b:02x}")).collect();
    let link = format!("magnet:?xt=urn:btih:{hash}&tr={url}");
    let source = BtSource::Magnet(link.clone());
    assert_eq!(f.service.preview(&source).await.unwrap().files.len(), 2);
    assert!(hits.try_recv().is_ok());

    // 用尽连接额度模拟失联，改变 Tracker 后不能沿用旧凭据或清单。
    let _busy = f.service.reserve_peers(256).unwrap();
    let changed = BtSource::Magnet(format!("{link}-changed"));
    assert_eq!(f.service.preview(&changed).await.err(), Some(Error::PeerCapacity));
    // 选错保存目录后允许修正重试，不能在文件尚未登记时消耗掉预览。
    let wrong_path = BtAdd {
        source: source.clone(),
        directory: f.downloads.join("missing"),
        ..request(&f, "wrong-directory", None)
    };
    assert_eq!(f.service.add(wrong_path).await.err(), Some(Error::Directory));
    let added = f.service.add(BtAdd {
        source,
        ..request(&f, "confirmed-preview", Some(vec![0]))
    }).await.unwrap();
    assert_eq!(added.1.info_hash, expected);
}

/// 回环 Tracker 只返回本机做种端，命中通知用于核对实际发现请求。
async fn tracker(peer: std::net::SocketAddr) -> (String, tokio::sync::mpsc::UnboundedReceiver<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut conn, _)) = listener.accept().await {
            let mut data = [0; 4096];
            if conn.read(&mut data).await.unwrap_or(0) == 0 {
                continue;
            }
            let body = [
                b"d8:intervali3600e5:peers6:".as_slice(),
                &[127, 0, 0, 1],
                &peer.port().to_be_bytes(),
                b"e",
            ]
            .concat();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = conn.write_all(response.as_bytes()).await;
            let _ = conn.write_all(&body).await;
            let _ = tx.send(());
        }
    });
    (format!("http://{address}/announce/synthetic-passkey"), rx)
}

#[tokio::test(flavor = "multi_thread")]
async fn magnet_trackers_survive_edit_and_restart_without_reannouncing_removed_url() {
    let f = fixture().await;
    let (first, mut first_hits) = tracker(f._seeder.address()).await;
    let (second, mut second_hits) = tracker(f._seeder.address()).await;
    let hash = f
        .service
        .preview(&BtSource::Torrent(f.torrent.clone()))
        .await
        .unwrap()
        .info_hash;
    let hash: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    let magnet = format!("magnet:?xt=urn:btih:{hash}&tr={first}");
    let (_, row) = f
        .service
        .add(BtAdd {
            source: BtSource::Magnet(magnet),
            ..request(&f, "tracker-first", None)
        })
        .await
        .unwrap();
    assert!(first_hits.try_recv().is_ok());
    let stored = row.torrent.clone().unwrap();
    assert!(!stored.windows(17).any(|w| w == b"synthetic-passkey"));
    assert!(row.magnet.is_none());
    let labels = f
        .service
        .tracker_labels(&row.id, row.generation)
        .await
        .unwrap();
    assert_eq!(
        labels,
        vec![opentdm_engine::bt::trackers::label(&first).unwrap()]
    );
    f.service
        .edit_trackers(&row.id, row.generation, vec![], vec![second.clone()])
        .await
        .unwrap();
    assert!(f
        .service
        .edit_trackers(&row.id, row.generation, vec![], vec![])
        .await
        .is_err());
    f.service.stop().await.unwrap();
    let root = f._temp.path().join("data-v2");
    f._store.close().unwrap();
    let store = MetadataStore::open(root).unwrap();
    let client = loopback_client(&f._temp.path().join("reopened")).await;
    let resumed = BtService::with_client(store.client(), f.downloads.clone(), client, vec![]);
    while first_hits.try_recv().is_ok() {}
    resumed.start(&row.id).await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), second_hits.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished(&resumed, &row.id).await.state, "completed");
    assert!(first_hits.try_recv().is_err());
    resumed.delete(&row.id).await.unwrap();
    assert!(store
        .client()
        .bt_tracker_urls(row.id)
        .unwrap()
        .resolve()
        .await
        .unwrap()
        .is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn media_bt_selected_piece_verified_before_and_after_download() {
    use crate::media::{Media, Session};
    let fixture = fixture_with(crate::media::wave(32_768)).await;
    let service = &fixture.service;
    let preview = service
        .preview(&BtSource::Torrent(fixture.torrent.clone()))
        .await
        .unwrap();
    let index = preview
        .files
        .iter()
        .position(|f| f.path == "a.bin")
        .unwrap();
    let (_, row) = service
        .add(request(&fixture, "media-bt", Some(vec![index])))
        .await
        .unwrap();
    let open = |generation, file| Media::torrent(service.clone(), row.id.clone(), generation, file);
    assert!(open(row.generation, 1 - index).await.is_err());
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap();
    let empty = Session::open(open(row.generation, index).await.unwrap())
        .await
        .unwrap();
    assert_eq!(
        http.get(empty.address()).send().await.unwrap().status(),
        503
    );
    empty.close().await;
    let running = service.start(&row.id).await.unwrap();
    let live = Session::open(open(running.generation, index).await.unwrap())
        .await
        .unwrap();
    let bytes = http
        .get(live.address())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), fixture.first.as_slice());
    live.close().await;
    let done = finished(service, &row.id).await;
    let published = Session::open(open(done.generation, index).await.unwrap())
        .await
        .unwrap();
    let range = || {
        http.get(published.address())
            .header("Range", "bytes=16383-16385")
    };
    assert_eq!(
        range()
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        &fixture.first[16383..16386]
    );
    std::fs::write(fixture.downloads.join("album/a.bin"), vec![0; 32768]).unwrap();
    assert_eq!(range().send().await.unwrap().status(), 503);
    published.close().await;
}

#[tokio::test]
async fn media_history_tracks_each_selected_torrent_file() {
    let fixture = fixture().await;
    let (_, row) = fixture
        .service
        .add(request(&fixture, "media-bt-history", None))
        .await
        .unwrap();
    let db = fixture._store.client();
    let bookmark = |index| db.bookmark(row.id.clone(), row.generation, Some(index));
    let first = bookmark(0).await.unwrap();
    let second = bookmark(1).await.unwrap();
    assert!(!first.same_file(&second));
    assert!(bookmark(2).await.is_err());
    first.save(1000).await.unwrap();
    second.save(2500).await.unwrap();
    let items = db.playback_history().await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!((items[0].index, items[0].position), (Some(1), 2500));
    assert_eq!(bookmark(0).await.unwrap().position, 1000);
    fixture.service.delete(&row.id).await.unwrap();
    assert!(first.save(3000).await.is_err());
    assert!(db.playback_history().await.unwrap().is_empty());
}

/// 失败状态的 BT 任务仍允许编辑 Tracker，避免因失效地址报错后无法修复。
#[tokio::test(flavor = "multi_thread")]
async fn failed_task_allows_editing_trackers() {
    let f = fixture().await;
    let (_, row) = f
        .service
        .add(request(&f, "failed-tracker", None))
        .await
        .unwrap();
    let failed = f
        ._store
        .client()
        .bt_transition(row.id.clone(), row.generation, "failed", Some("engine-start".into()))
        .unwrap()
        .resolve()
        .await
        .unwrap();
    assert_eq!(failed.state, "failed");
    assert!(f
        .service
        .tracker_labels(&failed.id, failed.generation)
        .await
        .unwrap()
        .is_empty());
    f.service
        .edit_trackers(
            &failed.id,
            failed.generation,
            vec![],
            vec!["https://tracker.example:8443/announce/token".into()],
        )
        .await
        .unwrap();
    let updated = f.service.row(&failed.id).await.unwrap();
    assert_eq!(updated.generation, failed.generation + 1);
    assert_eq!(
        f.service
            .tracker_labels(&updated.id, updated.generation)
            .await
            .unwrap(),
        vec!["https://tracker.example:8443".to_owned()]
    );
}

/// 同名目录冲突导致创建失败时直接撤销登记且不写删除回执，清理冲突后可复用同一提交键重试。
#[tokio::test(flavor = "multi_thread")]
async fn directory_conflict_abort_does_not_write_deletion_receipt() {
    let f = fixture().await;
    let occupied = f.downloads.join("album");
    std::fs::create_dir(&occupied).unwrap();
    assert_eq!(
        f.service
            .add(request(&f, "same-key-after-conflict", None))
            .await
            .err(),
        Some(Error::Directory)
    );
    std::fs::remove_dir(&occupied).unwrap();
    let (acceptance, row) = f
        .service
        .add(request(&f, "same-key-after-conflict", None))
        .await
        .unwrap();
    assert_eq!(acceptance, BtAcceptance::Accepted(row.id));
}

/// 保存退出时应立即取消正在等待对端的磁力元数据解析，不拖延退出。
#[tokio::test(flavor = "multi_thread")]
async fn stop_cancels_inflight_magnet_preview_immediately() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let f = fixture().await;
    // 用本机接受连接但不回包的监听端口模拟慢 Tracker，确保解析停在联网等待态。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = f.service.clone();
    let missing = BtSource::Magnet(format!(
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=http://{addr}/announce"
    ));
    let task = tokio::spawn(async move { service.preview(&missing).await });
    let mut reader = tokio::time::timeout(Duration::from_secs(3), async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("GET /announce?"));
        while line != "\r\n" {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        }
        reader
    })
    .await
    .expect("tracker did not receive the request");
    assert!(f.service.has_active_work());
    assert!(f.service.reserve_peers(256).is_err());
    tokio::time::timeout(Duration::from_secs(2), async {
        f.service.stop().await.unwrap();
        assert_eq!(task.await.unwrap().err(), Some(Error::Engine));
        assert!(!f.service.has_active_work());
        assert!(f.service.reserve_peers(256).is_ok());
        match reader.read(&mut [0; 1]).await {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            result => panic!("expected tracker disconnect, got {result:?}"),
        }
    })
    .await
    .expect("tracker connection remained open");
}

async fn fault_sql(f: &Fixture, sql: &'static str) {
    f._store
        .client()
        .enqueue(move |db, _| {
            db.execute_batch(sql)?;
            Ok(())
        })
        .unwrap()
        .resolve()
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_registration_stays_removing_until_rollback_commits() {
    let f = fixture().await;
    fault_sql(
        &f,
        "CREATE TEMP TRIGGER reject_bind BEFORE INSERT ON bt_ownership
        BEGIN SELECT RAISE(ABORT,'bind fault'); END;
        CREATE TEMP TRIGGER reject_abort BEFORE DELETE ON bt_tasks
        BEGIN SELECT RAISE(ABORT,'rollback fault'); END;",
    )
    .await;
    let add = || f.service.add(request(&f, "rollback", None));
    assert!(add().await.is_err());
    assert!(!f.downloads.join("album").exists());
    fault_sql(&f, "DROP TRIGGER reject_bind; DROP TRIGGER reject_abort;").await;
    f.service.recover().await.unwrap();
    let rows = f.service.rows().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "removing");
    assert!(f.service.start(&rows[0].id).await.is_err());
    assert!(add().await.is_err());
    f.service.delete(&rows[0].id).await.unwrap();
    assert!(matches!(add().await.unwrap().0, BtAcceptance::Accepted(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_stop_commits_the_verified_progress_after_detach() {
    let f = fixture().await;
    let client = loopback_client(&f._temp.path().join("no-peers")).await;
    let service = BtService::with_client(f._store.client(), f.downloads.clone(), client, vec![]);
    let (_, row) = service.add(request(&f, "retry-stop", None)).await.unwrap();
    std::fs::write(f.downloads.join("album/a.bin"), &f.first).unwrap();
    let running = service.start(&row.id).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while service.row(&row.id).await.unwrap().saved != 32_768 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("initial verification did not find the existing pieces");

    // 回退库内统计并拒绝所有后续进度写入，迫使退出重试依赖移出会话前的快照。
    fault_sql(
        &f,
        "UPDATE bt_tasks SET saved_bytes=0;
        CREATE TEMP TRIGGER reject_save BEFORE UPDATE OF saved_bytes ON bt_tasks
        BEGIN SELECT RAISE(ABORT,'save fault'); END;",
    )
    .await;
    assert!(service.stop().await.is_err());
    assert_eq!(service.live_count(), 0);
    assert!(service.has_active_work());
    let pending = service.row(&row.id).await.unwrap();
    assert_eq!(pending.state, "downloading");
    assert_eq!(pending.generation, running.generation);
    assert_eq!(pending.saved, 0);
    fault_sql(&f, "DROP TRIGGER reject_save;").await;
    service.stop().await.unwrap();
    let saved = service.row(&row.id).await.unwrap();
    assert_eq!(saved.state, "paused");
    assert_eq!(saved.saved, 32_768);
    assert_eq!(saved.generation, running.generation + 1);
    assert!(!service.has_active_work());
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_stop_preserves_failed_state_when_start_could_not_be_saved() {
    let f = fixture().await;
    let (_, row) = f
        .service
        .add(request(&f, "retry-failure", None))
        .await
        .unwrap();
    std::fs::remove_file(f.downloads.join("album/a.bin")).unwrap();
    fault_sql(
        &f,
        "CREATE TEMP TRIGGER reject_failure BEFORE UPDATE OF state ON bt_tasks
        WHEN NEW.state='failed' BEGIN SELECT RAISE(ABORT,'state fault'); END;",
    )
    .await;
    assert!(f.service.start(&row.id).await.is_err());
    assert!(f.service.stop().await.is_err());
    fault_sql(&f, "DROP TRIGGER reject_failure;").await;
    f.service.stop().await.unwrap();
    let saved = f.service.row(&row.id).await.unwrap();
    assert_eq!(saved.state, "failed");
    assert_eq!(saved.error.as_deref(), Some("engine-start"));
}

/// 模拟停机提交在返回 ResultUnknown 后实际已落库，验证残留的旧代次快照不会卡死暂停、重新下载监控或退出。
#[tokio::test(flavor = "multi_thread")]
async fn stale_pending_stop_does_not_block_pause_start_monitor_or_stop() {
    let f = fixture().await;
    let (_, row) = f
        .service
        .add(request(&f, "stale-pending", None))
        .await
        .unwrap();
    // 模拟上一轮下载（generation=0 或更早）已落库为 paused，但旧快照滞留在 pending_stops。
    let running = f.service.start(&row.id).await.unwrap();
    let paused = f.service.pause(&row.id).await.unwrap();
    assert_eq!(paused.state, "paused");
    f.service
        .inject_stale_pending_stop_for_test(&row.id, running.generation);
    assert!(f.service.has_active_work());

    // 再次暂停应自动清理过期快照并返回已暂停状态，而不是报 StaleGeneration。
    let still_paused = f.service.pause(&row.id).await.unwrap();
    assert_eq!(still_paused.state, "paused");
    assert!(!f.service.has_active_work());

    // 再次注入过期快照后直接重新 start，监控线程和后续 stop 均应正常工作并完成下载。
    f.service
        .inject_stale_pending_stop_for_test(&row.id, running.generation);
    f.service.start(&row.id).await.unwrap();
    let done = finished(&f.service, &row.id).await;
    assert_eq!(done.state, "completed");
    f.service.stop().await.unwrap();
    assert!(!f.service.has_active_work());
}

/// 长耗时操作持有 operations 锁期间，rows() 仍应立即返回而不阻塞列表刷新或关闭确认。
#[tokio::test(flavor = "multi_thread")]
async fn rows_does_not_block_while_operations_lock_is_held() {
    let f = fixture().await;
    let (_, row) = f
        .service
        .add(request(&f, "nonblocking-rows", None))
        .await
        .unwrap();
    let _held = f.service.hold_operations_for_test().await;
    let rows = tokio::time::timeout(Duration::from_secs(1), f.service.rows())
        .await
        .expect("rows() blocked on operations lock")
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, row.id);
}
