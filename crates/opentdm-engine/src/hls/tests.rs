//! HLS 引擎层测试：本机 HTTP 服务提供清单、密钥与分段。
use super::*;
use crate::http::{limit::RequestLimiter, CancellationToken, HttpEngine, StreamEvent};
use crate::transfer::RangedPlan;
use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use std::{collections::HashMap, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const KEY: [u8; 16] = *b"0123456789abcdef";

fn bytes(length: usize, seed: usize) -> Vec<u8> {
    (0..length).map(|index| (index * 7 + seed) as u8).collect()
}

/// 回环服务按路径返回固定内容并支持单段 Range；只在本测试内存中提供数据。
async fn serve(files: HashMap<String, Vec<u8>>) -> (String, tokio::task::JoinHandle<()>) {
    serve_with_version(files, Arc::new(std::sync::atomic::AtomicU8::new(1))).await
}
async fn serve_with_version(
    files: HashMap<String, Vec<u8>>,
    version: Arc<std::sync::atomic::AtomicU8>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let files = Arc::new(files);
    let worker = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let files = files.clone();
            let version = version.load(std::sync::atomic::Ordering::Acquire);
            let etag = if version == 0 {
                String::new()
            } else {
                format!("ETag: \"{version}\"\r\n")
            };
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
                let (head, payload) = match range {
                    Some(range) => {
                        let (start, end) = range.split_once('-').unwrap();
                        let start = start.parse::<usize>().unwrap();
                        let end = end.trim().parse::<usize>().unwrap().min(body.len() - 1);
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\n{etag}Content-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len(),
                            end + 1 - start
                        );
                        (head, &body[start..=end])
                    }
                    None => (
                        format!(
                            "HTTP/1.1 200 OK\r\n{etag}Content-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        ),
                        &body[..],
                    ),
                };
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(payload).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (base, worker)
}

fn playlist(count: usize, encrypted: bool) -> String {
    let mut text = String::from(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n",
    );
    if encrypted {
        text += "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n";
    }
    for index in 0..count {
        text += &format!("#EXTINF:4.0,\nseg{index}.ts\n");
    }
    text += "#EXT-X-ENDLIST\n";
    text
}

/// 分段长度覆盖非块对齐、整块对齐（补满一块填充）与不足一块的情况；加密时 IV 取媒体序号。
fn fixture(encrypted: bool) -> (HashMap<String, Vec<u8>>, Vec<u8>) {
    let sizes = [1000usize, 4096, 33, 70000, 16, 5];
    let mut files = HashMap::new();
    let mut whole = Vec::new();
    for (index, length) in sizes.iter().enumerate() {
        let plain = bytes(*length, index);
        whole.extend_from_slice(&plain);
        let body = if encrypted {
            let iv = (index as u128).to_be_bytes();
            cbc::Encryptor::<aes::Aes128>::new(&KEY.into(), &iv.into())
                .encrypt_padded_vec_mut::<Pkcs7>(&plain)
        } else {
            plain
        };
        files.insert(format!("/seg{index}.ts"), body);
    }
    files.insert(
        "/index.m3u8".into(),
        playlist(sizes.len(), encrypted).into_bytes(),
    );
    if encrypted {
        files.insert("/key.bin".into(), KEY.to_vec());
    }
    (files, whole)
}

/// 逐区间顺序拉完整条字节轴，按交付的绝对位置写入，便于与明文逐字节对照。
async fn fetch_all(plan: &HlsPlan, size: usize) -> Vec<u8> {
    let mut whole = vec![0u8; size];
    let cancel = CancellationToken::new();
    for index in 0..plan.ranges().len() {
        let mut stream = plan.open_range(index, 0, cancel.clone()).await.unwrap();
        let mut buffer = vec![0u8; 3000];
        loop {
            match stream.next(&mut buffer).await.unwrap() {
                StreamEvent::Data { offset, length } => {
                    let offset = offset as usize;
                    whole[offset..offset + length].copy_from_slice(&buffer[..length]);
                }
                StreamEvent::Complete => break,
                StreamEvent::Restart { .. } => panic!("HLS 区间不应要求重启"),
            }
        }
    }
    whole
}

fn engine() -> HttpEngine {
    HttpEngine::new(RequestLimiter::default()).unwrap()
}

async fn probe(files: HashMap<String, Vec<u8>>) -> (Source, tokio::task::JoinHandle<()>) {
    let (base, worker) = serve(files).await;
    let source = Source::probe(
        &engine(),
        &format!("{base}/index.m3u8"),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    (source, worker)
}

#[tokio::test]
async fn clear_segments_concatenate_byte_for_byte() {
    let (files, whole) = fixture(false);
    let (source, worker) = probe(files).await;
    assert_eq!(source.size(), whole.len() as u64);
    assert_eq!(source.suggested_filename(), "index.ts");
    let plan = source.plan(&engine(), 4, source.ranges()).unwrap();
    assert_eq!(fetch_all(&plan, whole.len()).await, whole);
    worker.abort();
}

#[tokio::test]
async fn aes_segments_decrypt_with_exact_plain_sizes() {
    let (files, whole) = fixture(true);
    let (source, worker) = probe(files).await;
    assert_eq!(source.size(), whole.len() as u64);
    let plan = source.plan(&engine(), 4, source.ranges()).unwrap();
    assert_eq!(fetch_all(&plan, whole.len()).await, whole);
    worker.abort();
}

#[tokio::test]
async fn ranges_cover_the_axis_on_segment_boundaries() {
    let (files, whole) = fixture(false);
    let (source, worker) = probe(files).await;
    let ranges = source.ranges();
    assert!(ranges.len() <= 16 && !ranges.is_empty());
    assert_eq!(ranges[0].start, 0);
    assert_eq!(ranges.last().unwrap().end, whole.len() as u64);
    for pair in ranges.windows(2) {
        assert_eq!(pair[0].end, pair[1].start);
    }
    worker.abort();
}

#[tokio::test]
async fn resuming_mid_range_matches_an_uninterrupted_run() {
    let (files, whole) = fixture(true);
    let (source, worker) = probe(files).await;
    let plan = source.plan(&engine(), 2, source.ranges()).unwrap();
    let range = plan.ranges()[0];
    let prefix = (range.end - range.start) / 2 + 3;
    let mut stream = plan
        .open_range(0, prefix, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stream.position(), range.start + prefix);
    let mut collected = Vec::new();
    let mut buffer = vec![0u8; 1000];
    let mut first = None;
    loop {
        match stream.next(&mut buffer).await.unwrap() {
            StreamEvent::Data { offset, length } => {
                first.get_or_insert(offset);
                collected.extend_from_slice(&buffer[..length]);
            }
            StreamEvent::Complete => break,
            StreamEvent::Restart { .. } => panic!("不应重启"),
        }
    }
    assert_eq!(first, Some(range.start + prefix));
    assert_eq!(
        collected,
        whole[(range.start + prefix) as usize..range.end as usize]
    );
    worker.abort();
}

#[tokio::test]
async fn master_playlist_selects_the_highest_bandwidth() {
    let (mut files, whole) = fixture(false);
    let media = files.remove("/index.m3u8").unwrap();
    files.insert("/high/index.m3u8".into(), media.clone());
    for index in 0..6 {
        let body = files.remove(&format!("/seg{index}.ts")).unwrap();
        files.insert(format!("/high/seg{index}.ts"), body);
    }
    files.insert(
        "/index.m3u8".into(),
        b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100\nlow/index.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=900\nhigh/index.m3u8\n".to_vec(),
    );
    let (source, worker) = probe(files).await;
    assert_eq!(source.size(), whole.len() as u64);
    worker.abort();
}

#[tokio::test]
async fn ts_work_file_converts_to_mp4() {
    let Ok(dir) = std::env::var("OPENTDM_HLS_FIXTURE") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let mut whole = Vec::new();
    let mut spans = Vec::new();
    for index in 0..3 {
        let data = std::fs::read(dir.join(format!("seg{index}.ts"))).unwrap();
        spans.push((whole.len() as u64, data.len() as u64));
        whole.extend_from_slice(&data);
    }
    let media = dir.join("joined.ts");
    std::fs::write(&media, &whole).unwrap();
    let output = dir.join("out.mp4");
    convert::ts_to_mp4(&media, &output, &spans).await.unwrap();
    let head = std::fs::read(&output).unwrap();
    assert_eq!(&head[4..8], b"ftyp");
}

#[tokio::test]
async fn ts_work_file_converts_as_one_span() {
    let Ok(dir) = std::env::var("OPENTDM_HLS_FIXTURE") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let media = dir.join("joined.ts");
    let length = std::fs::metadata(&media).unwrap().len();
    let output = dir.join("single.mp4");
    convert::ts_to_mp4(&media, &output, &[(0, length)])
        .await
        .unwrap();
    assert_eq!(&std::fs::read(&output).unwrap()[4..8], b"ftyp");
}

#[tokio::test]
async fn hundreds_of_successful_segments_do_not_consume_retry_budget() {
    let mut files = HashMap::new();
    for index in 0..260 {
        files.insert(format!("/seg{index}.ts"), vec![index as u8]);
    }
    files.insert("/index.m3u8".into(), playlist(260, false).into_bytes());
    let (source, worker) = probe(files).await;
    let plan = source
        .plan(
            &engine(),
            1,
            vec![crate::http::ByteRange { start: 0, end: 260 }],
        )
        .unwrap();
    assert_eq!(
        fetch_all(&plan, 260).await,
        (0..260).map(|i| i as u8).collect::<Vec<_>>()
    );
    worker.abort();
}

#[tokio::test]
async fn changed_segment_validator_refuses_old_prefix_and_unversioned_playlist_restarts() {
    let (files, _) = fixture(false);
    let version = Arc::new(std::sync::atomic::AtomicU8::new(1));
    let (base, server) = serve_with_version(files, version.clone()).await;
    let url = format!("{base}/index.m3u8");
    let http = engine();
    let cancel = CancellationToken::new();
    let old = Source::probe(&http, &url, &cancel).await.unwrap();
    let plan = old.plan(&http, 2, old.ranges()).unwrap();
    version.store(2, std::sync::atomic::Ordering::Release);
    let mut stream = plan.open_range(0, 1, cancel.clone()).await.unwrap();
    assert_eq!(
        stream.next(&mut [0; 42]).await.unwrap_err().failure,
        crate::http::Failure::SourceChanged
    );
    let changed = Source::probe(&http, &url, &cancel).await.unwrap();
    assert_ne!(changed.identity_digest(), old.identity_digest());
    version.store(0, std::sync::atomic::Ordering::Release);
    let unversioned = Source::probe(&http, &url, &cancel).await.unwrap();
    let plan = unversioned.plan(&http, 2, unversioned.ranges()).unwrap();
    assert!(!plan.resumable());
    assert!(plan.open_range(0, 1, cancel.clone()).await.is_err());
    let mut stream = plan.open_range(0, 0, cancel).await.unwrap();
    assert!(matches!(
        stream.next(&mut [0; 42]).await.unwrap(),
        StreamEvent::Restart { .. }
    ));
    server.abort();
}

/// HLS 断点重拉分段跳过已保存前缀期间 `is_range_streaming` 保持 false，避免误触发慢连接重连；
/// 同时 `record_slow_reconnect()` 必须正确计入请求池诊断。
#[tokio::test]
async fn hls_prefix_skip_stays_non_streaming_and_records_slow_reconnect() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let payload = vec![b'h'; 4096];
    let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
    let arrived_tx = Arc::new(std::sync::Mutex::new(Some(arrived_tx)));
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let manifest =
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-ENDLIST\n#EXTINF:1,\n/seg0.ts\n".to_owned();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let manifest = manifest.clone();
            let payload = payload.clone();
            let arrived_tx = arrived_tx.clone();
            let mut release_rx = release_rx.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 512];
                while !req.ends_with(b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&req);
                let line = text.lines().next().unwrap_or("");
                let path = line.split_whitespace().nth(1).unwrap_or("/");
                let is_range = text
                    .lines()
                    .any(|line| line.to_ascii_lowercase().starts_with("range:"));
                if path == "/index.m3u8" {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nETag: \"hls-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        manifest.len(),
                        manifest
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nETag: \"seg-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    if socket.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    // 先发前 1024 字节（仍在 skip=2048 前缀内），剩余数据等放行后再发。
                    if socket.write_all(&payload[..1024]).await.is_err() {
                        return;
                    }
                    if !is_range {
                        if let Some(tx) = arrived_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        let _ = release_rx.wait_for(|ready| *ready).await;
                    }
                    let _ = socket.write_all(&payload[1024..]).await;
                }
            });
        }
    });

    let pool = crate::http::limit::RequestLimiter::default();
    let scoped = pool.scoped("hls-test".into(), None, false, 1);
    let http = HttpEngine::new(scoped).unwrap();
    let cancel = CancellationToken::new();
    let source = Source::probe(&http, &format!("{base}/index.m3u8"), &cancel)
        .await
        .unwrap();
    let plan = Arc::new(source.plan(&http, 2, source.ranges()).unwrap());
    plan.record_slow_reconnect();
    assert_eq!(plan.limiter_metrics().unwrap().slow_reconnects, 1);

    // 从已保存前缀 2048 开始恢复，前 1024 字节仍在跳过范围内，不应标记 streaming。
    let mut stream = plan.open_range(0, 2048, cancel.clone()).await.unwrap();
    let check_plan = plan.clone();
    let read_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        let event = stream.next(&mut buf).await;
        (event, stream)
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived_rx)
        .await
        .expect("服务端应已发出前 1024 字节前缀")
        .unwrap();
    assert!(
        !check_plan.is_range_streaming(0),
        "HLS 跳过已保存前缀期间不应置位 is_range_streaming"
    );
    let _ = release_tx.send(true);
    let (event, stream) = read_task.await.unwrap();
    assert!(matches!(
        event.unwrap(),
        StreamEvent::Data { offset: 2048, .. }
    ));
    assert!(check_plan.is_range_streaming(0));
    drop(stream);
    server.abort();
}

