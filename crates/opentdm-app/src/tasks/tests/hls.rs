//! HLS 来源的应用层端到端：清单、密钥、分段全部来自本机回环服务，覆盖相对路径、重定向、AES-128、断线重试与转封装。
use super::*;
use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use std::{collections::HashMap, sync::Mutex};

const KEY: [u8; 16] = *b"0123456789abcdef";

#[derive(Default)]
struct Faults {
    redirects: HashMap<String, String>,
    cut_once: Mutex<Vec<String>>,
    hits: Mutex<HashMap<String, usize>>,
}

/// 按路径返回固定内容，支持单段 Range、302 重定向，并可对指定路径在首次响应中途断开。
async fn serve_hls(
    files: HashMap<String, Vec<u8>>,
    faults: Faults,
) -> (String, Arc<Faults>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let files = Arc::new(files);
    let faults = Arc::new(faults);
    let shared = faults.clone();
    let worker = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let files = files.clone();
            let faults = shared.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut part = [0u8; 1024];
                while !head.ends_with(b"\r\n\r\n") {
                    let count = socket.read(&mut part).await.unwrap_or(0);
                    if count == 0 {
                        return;
                    }
                    head.extend_from_slice(&part[..count]);
                }
                let text = String::from_utf8(head).unwrap();
                let path = text.split_whitespace().nth(1).unwrap().to_owned();
                *faults.hits.lock().unwrap().entry(path.clone()).or_default() += 1;
                if let Some(target) = faults.redirects.get(&path) {
                    let reply = format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = socket.write_all(reply.as_bytes()).await;
                    return;
                }
                let range = text.lines().find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("range: bytes=")
                        .map(str::to_owned)
                });
                let Some(body) = files.get(&path) else {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };
                let ranged = range.is_some();
                let (head, payload) = match range {
                    Some(range) => {
                        let (start, end) = range.trim().split_once('-').unwrap();
                        let start = start.parse::<usize>().unwrap();
                        let end = end.parse::<usize>().unwrap().min(body.len() - 1);
                        (
                            format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len(), end + 1 - start),
                            &body[start..=end],
                        )
                    }
                    None => (
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()),
                        &body[..],
                    ),
                };
                let cut = {
                    let mut pending = faults.cut_once.lock().unwrap();
                    match pending.iter().position(|item| item == &path) {
                        Some(index) if !ranged => {
                            pending.remove(index);
                            true
                        }
                        _ => false,
                    }
                };
                let _ = socket.write_all(head.as_bytes()).await;
                if cut {
                    let _ = socket.write_all(&payload[..payload.len() / 2]).await;
                    return;
                }
                let _ = socket.write_all(payload).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (base, faults, worker)
}

fn playlist(lines: &[&str], encrypted: Option<&str>) -> String {
    let mut text = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n");
    if let Some(uri) = encrypted {
        text += &format!("#EXT-X-KEY:METHOD=AES-128,URI=\"{uri}\"\n");
    }
    for line in lines {
        text += &format!("#EXTINF:4.0,\n{line}\n");
    }
    text + "#EXT-X-ENDLIST\n"
}

fn payload(length: usize, seed: usize) -> Vec<u8> {
    (0..length).map(|index| (index * 11 + seed) as u8).collect()
}

