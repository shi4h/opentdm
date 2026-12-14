use super::*;
const LINK: &str = "https://huggingface.co/org/model/blob/refs%2Fpr%2F7/sub/a.bin";
const COMMIT: &str = "1234567890123456789012345678901234567890";
const OID: &str = "0123456789012345678901234567890123456789";

/// 复用真实 TCP 夹具，生产解析仍只接受官方链接，数据与元数据按不同端口通信。
fn hub_engine(hub: &Server, token: Option<&'static str>) -> HttpEngine {
    let port = reqwest::Url::parse(&hub.url).unwrap().port().unwrap();
    engine()
        .with_loopback_hub(port)
        .with_hf_tokens(Arc::new(move || {
            Box::pin(async move { Ok(token.map(str::to_owned)) })
        }))
}
/// 模型返回 Git 对象身份，文件长度为两字节，避免将终端 ETag 当成内容摘要。
fn metadata(oid: &str) -> Reply {
    let value = serde_json::json!({"sha":COMMIT,"siblings":[{"rfilename":"sub/a.bin","size":2,"blobId":oid}]});
    reply(200, &[], &serde_json::to_vec(&value).unwrap())
}
/// 拒绝可能在规范化中改变边界的输入；保留其他主机的普通协议入口。
#[test]
fn hf_raw_link_boundaries() {
    for value in [
        "/org/model/tree/main/a",
        "/datasets/m/blob/main/a",
        "/%73paces/m/blob/main/a",
        "/org/m/blob/main/../a",
        "/org/m/blob/main/%2e%2e/a",
        "/org/m/blob/main/a%2Fb",
        "/org/m/blob/main/a%ZZ",
        "/org/m/blob/main/a?token=private",
        "/org/m/blob/main/a?download=true&download=false",
        "/m/blob/main/a%00",
    ] {
        assert!(normalize_locator(&format!("https://huggingface.co{value}")).is_err());
    }
    for host in [
        "http://huggingface.co",
        "https://huggingface.co:443",
        "https://user@huggingface.co",
    ] {
        assert!(normalize_locator(&format!("{host}/model/resolve/main/a")).is_err());
    }
    assert!(normalize_locator(LINK).is_ok());
    assert!(normalize_locator("https://example.org/datasets/tree/model").is_ok());
}
/// 对每种状态使用真实响应，普通数据拒绝即停止；同源元数据跳转不能访问外域。
#[tokio::test]
async fn hf_permissions_and_metadata_redirect_are_bounded() {
    for (status, headers, token, expected) in [
        (401, vec![], None, Failure::TokenRequired),
        (401, vec![], Some("hf_fixture"), Failure::InvalidToken),
        (403, vec![], Some("hf_fixture"), Failure::Forbidden),
        (
            403,
            vec![("X-Error-Code", "GatedRepo".to_owned())],
            Some("hf_fixture"),
            Failure::GatedRepo,
        ),
        (404, vec![], None, Failure::HfNotFound),
        (
            302,
            vec![("Location", "http://127.0.0.1:1/secret-sign".to_owned())],
            Some("hf_fixture"),
            Failure::Redirect,
        ),
    ] {
        let hub = server(move |_| reply(status, &headers, b"private-error-body")).await;
        let err = hub_engine(&hub, token)
            .probe_submission(LINK, &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(err.failure, expected);
        assert!(!format!("{err:?}").contains("private"));
        assert_eq!(hub.requests.lock().unwrap().len(), 1);
    }
}
/// 并发区间触发同代过期，门闩让两个旧地址都返回后再完成唯一的固定提交校验。
#[tokio::test]
async fn hf_shared_refresh_and_cancellation() {
    for cancel_refresh in [false, true] {
        let gate = Arc::new(Semaphore::new(0));
        let data = server(|r| {
            if r.target.contains("Expires=1&") {
                reply(403, &[], b"private")
            } else {
                ranged(r, b"ab", Some("\"terminal\""))
            }
        })
        .await;
        let cdn = data.url.clone();
        let hold = gate.clone();
        let hub = server(move |r| {
            if r.target.starts_with("/api/") {
                let mut res = metadata(OID);
                if r.target.contains(COMMIT) {
                    res.prefix = 0;
                    res.gate = Some(hold.clone());
                }
                return res;
            }
            let expired =
                r.headers.contains_key("if-range") && !r.target.contains("opentdm_refresh=");
            let query = if expired {
                "Expires=1&sign=private"
            } else {
                "sign=private"
            };
            reply(
                302,
                &[
                    ("Location", format!("{cdn}?{query}")),
                    ("X-Repo-Commit", COMMIT.into()),
                ],
                b"",
            )
        })
        .await;
        let http = hub_engine(&hub, Some("hf_fixture"));
        let cancel = CancellationToken::new();
        let source = http.probe_submission(LINK, &cancel).await.unwrap();
        assert_eq!(source.suggested_filename(), "a.bin");
        assert!(!source.hf_locator().unwrap().contains("private"));
        let mut jobs = JoinSet::new();
        for start in 0..2 {
            let transfer = http
                .transfer(
                    TransferRequest {
                        source: source.clone(),
                        range: ByteRange {
                            start,
                            end: start + 1,
                        },
                        received_prefix: 0,
                    },
                    cancel.clone(),
                )
                .unwrap();
            jobs.spawn(async move { (start, collect(transfer, 2).await.0) });
        }
        // 等真实过期和刷新请求均已到达，验证取消能打断读取者与锁等待者。
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if data.requests.lock().unwrap().len() >= 3
                    && hub
                        .requests
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|r| r.target.starts_with("/api/") && r.target.contains(COMMIT))
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let during = http.transport.limiter.snapshot();
        assert!(during.active > 0);
        if cancel_refresh {
            cancel.cancel();
        } else {
            gate.add_permits(1);
        }
        while let Some(job) = jobs.join_next().await {
            let (offset, result) = job.unwrap();
            if cancel_refresh {
                assert_eq!(result.unwrap_err().failure, Failure::Cancelled);
            } else {
                assert_eq!(result.unwrap()[offset as usize], b"ab"[offset as usize]);
            }
        }
        let requests = hub.requests.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.target.starts_with("/api/"))
                .count(),
            2
        );
        assert!(requests.iter().any(|r| r.target.contains("refs%2Fpr%2F7")));
        assert!(requests.iter().all(|r| r
            .headers
            .get("authorization")
            .is_some_and(|v| v == "Bearer hf_fixture")));
        assert!(data
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| !r.headers.contains_key("authorization")));
        assert_eq!(http.transport.limiter.snapshot().active, 0);
    }
}
/// 已保存任务只查提交；同长不同 OID、来源头冲突与无过期证据的拒绝都停止。
#[tokio::test]
async fn hf_restore_and_origin_evidence() {
    let cdn = server(|_| reply(403, &[], b"private")).await;
    let target = cdn.url.clone();
    let mode = Arc::new(AtomicUsize::new(0));
    let state = mode.clone();
    let hub = server(move |r| {
        if r.target.starts_with("/api/") {
            return metadata(if state.load(Ordering::SeqCst) == 1 {
                COMMIT
            } else {
                OID
            });
        }
        match state.load(Ordering::SeqCst) {
            2 => reply(
                302,
                &[("Location", target.clone()), ("X-Linked-Size", "4".into())],
                b"",
            ),
            3 => reply(302, &[("Location", target.clone())], b""),
            _ => ranged(r, b"ab", Some("\"terminal\"")),
        }
    })
    .await;
    let engine = hub_engine(&hub, None);
    let cancel = CancellationToken::new();
    let locator = engine
        .probe_submission(LINK, &cancel)
        .await
        .unwrap()
        .hf_locator()
        .unwrap();
    // 固定来源重新探测后，原断点只读后缀，入口不再解析可变分支。
    let restored = engine.probe_registered(&locator, &cancel).await.unwrap();
    let mut transfer = engine
        .transfer(
            TransferRequest {
                source: restored,
                range: ByteRange { start: 0, end: 2 },
                received_prefix: 1,
            },
            cancel.clone(),
        )
        .unwrap();
    let mut byte = [0];
    assert!(matches!(
        transfer.next(&mut byte).await.unwrap(),
        StreamEvent::Data {
            offset: 1,
            length: 1
        }
    ));
    assert_eq!(byte, [b'b']);
    assert!(matches!(
        transfer.next(&mut byte).await.unwrap(),
        StreamEvent::Complete
    ));
    for (mode_value, expected) in [
        (1, Failure::SourceChanged),
        (2, Failure::SourceChanged),
        (3, Failure::DataDenied),
    ] {
        mode.store(mode_value, Ordering::SeqCst);
        assert_eq!(
            engine
                .probe_registered(&locator, &cancel)
                .await
                .unwrap_err()
                .failure,
            expected
        );
    }
    assert_eq!(cdn.requests.lock().unwrap().len(), 1);
    assert_eq!(
        hub.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.target.starts_with("/api/") && !r.target.contains(COMMIT))
            .count(),
        1
    );
}

