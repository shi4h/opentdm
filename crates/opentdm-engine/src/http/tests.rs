mod hf;
use super::limit::*;
use super::*;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Semaphore,
    task::{JoinHandle, JoinSet},
};

#[derive(Clone)]
struct Request {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    index: usize,
}
struct Reply {
    head: String,
    body: Vec<u8>,
    prefix: usize,
    gate: Option<Arc<Semaphore>>,
}
struct Server {
    url: String,
    requests: Arc<Mutex<Vec<Request>>>,
    worker: JoinHandle<()>,
}
impl Drop for Server {
    /// 回收本测试的监听器和 JoinSet 子连接；不碰其他进程、端口或公网服务。
    fn drop(&mut self) {
        self.worker.abort();
    }
}

/// 真实回环 TCP 服务可精确构造断流和畸形协议，不用客户端 mock 冒充 HTTP 字节验证。
async fn server(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/file", listener.local_addr().unwrap());
    let history = Arc::new(Mutex::new(Vec::new()));
    let requests = history.clone();
    let handler = Arc::new(handler);
    let sequence = Arc::new(AtomicUsize::new(0));
    let worker = tokio::spawn(async move {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (mut socket,_) = accepted.unwrap(); let handler = handler.clone(); let history = history.clone(); let sequence = sequence.clone();
                    clients.spawn(async move {
                        let mut bytes = Vec::new(); let mut part = [0;1024];
                        while !bytes.ends_with(b"\r\n\r\n") {
                            let length = socket.read(&mut part).await.unwrap(); if length == 0 { return; }
                            bytes.extend_from_slice(&part[..length]); assert!(bytes.len() <= 16384);
                        }
                        let text = String::from_utf8(bytes).unwrap(); let mut lines = text.split("\r\n"); let mut first = lines.next().unwrap().split_whitespace();
                        let request = Request { method: first.next().unwrap().into(), target: first.next().unwrap().into(), headers: lines.filter_map(|line| line.split_once(':')).map(|(key,value)| (key.to_ascii_lowercase(), value.trim().to_owned())).collect(), index: sequence.fetch_add(1, Ordering::SeqCst) };
                        history.lock().unwrap().push(request.clone());
                        let reply = handler(&request);
                        if socket.write_all(reply.head.as_bytes()).await.is_err() { return; }
                        let prefix = reply.prefix.min(reply.body.len());
                        if socket.write_all(&reply.body[..prefix]).await.is_err() { return; }
                        if let Some(gate) = reply.gate { let _permit = gate.acquire().await.unwrap(); }
                        let _ = socket.write_all(&reply.body[prefix..]).await; let _ = socket.shutdown().await;
                    });
                }
                _ = clients.join_next(), if !clients.is_empty() => {}
            }
        }
    });
    Server {
        url,
        requests,
        worker,
    }
}

/// 默认提供精确长度；故障测试显式覆盖长度或分块编码，响应都关闭连接以简化测试宿主。
fn reply(status: u16, headers: &[(&str, String)], body: &[u8]) -> Reply {
    let mut head = format!("HTTP/1.1 {status} Test\r\nConnection: close\r\n");
    if !headers.iter().any(|(name, _)| {
        name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding")
    }) {
        head += &format!("Content-Length: {}\r\n", body.len());
    }
    for (name, value) in headers {
        head += &format!("{name}: {value}\r\n");
    }
    head += "\r\n";
    Reply {
        head,
        body: body.to_vec(),
        prefix: body.len(),
        gate: None,
    }
}

/// 受控来源按请求返回精确 Range，测试数据始终在内存小数组中，不下载真实用户文件。
fn ranged(request: &Request, data: &[u8], etag: Option<&str>) -> Reply {
    let mut headers = Vec::new();
    if let Some(etag) = etag {
        headers.push(("ETag", etag.into()));
    }
    if let Some(range) = request.headers.get("range") {
        let (start, end) = range
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        let (start, end) = (
            start.parse::<usize>().unwrap(),
            end.parse::<usize>().unwrap(),
        );
        if data.is_empty() {
            headers.push(("Content-Range", "bytes */0".into()));
            return reply(416, &headers, b"");
        }
        headers.push((
            "Content-Range",
            format!("bytes {start}-{end}/{}", data.len()),
        ));
        reply(206, &headers, &data[start..=end])
    } else {
        reply(200, &headers, data)
    }
}

