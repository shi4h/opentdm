//! HLS 分段请求对服务端 `Retry-After` 的遵守及失败上报测试。
use super::*;
use crate::http::{CancellationToken, Failure, HttpEngine, Stage, StreamEvent};
use crate::transfer::RangedPlan;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 回环服务：完整分段请求首次返回 `status` 并携带 `Retry-After`，之后正常返回正文；记录每次完整请求时间。
async fn serve_failing_once(
    status: &'static str,
    retry_after: &'static str,
) -> (
    String,
    Arc<Mutex<Vec<Instant>>>,
    tokio::task::JoinHandle<()>,
) {
    let payload = vec![b'z'; 2048];
    let manifest =
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-ENDLIST\n#EXTINF:1,\n/seg0.ts\n".to_owned();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_hits = hits.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let manifest = manifest.clone();
            let payload = payload.clone();
            let hits = server_hits.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 512];
                while !req.ends_with(b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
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
                    .unwrap_or("/")
                    .to_owned();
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
                let first = {
                    let mut hits = hits.lock().unwrap();
                    hits.push(Instant::now());
                    hits.len() == 1
                };
                if first {
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nRetry-After: {retry_after}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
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
    (base, hits, server)
}

/// 建立带任务作用域的 HLS 单区间计划，便于读取请求池错误计数。
async fn scoped_plan(base: &str, task: &str) -> (HlsPlan, crate::http::limit::RequestLimiter) {
    let pool = crate::http::limit::RequestLimiter::default();
    let scoped = pool.scoped(task.into(), None, false, 1);
    let http = HttpEngine::new(scoped.clone()).unwrap();
    let source = Source::probe(
        &http,
        &format!("{base}/index.m3u8"),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    (source.plan(&http, 1, source.ranges()).unwrap(), scoped)
}

/// 500、502 等非 429/503 的可重试状态同样必须遵守 `Retry-After`，且实际失败要立即计入请求池错误。
#[tokio::test]
async fn hls_retry_after_is_honored_for_all_retryable_statuses_and_errors_are_reported() {
    for status in ["500 Internal Server Error", "502 Bad Gateway"] {
        let (base, hits, server) = serve_failing_once(status, "1").await;
        let (plan, scoped) = scoped_plan(&base, status).await;
        let mut stream = plan
            .open_range(0, 0, CancellationToken::new())
            .await
            .unwrap();
        let mut buf = [0u8; 4096];
        let mut total = 0usize;
        loop {
            match tokio::time::timeout(Duration::from_secs(5), stream.next(&mut buf))
                .await
                .expect("HLS 重试测试不应超时")
                .unwrap()
            {
                StreamEvent::Data { length, .. } => total += length,
                StreamEvent::Complete => break,
                StreamEvent::Restart { .. } => panic!("可续传 HLS 不应要求重启"),
            }
        }
        assert_eq!(total, 2048);
        let hits = hits.lock().unwrap().clone();
        assert_eq!(hits.len(), 2, "{status}：应仅重试一次");
        let gap = hits[1].duration_since(hits[0]);
        assert!(
            gap >= Duration::from_millis(950),
            "{status}：必须遵守 Retry-After: 1，实际间隔 {gap:?}"
        );
        assert_eq!(
            scoped.scoped_metrics().unwrap().error_events,
            1,
            "{status}：实际失败必须计入请求池错误"
        );
        server.abort();
    }
}

/// `Retry-After` 超过 R05 累计等待预算时必须立即停止，不得提前发起下一次请求。
#[tokio::test]
async fn hls_retry_after_over_wait_budget_stops_without_retrying() {
    let (base, hits, server) = serve_failing_once("500 Internal Server Error", "601").await;
    let (plan, scoped) = scoped_plan(&base, "hls-budget").await;
    let mut stream = plan
        .open_range(0, 0, CancellationToken::new())
        .await
        .unwrap();
    let mut buf = [0u8; 4096];
    let error = tokio::time::timeout(Duration::from_secs(5), stream.next(&mut buf))
        .await
        .expect("超出等待预算必须快速失败，不得陷入长等待")
        .unwrap_err();
    assert_eq!(error.stage, Stage::Retry);
    assert_eq!(error.failure, Failure::WaitBudget);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(hits.lock().unwrap().len(), 1, "超出等待预算后不得再次请求");
    assert_eq!(scoped.scoped_metrics().unwrap().error_events, 1);
    server.abort();
}

/// 同一逻辑区间跨分段切换时必须保留累计等待预算：前一段等待 1 秒后，
/// 下一段收到 `Retry-After: 600`（合计 601 秒 > 600 秒上限）必须立即按 `WaitBudget` 终止。
#[tokio::test]
async fn hls_cross_segment_preserves_cumulative_wait_budget() {
    let payload0 = vec![b'a'; 2048];
    let payload1 = vec![b'b'; 2048];
    let manifest = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-ENDLIST\n#EXTINF:1,\n/seg0.ts\n#EXTINF:1,\n/seg1.ts\n".to_owned();
    let seg0_hits = Arc::new(Mutex::new(0usize));
    let seg1_hits = Arc::new(Mutex::new(0usize));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let s0_hits = seg0_hits.clone();
    let s1_hits = seg1_hits.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let manifest = manifest.clone();
            let p0 = payload0.clone();
            let p1 = payload1.clone();
            let s0_hits = s0_hits.clone();
            let s1_hits = s1_hits.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 512];
                while !req.ends_with(b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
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
                    .unwrap_or("/")
                    .to_owned();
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
                let body: &[u8] = if path == "/seg0.ts" { &p0 } else { &p1 };
                if let Some((s, e)) = range_bounds {
                    let e = e.min(body.len());
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nETag: \"seg-v1\"\r\nContent-Range: bytes {s}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        e - 1,
                        body.len(),
                        e - s
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.write_all(&body[s..e]).await;
                    return;
                }
                if path == "/seg0.ts" {
                    let nth = {
                        let mut g = s0_hits.lock().unwrap();
                        *g += 1;
                        *g
                    };
                    if nth == 1 {
                        let _ = socket
                            .write_all(
                                b"HTTP/1.1 500 Internal Server Error\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        return;
                    }
                } else if path == "/seg1.ts" {
                    {
                        let mut g = s1_hits.lock().unwrap();
                        *g += 1;
                    }
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 500 Internal Server Error\r\nRetry-After: 600\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nETag: \"seg-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if socket.write_all(resp.as_bytes()).await.is_ok() {
                    let _ = socket.write_all(body).await;
                }
            });
        }
    });

    let pool = crate::http::limit::RequestLimiter::default();
    let scoped = pool.scoped("hls-cross-seg-wb".into(), None, false, 1);
    let http = HttpEngine::new(scoped).unwrap();
    let source = Source::probe(
        &http,
        &format!("{base}/index.m3u8"),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    // 强制将 seg0 与 seg1 合并为同一条逻辑区间。
    let layout = vec![crate::http::ByteRange {
        start: 0,
        end: source.size(),
    }];
    let plan = source.plan(&http, 1, layout).unwrap();
    let mut stream = plan
        .open_range(0, 0, CancellationToken::new())
        .await
        .unwrap();
    let mut buf = [0u8; 4096];
    let error = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match stream.next(&mut buf).await {
                Ok(StreamEvent::Data { .. }) => {}
                Ok(StreamEvent::Complete) => panic!("跨分段累计等待超限不应完成"),
                Ok(StreamEvent::Restart { .. }) => panic!("可续传 HLS 不应要求重启"),
                Err(error) => return error,
            }
        }
    })
    .await
    .expect("跨分段累计等待超限必须立即终止，不得等待 600 秒");
    assert_eq!(error.stage, Stage::Retry);
    assert_eq!(error.failure, Failure::WaitBudget);
    assert!(
        error.waited >= Duration::from_millis(950),
        "切换到 seg1 时必须保留 seg0 已消耗的等待时间，实际 {:?}",
        error.waited
    );
    assert_eq!(*seg0_hits.lock().unwrap(), 2);
    assert_eq!(*seg1_hits.lock().unwrap(), 1);
    server.abort();
}