/// 加密 HLS 在前一段 EOF 交付最后一批解密缓冲后，请求下一分段并等待响应头期间，
/// `is_range_streaming` 必须保持 false，避免跨分段等待响应头时误触发慢连接重连。
#[tokio::test]
async fn encrypted_hls_cross_segment_handoff_stays_non_streaming_while_waiting_next_headers() {
    use aes::Aes128;
    use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let key = [0x42u8; 16];
    let encrypt = |plain: &[u8], seq: u128| -> Vec<u8> {
        let iv = seq.to_be_bytes();
        let mut buf = vec![0u8; plain.len() + 16];
        buf[..plain.len()].copy_from_slice(plain);
        cbc::Encryptor::<Aes128>::new((&key).into(), (&iv).into())
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
            .unwrap()
            .to_vec()
    };
    let plain0 = vec![b'A'; 50];
    let plain1 = vec![b'B'; 50];
    let cipher0 = encrypt(&plain0, 0);
    let cipher1 = encrypt(&plain1, 1);
    let manifest = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-ENDLIST\n#EXT-X-KEY:METHOD=AES-128,URI=\"/k.key\"\n#EXTINF:1,\n/seg0.ts\n#EXTINF:1,\n/seg1.ts\n".to_owned();

    let (seg1_arrived_tx, seg1_arrived_rx) = tokio::sync::oneshot::channel();
    let seg1_arrived_tx = Arc::new(std::sync::Mutex::new(Some(seg1_arrived_tx)));
    let (seg1_release_tx, seg1_release_rx) = tokio::sync::watch::channel(false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut first_seg1 = true;
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let manifest = manifest.clone();
            let cipher0 = cipher0.clone();
            let cipher1 = cipher1.clone();
            let arrived_tx = seg1_arrived_tx.clone();
            let mut release_rx = seg1_release_rx.clone();
            let mut req = Vec::new();
            let mut buf = [0u8; 512];
            while !req.ends_with(b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let text = String::from_utf8_lossy(&req);
            let path = text
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_owned();
            let range_bounds = text.lines().find_map(|line| {
                let value = line.to_ascii_lowercase();
                let value = value.strip_prefix("range: bytes=")?;
                let (s, e) = value.trim().split_once('-')?;
                Some((s.parse::<usize>().ok()?, e.parse::<usize>().ok()? + 1))
            });
            let hold = path == "/seg1.ts" && range_bounds.is_none() && first_seg1;
            if hold {
                first_seg1 = false;
            }
            tokio::spawn(async move {
                if hold {
                    if let Some(tx) = arrived_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let _ = release_rx.wait_for(|ready| *ready).await;
                }
                let body: &[u8] = match path.as_str() {
                    "/index.m3u8" => manifest.as_bytes(),
                    "/k.key" => &key,
                    "/seg0.ts" => &cipher0,
                    "/seg1.ts" => &cipher1,
                    _ => b"",
                };
                let (resp, slice) = if let Some((s, e)) = range_bounds {
                    let e = e.min(body.len());
                    (
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nETag: \"enc-v1\"\r\nContent-Range: bytes {s}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            e - 1,
                            body.len(),
                            e - s
                        ),
                        &body[s..e],
                    )
                } else {
                    (
                        format!(
                            "HTTP/1.1 200 OK\r\nETag: \"enc-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        ),
                        body,
                    )
                };
                if socket.write_all(resp.as_bytes()).await.is_err() {
                    return;
                }
                let _ = socket.write_all(slice).await;
            });
        }
    });

    let http = engine();
    let cancel = CancellationToken::new();
    let source = Source::probe(&http, &format!("{base}/index.m3u8"), &cancel)
        .await
        .unwrap();
    let layout = vec![crate::http::ByteRange {
        start: 0,
        end: (plain0.len() + plain1.len()) as u64,
    }];
    let plan = Arc::new(source.plan(&http, 1, layout).unwrap());
    let mut stream = plan.open_range(0, 0, cancel.clone()).await.unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 64];
    // 读完第 0 段全部 48 字节（含最后一块 Pkcs7 解密输出）。
    while out.len() < plain0.len() {
        match stream.next(&mut buf).await.unwrap() {
            StreamEvent::Data { length, .. } => out.extend_from_slice(&buf[..length]),
            other => panic!("意外事件：{other:?}"),
        }
    }
    assert_eq!(out, plain0);
    // 此时前一段已 EOF，不应仍残留 streaming == true。
    assert!(!plan.is_range_streaming(0));

    // 开始读取第 1 段（此时服务端卡住第 1 段响应头）：等待响应头期间必须保持 false。
    let check_plan = plan.clone();
    let next_task = tokio::spawn(async move {
        let mut buf = [0u8; 64];
        let event = stream.next(&mut buf).await.unwrap();
        (event, buf, stream)
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), seg1_arrived_rx)
        .await
        .expect("服务端应已收到第 1 分段请求")
        .unwrap();
    assert!(
        !check_plan.is_range_streaming(0),
        "加密 HLS 等待下一分段响应头期间不应标记为正在正文传输"
    );
    let _ = seg1_release_tx.send(true);
    let (event, mut buf, mut stream) = next_task.await.unwrap();
    if let StreamEvent::Data { length, .. } = event {
        out.extend_from_slice(&buf[..length]);
    }
    while out.len() < plain0.len() + plain1.len() {
        if let StreamEvent::Data { length, .. } = stream.next(&mut buf).await.unwrap() {
            out.extend_from_slice(&buf[..length]);
        }
    }
    assert_eq!(&out[plain0.len()..], &plain1[..]);
    server.abort();
}