/// 协议短测缩短普通退避基数；次数和预算算法与生产相同，长等待单独使用暂停时钟。
fn engine() -> HttpEngine {
    let mut engine = HttpEngine::new(RequestLimiter::default()).unwrap();
    engine.retry_base = Duration::from_millis(1);
    engine
}

/// 消费端明确确认整响应重置，再按事件偏移覆写测试缓冲；这不是磁盘同步证明。
async fn collect(mut transfer: Transfer, size: usize) -> (Result<Vec<u8>>, RetrySnapshot) {
    let mut output = vec![0; size];
    let mut buffer = [0; 7];
    loop {
        match transfer.next(&mut buffer).await {
            Ok(StreamEvent::Restart { .. }) => {
                output.fill(0);
                transfer.acknowledge_restart().unwrap();
            }
            Ok(StreamEvent::Data { offset, length }) => {
                output[offset as usize..offset as usize + length].copy_from_slice(&buffer[..length])
            }
            Ok(StreamEvent::Complete) => return (Ok(output), transfer.retry_status()),
            Err(error) => return (Err(error), transfer.retry_status()),
        }
    }
}

/// 默认整文件区间只用于低层协议测试，产品通过 DownloadPlan 固定逻辑区间和本轮槽位。
fn whole(engine: &HttpEngine, source: Source, cancel: CancellationToken) -> Transfer {
    let size = source.size();
    engine
        .transfer(
            TransferRequest {
                source,
                range: ByteRange {
                    start: 0,
                    end: size,
                },
                received_prefix: 0,
            },
            cancel,
        )
        .unwrap()
}

/// 允许替换签名，资源路径、业务参数和强版本证据仍须一致。
#[tokio::test]
async fn renewal_requires_matching_resource_and_strong_validator() {
    let server = server(|request| {
        let etag = if request.target.contains("sig=weak") {
            Some("W/\"same\"")
        } else {
            Some("\"same\"")
        };
        ranged(request, b"sample", etag)
    })
    .await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let old = format!("{}?object=1&sig=old", server.url);
    let digest = engine.probe(&old, &cancel).await.unwrap().identity_digest();
    for (suffix, accepted) in [
        ("?object=1&sig=new", true),
        ("?object=2&sig=new", false),
        ("?object=1", false),
        ("?object=1&sig=one&sig=two", false),
        ("/other?object=1&sig=new", false),
        ("?object=1&sig=weak", false),
    ] {
        let candidate = engine
            .probe(&format!("{}{suffix}", server.url), &cancel)
            .await
            .unwrap();
        assert_eq!(candidate.verifies_previous(&old, &digest), accepted);
    }
}

/// 本地 GET 探测和 16 个初始逻辑区间的字节精确拼接，实际并发偏好不影响区间布局。
#[tokio::test]
async fn real_get_ranges_and_connection_preferences() {
    let data: Vec<u8> = (0..128).collect();
    let source_data = data.clone();
    let server = server(move |request| ranged(request, &source_data, Some("\"stable\""))).await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    assert!(source.can_resume());
    assert_eq!(source.ranges().len(), 16);
    for connections in [1, 8, 16, 32] {
        let plan = engine.plan(source.clone(), connections).unwrap();
        assert_eq!(plan.connections(), connections);
        assert_eq!(plan.ranges(), source.ranges());
        let mut workers = JoinSet::new();
        let mut actual = vec![0; data.len()];
        for index in 0..plan.ranges().len() {
            let plan = plan.clone();
            workers.spawn(async move {
                let range = plan.ranges()[index];
                let transfer = plan
                    .open_range(index, 0, CancellationToken::new())
                    .await
                    .unwrap();
                let (bytes, _) = collect(transfer, 128).await;
                (range, bytes.unwrap())
            });
        }
        while let Some(result) = workers.join_next().await {
            let (range, bytes) = result.unwrap();
            actual[range.start as usize..range.end as usize]
                .copy_from_slice(&bytes[range.start as usize..range.end as usize]);
        }
        assert_eq!(actual, data);
    }
    assert!(engine.plan(source.clone(), 0).is_err());
    assert!(engine.plan(source, 33).is_err());
    for request in server.requests.lock().unwrap().iter() {
        assert_eq!(request.method, "GET");
        assert_eq!(request.headers.get("accept-encoding").unwrap(), "identity");
    }
}

