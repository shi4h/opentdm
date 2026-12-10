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
