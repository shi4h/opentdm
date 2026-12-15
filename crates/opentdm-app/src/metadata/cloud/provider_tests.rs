//! 在请求组装完毕后回放控制面响应。每个测试的脚本限定在当前异步任务。
use super::*;
use serde_json::{json, Value};
use std::{cell::RefCell, collections::VecDeque, future::Future};

type Step = (&'static str, u16, Value);
type Handler = Box<dyn FnMut(reqwest::Request) -> reqwest::Response>;
tokio::task_local! {
    static SCRIPT: RefCell<VecDeque<Step>>;
    static HANDLER: RefCell<Handler>;
}
pub(super) fn active() -> bool {
    HANDLER.try_with(|_| ()).is_ok() || SCRIPT.try_with(|_| ()).is_ok()
}
pub(super) async fn with_handler<T>(handler: Handler, test: impl Future<Output = T>) -> T {
    HANDLER.scope(RefCell::new(handler), test).await
}
pub(super) fn respond(builder: reqwest::RequestBuilder) -> Outcome<reqwest::Response> {
    let request = builder.build().unwrap();
    if HANDLER.try_with(|_| ()).is_ok() {
        return Ok(HANDLER.with(|handler| handler.borrow_mut()(request)));
    }
    let (path, status, body) =
        SCRIPT.with(|script| script.borrow_mut().pop_front().expect("unexpected request"));
    assert_eq!(request.url().scheme(), "https");
    assert_eq!(request.url().path(), path);
    if request.url().host_str() == Some("pc-api.uc.cn") {
        assert_eq!(request.headers()["cookie"], "__pus=test");
        if path.ends_with("/v2/detail") {
            assert_eq!(request.method(), reqwest::Method::POST);
        }
    } else {
        if path != "/v2/share_link/get_share_token" {
            assert_eq!(request.headers()["authorization"], "Bearer test");
        } else {
            assert!(request.headers().get("authorization").is_none());
        }
        if path.ends_with("list_by_share") {
            assert_eq!(request.headers()["x-share-token"], "share");
        }
    }
    Ok(http::Response::builder()
        .status(status)
        .body(body.to_string())
        .unwrap()
        .into())
}

fn copy_intent() -> CopyIntent {
    CopyIntent {
        id: "copy".into(),
        account: "account".into(),
        directory: "OpenTDM-copy".into(),
        version: [1; 32],
        bytes: 8,
    }
}

#[tokio::test]
async fn missing_copy_receipts_require_review_on_all_providers() {
    let drives: Vec<Box<dyn Drive>> = vec![
        Box::new(quark::Quark::default()),
        Box::new(quark::Quark::uc()),
        Box::new(personal::Personal::new(Provider::Aliyun)),
        Box::new(personal::Personal::new(Provider::Xunlei)),
    ];
    // 仅有写入意图时，路径查询不足以确认原操作已终结。
    SCRIPT.scope(RefCell::default(), async {
        for drive in drives {
            assert!(matches!(
                drive.lookup(b"", &copy_intent(), None).await,
                Err(CloudError::Review)
            ));
        }
    }).await;
}

#[tokio::test]
async fn aliyun_uncertain_batch_never_trashes_parent() {
    let api = personal::Api {
        provider: Provider::Aliyun,
        session: personal::Session {
            access: "test".into(),
            drive: "1".into(),
            device: String::new(),
            expires_at: None,
        },
        http: personal::client().unwrap(),
    };
    let loc = Locator {
        share: "share".into(),
        code: String::new(),
        parent: "0".into(),
        fid: "file".into(),
    };
    for (status, body, error) in [
        (503, json!({}), CloudError::Retry),
        (200, json!({"responses":[{"id":"other","status":200}]}), CloudError::Review),
    ] {
        // 脚本只允许创建目录和发起复制，任何额外回收请求都会失败。
        let steps = VecDeque::from([
            ("/adrive/v1.0/openFile/create", 200, json!({"file_id":"parent"})),
            ("/adrive/v4/batch", status, body),
        ]);
        SCRIPT.scope(RefCell::new(steps), async {
            assert_eq!(api.ali_copy(&loc, "share", &copy_intent()).await, Err(error));
            SCRIPT.with(|s| assert!(s.borrow().is_empty()));
        }).await;
    }
}

#[tokio::test]
async fn cloud_listing_links_survive_selection_once_and_refresh() {
    for provider in [Provider::Uc, Provider::Aliyun, Provider::Xunlei] {
        let uc = provider == Provider::Uc;
        let ali = provider == Provider::Aliyun;
        let drive: Box<dyn Drive> = if uc {
            Box::new(quark::Quark::uc())
        } else {
            Box::new(personal::Personal::new(provider))
        };
        let token = if uc {
            json!({"__pus":"test"})
        } else {
            json!({"access":"test","refresh":"","device":"d","drive":"1"})
        }
        .to_string();
        let (domain, field, mut file) = match provider {
            Provider::Uc => (
                "drive.uc.cn",
                "download_url",
                json!({"file_id":"f","name":"item","file_type":1,"size":8,"md5":"a".repeat(32)}),
            ),
            Provider::Aliyun => (
                "www.aliyundrive.com",
                "download_url",
                json!({"file_id":"f","name":"item","type":"file","size":8,"content_hash":"a".repeat(40),"url":"https://example.invalid/preview"}),
            ),
            Provider::Xunlei => (
                "pan.xunlei.com",
                "web_content_link",
                json!({"id":"f","name":"item","kind":"drive#file","size":"8","hash":"a".repeat(32)}),
            ),
            _ => unreachable!(),
        };
        let root = locator::root(
            provider,
            &format!("分享 https://{domain}/s/abc 提取码：p123"),
            "",
        )
        .unwrap();
        assert_eq!(Locator::parse(provider, &root).unwrap().code, "p123");
        assert!(Locator::parse(Provider::Quark, &root).is_err());
        let mut steps = VecDeque::new();
        for n in 0..5 {
            file[field] = match n {
                0 => json!("https://example.invalid/first"),
                3 => json!("https://example.invalid/new"),
                _ => Value::Null,
            };
            if uc {
                steps.push_back((
                    "/1/clouddrive/share/sharepage/token",
                    if n == 4 { 403 } else { 200 },
                    json!({"status":200,"data":{"stoken":"share"}}),
                ));
                if n == 4 {
                    break;
                }
                steps.push_back((
                    "/1/clouddrive/share/sharepage/v2/detail",
                    200,
                    json!({"status":200,"data":{"list":[file]}}),
                ));
                if n == 1 {
                    steps.push_back((
                        "/1/clouddrive/member",
                        200,
                        json!({"status":200,"data":{"total_capacity":100,"use_capacity":20}}),
                    ));
                }
            } else if ali {
                steps.push_back((
                    "/v2/share_link/get_share_token",
                    if n == 4 { 403 } else { 200 },
                    json!({"share_token":"share"}),
                ));
                if n == 4 {
                    break;
                }
                steps.push_back((
                    "/adrive/v2/file/list_by_share",
                    200,
                    json!({"items":[file]}),
                ));
                if n == 1 {
                    steps.push_back((
                        "/adrive/v1.0/user/getSpaceInfo",
                        200,
                        json!({"personal_space_info":{"total_size":100,"used_size":20}}),
                    ));
                }
            } else {
                steps.push_back((
                    "/drive/v1/share",
                    if n == 4 { 403 } else { 200 },
                    json!({"pass_code_token":"share","files":[file]}),
                ));
                if n == 4 {
                    break;
                }
                if n == 1 {
                    steps.push_back((
                        "/drive/v1/about",
                        200,
                        json!({"quota":{"limit":100,"usage":20}}),
                    ));
                }
            }
        }
        SCRIPT
            .scope(RefCell::new(steps), async {
                let token = token.as_bytes();
                let item = drive.list(token, &root).await.unwrap().pop().unwrap();
                let serialized = serde_json::to_string(&item).unwrap();
                assert!(!serialized.contains("example.invalid") && !serialized.contains("p123"));
                let access = drive.access(token, &item.locator).await.unwrap();
                assert!(access.direct);
                assert_eq!(drive.free_space(token).await.unwrap(), 80);
                for expected in ["first", "new"] {
                    let link = drive
                        .link(token, &item.locator, &Route::Direct)
                        .await
                        .unwrap();
                    assert_eq!(link.url, format!("https://example.invalid/{expected}"));
                    assert_eq!(Some(link.version), item.version);
                    assert_eq!(link.size, 8);
                }
                assert!(matches!(
                    drive.access(token, &item.locator).await,
                    Err(CloudError::Permission)
                ));
                SCRIPT.with(|s| assert!(s.borrow().is_empty()));
            })
            .await;
    }
}

#[test]
fn cloud_hint_is_scoped_to_session_version_size_and_expiry() {
    let url = "https://example.invalid/original";
    for stamp in [json!(1), json!("2020-01-01T00:00:00Z"), json!("invalid")] {
        assert!(links::Signed::parse(url, &json!({"expiration":stamp})).is_none());
    }
    for bad in [
        "http://example.invalid/file",
        "https://example.invalid/file?Expires=1",
        "https://user@example.invalid/file",
    ] {
        assert!(links::Signed::parse(bad, &Value::Null).is_none());
    }
    let hints = links::Hints::default();
    let item = CloudItem {
        id: String::new(),
        path: vec![],
        bytes: 8,
        version: Some([1; 32]),
        folder: false,
        locator: "uc:f".into(),
    };
    hints.remember(b"one", &item, links::Signed::parse(url, &Value::Null));
    assert!(hints
        .lookup(b"two", "uc:f", item.version, 8, true)
        .is_none());
    assert!(hints
        .lookup(b"one", "uc:f", Some([2; 32]), 8, true)
        .is_none());
    assert!(hints
        .lookup(b"one", "uc:f", item.version, 9, true)
        .is_none());
    assert_eq!(
        hints
            .lookup(b"one", "uc:f", item.version, 8, true)
            .as_deref(),
        Some(url)
    );
    assert!(hints
        .lookup(b"one", "uc:f", item.version, 8, true)
        .is_none());
}