/// 各类非法响应在首个 Data 事件前被拒绝，不把错误偏移、版本或编码交给写入层。
#[tokio::test]
async fn protocol_changes_never_deliver_body() {
    for mode in [
        "range", "total", "length", "etag", "missing", "ignored", "gzip",
    ] {
        let server = server(move |request| {
            if request.index == 0 {
                return ranged(request, b"abcd", Some("\"v1\""));
            }
            match mode {
                "range" => reply(
                    206,
                    &[
                        ("Content-Range", "bytes 1-3/4".into()),
                        ("ETag", "\"v1\"".into()),
                    ],
                    b"bad",
                ),
                "total" => reply(
                    206,
                    &[
                        ("Content-Range", "bytes 0-3/5".into()),
                        ("ETag", "\"v1\"".into()),
                    ],
                    b"bad!",
                ),
                "length" => reply(
                    206,
                    &[
                        ("Content-Range", "bytes 0-3/4".into()),
                        ("Content-Length", "3".into()),
                        ("ETag", "\"v1\"".into()),
                    ],
                    b"bad",
                ),
                "etag" => ranged(request, b"xxxx", Some("\"v2\"")),
                "missing" => ranged(request, b"xxxx", None),
                "ignored" => reply(200, &[("ETag", "\"v1\"".into())], b"xxxx"),
                _ => reply(
                    206,
                    &[
                        ("Content-Range", "bytes 0-3/4".into()),
                        ("Content-Encoding", "gzip".into()),
                        ("ETag", "\"v1\"".into()),
                    ],
                    b"xxxx",
                ),
            }
        })
        .await;
        let engine = engine();
        let cancel = CancellationToken::new();
        let source = engine.probe(&server.url, &cancel).await.unwrap();
        let mut transfer = whole(&engine, source, cancel);
        let error = transfer.next(&mut [0; 4]).await.unwrap_err();
        assert!(matches!(
            error.failure,
            Failure::InvalidRange
                | Failure::InvalidLength
                | Failure::SourceChanged
                | Failure::Encoding
        ));
        assert_eq!(error.attempt, 1);
        assert_eq!(engine.transport.limiter.snapshot().active, 0);
    }
}

/// 每次断流仍产生新前缀时可以超过三次尝试，后续 Range 必须从已交付位置继续。
#[tokio::test]
async fn progressive_short_reads_resume_past_three_attempts() {
    let server = server(|request| {
        let mut response = ranged(request, b"abcdefghijkl", Some("\"stable\""));
        if request.index > 0 {
            response.body.truncate(2);
            response.prefix = response.body.len();
        }
        response
    })
    .await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    let (output, retry) = collect(whole(&engine, source, cancel), 12).await;
    assert_eq!(output.unwrap(), b"abcdefghijkl");
    assert_eq!(retry.attempts, 6);
    assert_eq!(retry.no_progress, 0);
    let requests = server.requests.lock().unwrap();
    for (index, request) in requests[1..].iter().enumerate() {
        assert_eq!(request.headers["range"], format!("bytes={}-11", index * 2));
        assert_eq!(request.headers["if-range"], "\"stable\"");
    }
}

/// 持续空正文断流在三次无进展后终止，绝不将零接收误认为已完成。
#[tokio::test]
async fn no_progress_stops_after_three_attempts() {
    let server = server(|request| {
        let mut response = ranged(request, b"abcd", Some("\"v1\""));
        if request.index > 0 {
            response.body.clear();
            response.prefix = 0;
        }
        response
    })
    .await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    let (result, status) = collect(whole(&engine, source, cancel), 4).await;
    assert_eq!(result.unwrap_err().failure, Failure::NoProgress);
    assert_eq!(status.attempts, 3);
    assert_eq!(server.requests.lock().unwrap().len(), 4);
}