async fn run(client: &TaskClient, url: String, directory: &Path, key: &str) -> TaskView {
    let id = client
        .add(AddRequest {
            submission: key.into(),
            url,
            directory: directory.to_owned(),
            filename: Some(format!("{key}.bin")),
            connections: Some(4),
        })
        .await
        .unwrap()
        .id;
    wait_task(client, &id, |t| t.state == "completed" || t.error.is_some()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn relative_segments_and_redirects_download_in_order() {
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let parts: Vec<Vec<u8>> = [1000usize, 4096, 70000].iter().enumerate().map(|(i, n)| payload(*n, i)).collect();
    let mut files = HashMap::new();
    for (index, part) in parts.iter().enumerate() {
        files.insert(format!("/media/seg{index}.ts"), part.clone());
    }
    files.insert(
        "/media/index.m3u8".into(),
        playlist(&["seg0.ts", "./seg1.ts", "../media/seg2.ts"], None).into_bytes(),
    );
    let faults = Faults {
        redirects: HashMap::from([("/entry.m3u8".to_owned(), "/media/index.m3u8".to_owned())]),
        ..Faults::default()
    };
    let (base, _faults, worker) = serve_hls(files, faults).await;
    let done = run(&client, format!("{base}/entry.m3u8"), &directory, "rel").await;
    assert_eq!(done.state, "completed", "{:?}", done.error);
    let expected: Vec<u8> = parts.concat();
    assert_eq!(done.saved_bytes, expected.len() as u64);
    assert_eq!(fs::read(directory.join(&done.filename)).unwrap(), expected);
    assert_eq!(done.conversion, None);
    service.stop().await.unwrap();
    worker.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn aes_segments_decrypt_and_a_cut_connection_is_retried() {
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let sizes = [1000usize, 4096, 33, 70000];
    let mut files = HashMap::new();
    let mut whole = Vec::new();
    for (index, length) in sizes.iter().enumerate() {
        let plain = payload(*length, index);
        whole.extend_from_slice(&plain);
        let iv = (index as u128).to_be_bytes();
        let cipher = cbc::Encryptor::<aes::Aes128>::new(&KEY.into(), &iv.into())
            .encrypt_padded_vec_mut::<Pkcs7>(&plain);
        files.insert(format!("/seg{index}.ts"), cipher);
    }
    files.insert("/key.bin".into(), KEY.to_vec());
    files.insert(
        "/index.m3u8".into(),
        playlist(&["seg0.ts", "seg1.ts", "seg2.ts", "seg3.ts"], Some("key.bin")).into_bytes(),
    );
    let faults = Faults {
        cut_once: Mutex::new(vec!["/seg3.ts".to_owned()]),
        ..Faults::default()
    };
    let (base, faults, worker) = serve_hls(files, faults).await;
    let done = run(&client, format!("{base}/index.m3u8"), &directory, "aes").await;
    assert_eq!(done.state, "completed", "{:?}", done.error);
    assert_eq!(fs::read(directory.join(&done.filename)).unwrap(), whole);
    media::verify(&_store, &done, &whole).await;
    assert!(faults.cut_once.lock().unwrap().is_empty());
    let hits = faults.hits.lock().unwrap().get("/seg3.ts").copied().unwrap_or(0);
    assert!(hits >= 3, "被切断的分段只请求了 {hits} 次");
    service.stop().await.unwrap();
    worker.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn real_transport_stream_is_converted_after_completion() {
    let Ok(fixture) = std::env::var("OPENTDM_HLS_FIXTURE") else {
        return;
    };
    let fixture = PathBuf::from(fixture);
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut files = HashMap::new();
    let mut whole = Vec::new();
    for index in 0..3 {
        let data = fs::read(fixture.join(format!("seg{index}.ts"))).unwrap();
        whole.extend_from_slice(&data);
        files.insert(format!("/seg{index}.ts"), data);
    }
    files.insert(
        "/index.m3u8".into(),
        playlist(&["seg0.ts", "seg1.ts", "seg2.ts"], None).into_bytes(),
    );
    let (base, _faults, worker) = serve_hls(files, Faults::default()).await;
    let done = run(&client, format!("{base}/index.m3u8"), &directory, "video").await;
    assert_eq!(done.state, "completed", "{:?}", done.error);
    assert_eq!(fs::read(directory.join(&done.filename)).unwrap(), whole);
    media::verify(&_store, &done, &whole).await;
    let converted = wait_task(&client, &done.id, |t| t.conversion.is_some()).await;
    assert_eq!(converted.conversion, Some(Conversion::Converted));
    let stem = done.filename.rsplit_once('.').map_or(done.filename.as_str(), |(stem, _)| stem);
    let mp4 = fs::read(directory.join(format!("{stem}.mp4"))).unwrap();
    assert_eq!(&mp4[4..8], b"ftyp");
    service.stop().await.unwrap();
    worker.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn rotating_aes_keys_and_plain_segment_decrypt_in_order() {
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let key_a: [u8; 16] = *b"aaaaaaaaaaaaaaaa";
    let key_b: [u8; 16] = *b"bbbbbbbbbbbbbbbb";
    let explicit_iv: [u8; 16] = 0xaau128.to_be_bytes();
    let media_sequence = 10u128;

    let parts = [payload(1024, 1), payload(2048, 2), payload(3000, 3), payload(1500, 4)];
    let mut files = HashMap::new();
    files.insert("/key-a.bin".into(), key_a.to_vec());
    files.insert("/key-b.bin".into(), key_b.to_vec());
    files.insert(
        "/seg0.ts".into(),
        cbc::Encryptor::<aes::Aes128>::new(&key_a.into(), &explicit_iv.into())
            .encrypt_padded_vec_mut::<Pkcs7>(&parts[0]),
    );
    files.insert(
        "/seg1.ts".into(),
        cbc::Encryptor::<aes::Aes128>::new(&key_a.into(), &explicit_iv.into())
            .encrypt_padded_vec_mut::<Pkcs7>(&parts[1]),
    );
    let seq_iv = (media_sequence + 2).to_be_bytes();
    files.insert(
        "/seg2.ts".into(),
        cbc::Encryptor::<aes::Aes128>::new(&key_b.into(), &seq_iv.into())
            .encrypt_padded_vec_mut::<Pkcs7>(&parts[2]),
    );
    files.insert("/seg3.ts".into(), parts[3].clone());

    let manifest = concat!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:10\n",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key-a.bin\",IV=0x000000000000000000000000000000aa\n",
        "#EXTINF:4.0,\nseg0.ts\n",
        "#EXTINF:4.0,\nseg1.ts\n",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key-b.bin\"\n",
        "#EXTINF:4.0,\nseg2.ts\n",
        "#EXT-X-KEY:METHOD=NONE\n",
        "#EXTINF:4.0,\nseg3.ts\n",
        "#EXT-X-ENDLIST\n"
    );
    files.insert("/rotate.m3u8".into(), manifest.as_bytes().to_vec());

    let (base, _faults, worker) = serve_hls(files, Faults::default()).await;
    let done = run(&client, format!("{base}/rotate.m3u8"), &directory, "rotate").await;
    assert_eq!(done.state, "completed", "{:?}", done.error);
    let expected: Vec<u8> = parts.concat();
    assert_eq!(fs::read(directory.join(&done.filename)).unwrap(), expected);
    service.stop().await.unwrap();
    worker.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn fmp4_with_init_map_downloads_in_order_without_ts_conversion() {
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut init = vec![0u8; 512];
    init[4..8].copy_from_slice(b"ftyp");
    let seg0 = payload(2048, 21);
    let seg1 = payload(3072, 22);
    let mut files = HashMap::new();
    files.insert("/init.mp4".into(), init.clone());
    files.insert("/seg0.m4s".into(), seg0.clone());
    files.insert("/seg1.m4s".into(), seg1.clone());
    let manifest = concat!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n",
        "#EXT-X-MAP:URI=\"init.mp4\"\n",
        "#EXTINF:4.0,\nseg0.m4s\n",
        "#EXTINF:4.0,\nseg1.m4s\n",
        "#EXT-X-ENDLIST\n"
    );
    files.insert("/clip.m3u8".into(), manifest.as_bytes().to_vec());

    let (base, _faults, worker) = serve_hls(files, Faults::default()).await;
    let id = client
        .add(AddRequest {
            submission: "fmp4".into(),
            url: format!("{base}/clip.m3u8"),
            directory: directory.clone(),
            filename: None,
            connections: Some(4),
        })
        .await
        .unwrap()
        .id;
    let done = wait_task(&client, &id, |t| t.state == "completed" || t.error.is_some()).await;
    assert_eq!(done.state, "completed", "{:?}", done.error);
    assert_eq!(done.filename, "clip.mp4");
    assert_eq!(done.conversion, None);
    let expected: Vec<u8> = [init, seg0, seg1].concat();
    assert_eq!(fs::read(directory.join("clip.mp4")).unwrap(), expected);
    service.stop().await.unwrap();
    worker.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn corrupt_transport_stream_keeps_ts_and_marks_conversion_failed() {
    let temp = tempfile::tempdir().unwrap();
    let (_store, mut service, directory) = setup(temp.path());
    let client = service.client();
    let mut seg0 = vec![0u8; 188 * 4];
    let mut seg1 = vec![0u8; 188 * 4];
    for index in 0..4 {
        seg0[index * 188] = 0x47;
        seg1[index * 188] = 0x47;
    }
    let mut files = HashMap::new();
    files.insert("/seg0.ts".into(), seg0.clone());
    files.insert("/seg1.ts".into(), seg1.clone());
    files.insert(
        "/bad.m3u8".into(),
        playlist(&["seg0.ts", "seg1.ts"], None).into_bytes(),
    );

    let (base, _faults, worker) = serve_hls(files, Faults::default()).await;
    let id = client
        .add(AddRequest {
            submission: "bad-ts".into(),
            url: format!("{base}/bad.m3u8"),
            directory: directory.clone(),
            filename: Some("broken.ts".into()),
            connections: Some(2),
        })
        .await
        .unwrap()
        .id;
    let done = wait_task(&client, &id, |t| t.state == "completed" || t.error.is_some()).await;
    assert_eq!(done.state, "completed", "{:?}", done.error);
    let converted = wait_task(&client, &id, |t| t.conversion.is_some()).await;
    assert_eq!(converted.conversion, Some(Conversion::Failed));
    assert_eq!(fs::read(directory.join("broken.ts")).unwrap(), [seg0, seg1].concat());
    assert!(!directory.join("broken.mp4").exists());
    assert!(!directory.join(format!(".opentdm-{id}.mp4.partial")).exists());
    service.stop().await.unwrap();
    worker.abort();
}