/// 普通 HTTP 探测实际占满同主机额度时，HF 元数据进入同一队列，取消后立即退出等待。
#[tokio::test]
async fn hf_and_plain_http_share_waiters() {
    let gate = Arc::new(Semaphore::new(0));
    let hold = gate.clone();
    let plain = server(move |r| {
        let mut res = ranged(r, b"ab", Some("\"v\""));
        res.prefix = 0;
        res.gate = Some(hold.clone());
        res
    })
    .await;
    let hub = server(|_| metadata(OID)).await;
    let http = hub_engine(&hub, None);
    let cancel = CancellationToken::new();
    let mut jobs = JoinSet::new();
    for _ in 0..HOST_LIMIT {
        let engine = http.clone();
        let url = plain.url.clone();
        let cancel = cancel.clone();
        jobs.spawn(async move { engine.probe(&url, &cancel).await });
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while plain.requests.lock().unwrap().len() < HOST_LIMIT {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let hf_cancel = CancellationToken::new();
    let engine = http.clone();
    let signal = hf_cancel.clone();
    let hf = tokio::spawn(async move { engine.probe_submission(LINK, &signal).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while http.transport.limiter.snapshot().waiting == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(http.transport.limiter.snapshot().active, HOST_LIMIT);
    assert!(hub.requests.lock().unwrap().is_empty());
    hf_cancel.cancel();
    assert_eq!(hf.await.unwrap().unwrap_err().failure, Failure::Cancelled);
    cancel.cancel();
    while let Some(job) = jobs.join_next().await {
        assert_eq!(job.unwrap().unwrap_err().failure, Failure::Cancelled);
    }
    assert_eq!(http.transport.limiter.snapshot().active, 0);
    assert_eq!(http.transport.limiter.snapshot().waiting, 0);
}
/// 即使每次发回的签名都过期，每个区间也只重发一次，同一轮总计最多重新核验三次。
#[tokio::test]
async fn hf_refresh_budget_is_shared_across_ranges() {
    let cdn = server(|r| {
        if r.headers.contains_key("if-range") {
            reply(403, &[], b"")
        } else {
            ranged(r, b"ab", Some("\"v\""))
        }
    })
    .await;
    let url = cdn.url.clone();
    let hub = server(move |r| {
        if r.target.starts_with("/api/") {
            metadata(OID)
        } else {
            reply(302, &[("Location", format!("{url}?Expires=1"))], b"")
        }
    })
    .await;
    let engine = hub_engine(&hub, None);
    let signal = CancellationToken::new();
    let source = engine.probe_submission(LINK, &signal).await.unwrap();
    for _ in 0..4 {
        let (result, _) = collect(whole(&engine, source.clone(), signal.clone()), 2).await;
        assert_eq!(result.unwrap_err().failure, Failure::AddressExpired);
    }
    assert_eq!(
        hub.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.target.starts_with("/api/"))
            .count(),
        4
    );
    assert_eq!(cdn.requests.lock().unwrap().len(), 8);
}