/// 无校验器的第二响应内容变化时必须整段重置，不能把第一响应的旧前缀拼入新内容。
#[tokio::test]
async fn unversioned_retry_requires_reset_and_never_mixes() {
    let server = server(|request| {
        if request.index == 0 {
            return ranged(request, b"ABCDEF", None);
        }
        if request.index == 1 {
            return reply(200, &[("Content-Length", "6".into())], b"AB");
        }
        reply(200, &[], b"uvwxyz")
    })
    .await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    assert!(!source.can_resume());
    let mut transfer = whole(&engine, source, cancel);
    let mut buffer = [0; 6];
    assert_eq!(
        transfer.next(&mut buffer).await.unwrap(),
        StreamEvent::Restart { attempt: 1 }
    );
    assert_eq!(
        transfer.next(&mut buffer).await.unwrap_err().failure,
        Failure::RestartRequired
    );
    transfer.acknowledge_restart().unwrap();
    assert_eq!(
        transfer.next(&mut buffer).await.unwrap(),
        StreamEvent::Data {
            offset: 0,
            length: 2
        }
    );
    assert_eq!(&buffer[..2], b"AB");
    assert_eq!(
        transfer.next(&mut buffer).await.unwrap(),
        StreamEvent::Restart { attempt: 2 }
    );
    transfer.acknowledge_restart().unwrap();
    assert_eq!(
        transfer.next(&mut buffer).await.unwrap(),
        StreamEvent::Data {
            offset: 0,
            length: 6
        }
    );
    assert_eq!(&buffer, b"uvwxyz");
    assert_eq!(
        transfer.next(&mut buffer).await.unwrap(),
        StreamEvent::Complete
    );
    assert!(server.requests.lock().unwrap()[1..]
        .iter()
        .all(|request| !request.headers.contains_key("range")));
}

/// 重复读取相同无版本前缀不算持续进展，防止整响应重试永远无法达到停止条件。
#[tokio::test]
async fn repeated_unversioned_prefix_is_not_new_progress() {
    let server = server(|request| {
        if request.index == 0 {
            ranged(request, b"abcdef", None)
        } else {
            reply(200, &[("Content-Length", "6".into())], b"ab")
        }
    })
    .await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    let (result, status) = collect(whole(&engine, source, cancel), 6).await;
    assert_eq!(result.unwrap_err().failure, Failure::NoProgress);
    assert_eq!(status.attempts, 4);
}

/// 分块传输没有 Content-Length 时仍严格核对实际字节，过长正文不产生完成事件。
#[tokio::test]
async fn chunked_excess_and_probe_body_errors_are_rejected() {
    let server = server(|request| {
        if request.index == 0 {
            ranged(request, b"abcd", Some("\"v1\""))
        } else {
            reply(
                206,
                &[
                    ("Content-Range", "bytes 0-3/4".into()),
                    ("ETag", "\"v1\"".into()),
                    ("Transfer-Encoding", "chunked".into()),
                ],
                b"5\r\nabcde\r\n0\r\n\r\n",
            )
        }
    })
    .await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    assert_eq!(
        collect(whole(&engine, source, cancel), 4)
            .await
            .0
            .unwrap_err()
            .failure,
        Failure::ExcessBody
    );
    let bad = server_for_bad_probe().await;
    assert_eq!(
        engine
            .probe(&bad.url, &CancellationToken::new())
            .await
            .unwrap_err()
            .failure,
        Failure::ExcessBody
    );
}

/// 构造声明单字节范围但实际分块返回两字节的真实探测响应。
async fn server_for_bad_probe() -> Server {
    server(|_| {
        reply(
            206,
            &[
                ("Content-Range", "bytes 0-0/4".into()),
                ("Transfer-Encoding", "chunked".into()),
            ],
            b"2\r\nab\r\n0\r\n\r\n",
        )
    })
    .await
}