/// HLS 主动慢重连必须准确计入每次分段请求，既不漏计尝试次数，也不得突破 R05 的 12 次上限。
#[tokio::test]
async fn hls_reconnect_counts_every_segment_request_and_enforces_attempt_cap() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let payload = vec![b'x'; 32 * 1024];
    let manifest =
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-ENDLIST\n#EXTINF:1,\n/seg0.ts\n".to_owned();
    let full_requests = Arc::new(AtomicUsize::new(0));
    let fail_on_second = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_requests = full_requests.clone();
    let server_fail = fail_on_second.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let manifest = manifest.clone();
            let payload = payload.clone();
            let requests = server_requests.clone();
            let fail_second = server_fail.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 512];
                while !req.ends_with(b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&req);
                let path = text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let range_bounds = text.lines().find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    let value = lower.strip_prefix("range: bytes=")?;
                    let (s, e) = value.trim().split_once('-')?;
                    Some((s.parse::<usize>().ok()?, e.parse::<usize>().ok()? + 1))
                });
                if path == "/index.m3u8" {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nETag: \"m-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        manifest.len(),
                        manifest
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    return;
                }
                if let Some((s, e)) = range_bounds {
                    let e = e.min(payload.len());
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nETag: \"seg-v1\"\r\nContent-Range: bytes {s}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        e - 1,
                        payload.len(),
                        e - s
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.write_all(&payload[s..e]).await;
                    return;
                }
                let nth = requests.fetch_add(1, Ordering::AcqRel) + 1;
                if fail_second.load(Ordering::Acquire) && nth == 2 {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nETag: \"seg-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                if socket.write_all(resp.as_bytes()).await.is_ok() {
                    let _ = socket.write_all(&payload).await;
                }
            });
        }
    });

    let http = engine();
    let cancel = CancellationToken::new();
    let source = Source::probe(&http, &format!("{base}/index.m3u8"), &cancel)
        .await
        .unwrap();

    // 场景一：读取前 4096 字节后主动重连，第二次完整请求返回 404，尝试次数必须记为 2。
    let plan = source.plan(&http, 1, source.ranges()).unwrap();
    let mut stream = plan.open_range(0, 0, cancel.clone()).await.unwrap();
    let mut read_bytes = 0usize;
    let mut buf = [0u8; 4096];
    while read_bytes < 4096 {
        let StreamEvent::Data { length, .. } =
            stream.next(&mut buf[..4096 - read_bytes]).await.unwrap()
        else {
            panic!("预期读取到分段正文");
        };
        read_bytes += length;
    }
    stream.reconnect().unwrap();
    let err = stream.next(&mut buf).await.unwrap_err();
    assert_eq!(full_requests.load(Ordering::Acquire), 2);
    assert_eq!(err.failure, crate::http::Failure::HttpStatus(404));
    assert_eq!(err.attempt, 2, "主动重连后的第二次分段请求必须计入尝试次数");

    // 场景二：持续有进展地主动重连，第 12 次尝试后必须触发 AttemptsExhausted，不得发出第 13 次请求。
    full_requests.store(0, Ordering::Release);
    fail_on_second.store(false, Ordering::Release);
    let plan = source.plan(&http, 1, source.ranges()).unwrap();
    let mut stream = plan.open_range(0, 0, cancel).await.unwrap();
    let mut chunk = [0u8; 1024];
    for step in 1..=crate::http::MAX_ATTEMPTS {
        let StreamEvent::Data { length, .. } = stream.next(&mut chunk).await.unwrap() else {
            panic!("第 {step} 次请求预期读取到分段数据");
        };
        assert!(length > 0);
        if step < crate::http::MAX_ATTEMPTS {
            stream.reconnect().unwrap();
        } else {
            let exhausted = stream.reconnect().unwrap_err();
            assert_eq!(exhausted.stage, crate::http::Stage::Retry);
            assert_eq!(exhausted.failure, crate::http::Failure::AttemptsExhausted);
            assert_eq!(exhausted.attempt, crate::http::MAX_ATTEMPTS);
        }
    }
    assert_eq!(
        full_requests.load(Ordering::Acquire),
        usize::from(crate::http::MAX_ATTEMPTS)
    );
    server.abort();
}