/// 空文件支持两种明确探测结果，未知长度完整源则拒绝，不能凭 EOF 猜测计划大小。
#[tokio::test]
async fn empty_sources_and_unknown_lengths() {
    for use_range in [true, false] {
        let server = server(move |request| {
            if use_range {
                ranged(request, b"", None)
            } else {
                reply(200, &[], b"")
            }
        })
        .await;
        let engine = engine();
        let cancel = CancellationToken::new();
        let source = engine.probe(&server.url, &cancel).await.unwrap();
        assert_eq!(source.size(), 0);
        assert!(source.ranges().is_empty());
        assert_eq!(
            collect(whole(&engine, source, cancel), 0).await.0.unwrap(),
            Vec::<u8>::new()
        );
    }
    let server = server(|_| {
        reply(
            200,
            &[("Transfer-Encoding", "chunked".into())],
            b"0\r\n\r\n",
        )
    })
    .await;
    assert_eq!(
        engine()
            .probe(&server.url, &CancellationToken::new())
            .await
            .unwrap_err()
            .failure,
        Failure::SizeUnknown
    );
}

/// Retry-After 秒数／日期采用固定时钟解析，超大合法值必须停止，不退化为快速重试。
#[test]
fn retry_after_and_strong_validator_rules() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert_eq!(
        retry::retry_after("120", now),
        Some(Duration::from_secs(120))
    );
    assert_eq!(
        retry::retry_after(&httpdate::fmt_http_date(now + Duration::from_secs(60)), now),
        Some(Duration::from_secs(60))
    );
    assert_eq!(
        retry::retry_after("99999999999999999999999999", now),
        Some(Duration::from_secs(u64::MAX))
    );
    assert_eq!(retry::retry_after("invalid", now), None);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("etag", "W/\"weak\"".parse().unwrap());
    headers.insert(
        "last-modified",
        httpdate::fmt_http_date(now).parse().unwrap(),
    );
    headers.insert(
        "date",
        httpdate::fmt_http_date(now + Duration::from_secs(59))
            .parse()
            .unwrap(),
    );
    assert!(protocol::validator(&headers).unwrap().is_none());
    headers.insert(
        "date",
        httpdate::fmt_http_date(now + Duration::from_secs(60))
            .parse()
            .unwrap(),
    );
    assert!(matches!(
        protocol::validator(&headers).unwrap(),
        Some(Validator::Modified(_))
    ));
    headers.insert("etag", "\"strong\"".parse().unwrap());
    assert!(matches!(
        protocol::validator(&headers).unwrap(),
        Some(Validator::Etag(_))
    ));
}

/// 暂停 Tokio 时钟核对 12 次、600 秒及日期等待，不让测试实际等待这些时长。
#[tokio::test(start_paused = true)]
async fn retry_budget_and_cancellable_wait_use_controlled_time() {
    let mut state = RetryState::new(0);
    let cancel = CancellationToken::new();
    state.attempts = 1;
    state
        .failed(
            Failure::HttpStatus(429),
            1,
            Some(Duration::from_secs(120)),
            Duration::from_millis(250),
        )
        .unwrap();
    let start = tokio::time::Instant::now();
    state.wait(&cancel).await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_secs(120));
    state.attempts = 2;
    assert_eq!(
        state
            .failed(
                Failure::HttpStatus(429),
                2,
                Some(Duration::from_secs(481)),
                Duration::ZERO
            )
            .unwrap_err()
            .failure,
        Failure::WaitBudget
    );
    let mut state = RetryState::new(0);
    for attempt in 1..=12 {
        state.attempts = attempt;
        let result = state.failed(Failure::ShortRead, attempt as u64, None, Duration::ZERO);
        if attempt == 12 {
            assert_eq!(result.unwrap_err().failure, Failure::AttemptsExhausted);
        } else {
            result.unwrap();
        }
    }
    let mut state = RetryState::new(0);
    state.next_wait = Duration::from_secs(600);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        trigger.cancel();
    });
    assert_eq!(
        state.wait(&cancel).await.unwrap_err().failure,
        Failure::Cancelled
    );
    assert_eq!(state.waited, Duration::from_secs(1));
}

/// 响应体尚未结束时始终占额度，取消与丢弃都会释放；控制探测仍可使用预留位置。
#[tokio::test]
async fn response_body_holds_permit_until_cancel_or_drop() {
    let gate = Arc::new(Semaphore::new(0));
    let body_gate = gate.clone();
    let server = server(move |request| {
        let mut response = ranged(request, b"abcd", Some("\"stable\""));
        if request.index > 0 {
            response.prefix = 1;
            response.gate = Some(body_gate.clone());
        }
        response
    })
    .await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    let mut stream = whole(&engine, source.clone(), cancel.clone());
    assert!(matches!(
        stream.next(&mut [0; 4]).await.unwrap(),
        StreamEvent::Data { length: 1, .. }
    ));
    assert_eq!(engine.transport.limiter.snapshot().active, 1);
    cancel.cancel();
    assert_eq!(
        stream.next(&mut [0; 4]).await.unwrap_err().failure,
        Failure::Cancelled
    );
    assert_eq!(engine.transport.limiter.snapshot().active, 0);
    let mut stream = whole(&engine, source, CancellationToken::new());
    stream.next(&mut [0; 4]).await.unwrap();
    drop(stream);
    assert_eq!(engine.transport.limiter.snapshot().active, 0);
}

/// 人工推进时钟期间不调用读取，不把消费端背压算成网络超时；再次读取才开始超时计时。
#[tokio::test]
async fn consumer_backpressure_does_not_trigger_body_timeout() {
    let gate = Arc::new(Semaphore::new(0));
    let response_gate = gate.clone();
    let server = server(move |request| {
        let mut response = ranged(request, b"abcd", Some("\"v1\""));
        if request.index > 0 {
            response.prefix = 1;
            response.gate = Some(response_gate.clone());
        }
        response
    })
    .await;
    let mut engine = engine();
    engine.transport.timeout = Duration::from_secs(1);
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    let mut stream = whole(&engine, source, cancel);
    stream.next(&mut [0; 4]).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::resume();
    gate.add_permits(1);
    assert!(matches!(
        stream.next(&mut [0; 4]).await.unwrap(),
        StreamEvent::Data {
            offset: 1,
            length: 3
        }
    ));
    assert_eq!(
        stream.next(&mut [0; 4]).await.unwrap(),
        StreamEvent::Complete
    );
}

/// 全局／主机／控制预留同时受限，饱和主机不抢占其他主机额度，等待与活动记录最终归零。
#[tokio::test]
async fn quotas_reserve_controls_and_skip_saturated_hosts() {
    let limit = RequestLimiter::default();
    let cancel = CancellationToken::new();
    let mut permits = Vec::new();
    for _ in 0..32 {
        permits.push(
            limit
                .acquire("HOST.".into(), RequestClass::Data, &cancel)
                .await
                .unwrap(),
        );
    }
    let blocked_limit = limit.clone();
    let blocked_cancel = cancel.clone();
    let blocked = tokio::spawn(async move {
        blocked_limit
            .acquire("host".into(), RequestClass::Data, &blocked_cancel)
            .await
    });
    tokio::task::yield_now().await;
    assert_eq!(limit.snapshot().waiting, 1);
    for _ in 0..4 {
        permits.push(
            limit
                .acquire("host".into(), RequestClass::Control, &cancel)
                .await
                .unwrap(),
        );
    }
    for _ in 0..28 {
        permits.push(
            limit
                .acquire("other".into(), RequestClass::Data, &cancel)
                .await
                .unwrap(),
        );
    }
    assert_eq!(limit.snapshot().active, 64);
    assert_eq!(limit.snapshot().data, 60);
    cancel.cancel();
    assert_eq!(
        blocked.await.unwrap().err().unwrap().failure,
        Failure::Cancelled
    );
    drop(permits);
    assert_eq!(
        limit.snapshot(),
        QuotaSnapshot {
            active: 0,
            data: 0,
            waiting: 0,
            hosts: 0
        }
    );
}

/// 等待队列满时明确拒绝，不因暂停／退出积累无界请求；丢弃等待 future 也会移除预约。
#[tokio::test]
async fn quota_waiters_are_bounded_and_drop_safe() {
    let limiter = RequestLimiter::default();
    let cancel = CancellationToken::new();
    let mut permits = Vec::new();
    for _ in 0..32 {
        permits.push(
            limiter
                .acquire("host".into(), RequestClass::Data, &cancel)
                .await
                .unwrap(),
        );
    }
    let mut workers = Vec::new();
    for _ in 0..MAX_WAITERS {
        let limit = limiter.clone();
        let token = cancel.clone();
        workers.push(tokio::spawn(async move {
            limit
                .acquire("host".into(), RequestClass::Data, &token)
                .await
        }));
    }
    while limiter.snapshot().waiting < MAX_WAITERS {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        limiter
            .acquire("host".into(), RequestClass::Data, &cancel)
            .await
            .err()
            .unwrap()
            .failure,
        Failure::QueueFull
    );
    for worker in workers {
        worker.abort();
        let _ = worker.await;
    }
    drop(permits);
    assert_eq!(limiter.snapshot().waiting, 0);
    assert_eq!(limiter.snapshot().active, 0);
}