/// HLS 区间在可重试错误退避期间必须通过 `range_activity` 上报 `retrying` 与 `RetrySnapshot`。
#[tokio::test]
async fn hls_range_activity_reports_retrying_backoff() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let payload = vec![b'r'; 4096];
    let manifest =
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-ENDLIST\n#EXTINF:1,\n/seg0.ts\n".to_owned();
    let full_requests = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let reqs = full_requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let manifest = manifest.clone();
            let payload = payload.clone();
            let reqs = reqs.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 512];
                while !req.ends_with(b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&req);
                let path = text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let range_bounds = text.lines().find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    let value = lower.strip_prefix("range: bytes=")?;
                    let (s, e) = value.trim().split_once('-')?;
                    Some((s.parse::<usize>().ok()?, e.parse::<usize>().ok()? + 1))
                });
                if path == "/index.m3u8" {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nETag: \"m-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        manifest.len(),
                        manifest
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    return;
                }
                if let Some((s, e)) = range_bounds {
                    let e = e.min(payload.len());
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nETag: \"seg-v1\"\r\nContent-Range: bytes {s}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        e - 1,
                        payload.len(),
                        e - s
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.write_all(&payload[s..e]).await;
                    return;
                }
                if reqs.fetch_add(1, Ordering::AcqRel) == 0 {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nETag: \"seg-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                if socket.write_all(resp.as_bytes()).await.is_ok() {
                    let _ = socket.write_all(&payload).await;
                }
            });
        }
    });

    let http = engine();
    let cancel = CancellationToken::new();
    let source = Source::probe(&http, &format!("{base}/index.m3u8"), &cancel)
        .await
        .unwrap();
    let plan = Arc::new(source.plan(&http, 1, source.ranges()).unwrap());
    let mut stream = plan.open_range(0, 0, cancel).await.unwrap();
    let reader = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        let mut total = 0usize;
        loop {
            match stream.next(&mut buf).await.unwrap() {
                StreamEvent::Data { length, .. } => total += length,
                StreamEvent::Complete => return total,
                StreamEvent::Restart { .. } => panic!("可续传 HLS 不应要求重启"),
            }
        }
    });

    let mut observed = None;
    for _ in 0..40 {
        let activity = plan.range_activity();
        if let Some(("retrying", Some(snapshot))) = activity.first().copied() {
            observed = Some(snapshot);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    let snapshot = observed.expect("HLS 遇到 503 退避期间必须上报 retrying 与 RetrySnapshot");
    assert_eq!(snapshot.attempts, 1);
    assert_eq!(
        snapshot.last_failure,
        Some(crate::http::Failure::HttpStatus(503))
    );
    assert!(!snapshot.next_wait.is_zero());
    assert_eq!(reader.await.unwrap(), 4096);
    assert_eq!(full_requests.load(Ordering::Acquire), 2);
    server.abort();
}