/// 跳转逐跳使用实际主机额度，未向最终服务发送 Referer 或认证头；循环有上限且错误脱敏。
#[tokio::test]
async fn redirects_and_diagnostics_do_not_leak_secrets() {
    let destination = server(|request| ranged(request, b"ok", Some("\"v1\""))).await;
    let target = destination.url.clone();
    let origin = server(move |_| reply(302, &[("Location", target.clone())], b"")).await;
    let engine = engine();
    let source = engine
        .probe(
            &(origin.url.clone() + "?token=synthetic-secret"),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!format!("{source:?}").contains("secret"));
    assert!(destination
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|request| !request.headers.contains_key("referer")
            && !request.headers.contains_key("authorization")));
    let looping = server(|_| {
        reply(
            302,
            &[("Location", "/loop?token=hidden-signature".into())],
            b"",
        )
    })
    .await;
    let error = engine
        .probe(&looping.url, &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.failure, Failure::Redirect);
    assert!(!format!("{error:?} {error}").contains("hidden-signature"));
    assert!(engine
        .probe(
            "ftp://user:password@127.0.0.1/secret",
            &CancellationToken::new()
        )
        .await
        .is_err());
    assert_eq!(engine.transport.limiter.snapshot().active, 0);
    assert!(origin.requests.lock().unwrap()[0]
        .target
        .contains("synthetic-secret"));
}

/// 真实 429 的超预算等待立即停止；普通权限错误不进入网络重试，也不输出响应体秘密。
#[tokio::test]
async fn retry_after_over_budget_and_permissions_are_not_retried() {
    for status in [429, 403] {
        let server = server(move |_| {
            reply(
                status,
                &[("Retry-After", "601".into())],
                b"token=must-not-leak",
            )
        })
        .await;
        let error = engine()
            .probe(&server.url, &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(
            error.failure,
            if status == 429 {
                Failure::WaitBudget
            } else {
                Failure::HttpStatus(403)
            }
        );
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        assert!(!format!("{error:?}").contains("must-not-leak"));
    }
}

/// 真实断流连续有进展也不能超过十二次，测试将普通退避设为零以避免长时间等待。
#[tokio::test]
async fn real_transport_stops_at_twelve_progressive_attempts() {
    let server = server(|request| {
        let mut response = ranged(request, b"abcdefghijklmn", Some("\"stable\""));
        if request.index > 0 {
            response.body.truncate(1);
            response.prefix = 1;
        }
        response
    })
    .await;
    let mut engine = engine();
    engine.retry_base = Duration::ZERO;
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    let (result, status) = collect(whole(&engine, source, cancel), 14).await;
    assert_eq!(result.unwrap_err().failure, Failure::AttemptsExhausted);
    assert_eq!(status.attempts, 12);
    assert_eq!(server.requests.lock().unwrap().len(), 13);
}

/// 本轮槽位独立于逻辑区间；同一区间不可重复预约，取消等待后可重新预约而不泄漏槽位。
#[tokio::test]
async fn plan_slots_and_range_reservations_are_bounded() {
    let server = server(|request| ranged(request, &[0; 64], Some("\"v1\""))).await;
    let engine = engine();
    let source = engine
        .probe(&server.url, &CancellationToken::new())
        .await
        .unwrap();
    let plan = engine.plan(source, 1).unwrap();
    let first = plan
        .open_range(0, 0, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        plan.open_range(0, 0, CancellationToken::new())
            .await
            .err()
            .unwrap()
            .failure,
        Failure::RangeBusy
    );
    let pending_plan = plan.clone();
    let cancel = CancellationToken::new();
    let pending_cancel = cancel.clone();
    let pending = tokio::spawn(async move { pending_plan.open_range(1, 0, pending_cancel).await });
    tokio::task::yield_now().await;
    assert!(!pending.is_finished());
    cancel.cancel();
    assert_eq!(
        pending.await.unwrap().err().unwrap().failure,
        Failure::Cancelled
    );
    drop(first);
    drop(
        plan.open_range(1, 0, CancellationToken::new())
            .await
            .unwrap(),
    );
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

/// Basic 认证兼容 URL 输入，百分号编码正确解码；同源下载保留认证，跨端口跳转必须移除。
#[tokio::test]
async fn basic_credentials_stay_on_the_explicit_origin() {
    let authenticated = server(|request| {
        assert_eq!(
            request.headers.get("authorization").map(String::as_str),
            Some("Basic dXNlcjpwYXNz")
        );
        if request.target == "/file" {
            reply(302, &[("Location", "/download".into())], b"")
        } else {
            ranged(request, b"secret", Some("\"v1\""))
        }
    })
    .await;
    let engine = engine();
    let raw = authenticated
        .url
        .replacen("http://", "http://u%73er:p%61ss@", 1);
    let source = engine.probe(&raw, &CancellationToken::new()).await.unwrap();
    assert!(!format!("{source:?}").contains("pass"));
    assert_eq!(
        collect(whole(&engine, source, CancellationToken::new()), 6)
            .await
            .0
            .unwrap(),
        b"secret"
    );
    let destination = server(|request| {
        assert!(!request.headers.contains_key("authorization"));
        ranged(request, b"public", None)
    })
    .await;
    let destination_url = destination.url.clone();
    let redirect = server(move |_| reply(302, &[("Location", destination_url.clone())], b"")).await;
    let raw = redirect.url.replacen("http://", "http://user:pass@", 1);
    engine.probe(&raw, &CancellationToken::new()).await.unwrap();
    assert!(redirect.requests.lock().unwrap()[0]
        .headers
        .contains_key("authorization"));
    assert!(destination
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|request| !request.headers.contains_key("authorization")));
}

/// 退避诊断能在 next 等待中被观察，取消前没有提前请求，响应额度在等待期间已经归还。
#[tokio::test]
async fn live_retry_diagnostics_and_cancellation_release_resources() {
    let server = server(|request| {
        if request.index == 0 {
            ranged(request, b"abcd", Some("\"v1\""))
        } else {
            reply(429, &[("Retry-After", "120".into())], b"hidden")
        }
    })
    .await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    let mut transfer = whole(&engine, source, cancel.clone());
    let mut status = transfer.watch_retry();
    let worker = tokio::spawn(async move { transfer.next(&mut [0; 4]).await });
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if status.borrow().next_wait >= Duration::from_secs(120) {
                break;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(status.borrow().last_failure, Some(Failure::HttpStatus(429)));
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    assert_eq!(engine.transport.limiter.snapshot().active, 0);
    cancel.cancel();
    assert_eq!(
        worker.await.unwrap().unwrap_err().failure,
        Failure::Cancelled
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

/// 消费端正在等待整响应重置时取消，仍应结束并释放计划预约，而非永远要求确认重置。
#[tokio::test]
async fn cancellation_while_waiting_for_full_restart_releases_slot() {
    let server = server(|request| ranged(request, b"data", None)).await;
    let engine = engine();
    let cancel = CancellationToken::new();
    let source = engine.probe(&server.url, &cancel).await.unwrap();
    let plan = engine.plan(source, 32).unwrap();
    assert_eq!(plan.ranges().len(), 1);
    let mut transfer = plan.open_range(0, 0, cancel.clone()).await.unwrap();
    assert!(matches!(
        transfer.next(&mut [0; 4]).await.unwrap(),
        StreamEvent::Restart { .. }
    ));
    cancel.cancel();
    let error = transfer.next(&mut [0; 4]).await.unwrap_err();
    assert_eq!(error.failure, Failure::Cancelled);
    assert_eq!(error.range, Some(ByteRange { start: 0, end: 4 }));
    drop(
        plan.open_range(0, 0, CancellationToken::new())
            .await
            .unwrap(),
    );
}
