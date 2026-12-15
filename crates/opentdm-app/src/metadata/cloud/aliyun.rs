//! 阿里云盘公开客户端扫码授权。PKCE verifier 与授权码仅存于当前进程。
use super::{personal::*, *};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use serde_json::{json, Value};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(super) const WEB: &str = "https://www.alipan.com/";
const OPEN: &str = "https://openapi.alipan.com";
const SHARE: &str = "https://api.alipan.com";
const QR_LIFETIME: Duration = Duration::from_secs(180);
const MAX_QR_BYTES: usize = 128 * 1024;

#[derive(Default)]
pub(super) struct Aliyun {
    client_id: Option<String>,
    pending: Mutex<Option<Pending>>,
}
struct Pending {
    id: String,
    sid: String,
    verifier: String,
    started: Instant,
}
impl Aliyun {
    pub fn desktop() -> Self {
        let app_id = option_env!("OPENTDM_ALIPAN_CLIENT_ID");
        #[cfg(debug_assertions)]
        let local_id = std::env::var("OPENTDM_ALIPAN_CLIENT_ID").ok();
        #[cfg(debug_assertions)]
        let app_id = local_id.as_deref().or(app_id);
        Self {
            client_id: app_id
                .map(str::trim)
                .filter(|id| valid_id(id))
                .map(str::to_owned),
            ..Self::default()
        }
    }

    pub fn configured(&self) -> bool {
        self.client_id.is_some()
    }
}

fn verifier() -> String {
    // 两个由系统随机源生成的 UUIDv4 提供 244 个随机位。
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    let mut random = [0; 32];
    random[..16].copy_from_slice(first.as_bytes());
    random[16..].copy_from_slice(second.as_bytes());
    URL_SAFE_NO_PAD.encode(random)
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn qr_image(http: &reqwest::Client, sid: &str) -> Outcome<String> {
    // 文档提供按 sid 获取原始 JPEG 的接口。固定使用官方 API 域名。
    let mut response = super::send_request(http.get(format!("{OPEN}/oauth/qrcode/{sid}"))).await?;
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    if !response.status().is_success()
        || !mime
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("image/jpeg"))
    {
        return Err(CloudError::Retry);
    }
    let mut image = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| CloudError::Retry)? {
        if image.len() + chunk.len() > MAX_QR_BYTES {
            return Err(CloudError::Retry);
        }
        image.extend_from_slice(&chunk);
    }
    if !image.starts_with(&[0xff, 0xd8, 0xff]) || !image.ends_with(&[0xff, 0xd9]) {
        return Err(CloudError::Retry);
    }
    Ok(STANDARD.encode(image))
}
async fn exchange(http: &reqwest::Client, id: &str, code: &str, verifier: &str) -> Outcome<Login> {
    let body = json!({
        "client_id": id,
        "grant_type": "authorization_code",
        "code": code,
        "code_verifier": verifier,
    });
    let token = send(http.post(format!("{OPEN}/oauth/access_token")), Some(body)).await?;
    let access = text(&token["access_token"])?;
    let expires_in = number(&token["expires_in"])
        .filter(|&secs| secs > 0)
        .ok_or(CloudError::Retry)?;
    let expires_at = unix_seconds()
        .ok_or(CloudError::Retry)?
        .checked_add(expires_in)
        .ok_or(CloudError::Retry)?;
    let info = send(
        http.post(format!("{OPEN}/adrive/v1.0/user/getDriveInfo"))
            .bearer_auth(&access),
        Some(json!({})),
    )
    .await?;
    let session = Session {
        access,
        drive: text(&info["default_drive_id"])?,
        device: String::new(),
        expires_at: Some(expires_at),
    };
    session.login(
        text(&info["user_id"])?,
        text(&info["name"])
            .or_else(|_| text(&info["nick_name"]))
            .unwrap_or_else(|_| "阿里云盘用户".into()),
    )
}
pub(super) fn unix_seconds() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}
impl CloudService {
    pub async fn aliyun_login(&self, challenge: Option<String>) -> Outcome<Value> {
        let drive = self.aliyun.as_ref().ok_or(CloudError::Unavailable)?;
        let client_id = drive
            .client_id
            .as_deref()
            .ok_or(CloudError::Configuration)?;
        let mut pending = drive.pending.lock().await;
        let http = client()?;
        if let Some(key) = challenge {
            if pending
                .as_ref()
                .is_some_and(|scan| scan.started.elapsed() >= QR_LIFETIME)
            {
                *pending = None;
            }
            let scan = pending
                .as_ref()
                .filter(|scan| scan.id == key)
                .ok_or(CloudError::LoginRequired)?;
            let result = send(
                http.get(format!("{OPEN}/oauth/qrcode/{}/status", scan.sid)),
                None,
            )
            .await?;
            match result["status"].as_str() {
                Some("WaitLogin" | "ScanSuccess") => return Ok(json!({"state":"waiting"})),
                Some("LoginSuccess") => (),
                _ => {
                    *pending = None;
                    return Err(CloudError::LoginRequired);
                }
            }
            let scan = pending.take().ok_or(CloudError::LoginRequired)?;
            let login = exchange(
                &http,
                client_id,
                &text(&result["authCode"])?,
                &scan.verifier,
            )
            .await?;
            let _guard = self.operations.lock().await;
            self.save_login(Provider::Aliyun, login).await?;
            return Ok(json!({"state":"done"}));
        }
        *pending = None;
        let verifier = verifier();
        let body = json!({
            "client_id": client_id,
            "scopes": ["user:base", "file:all:read", "file:all:write"],
            "code_challenge": pkce_challenge(&verifier),
            "code_challenge_method": "S256",
        });
        let result = send(
            http.post(format!("{OPEN}/oauth/authorize/qrcode")),
            Some(body),
        )
        .await?;
        let started = Instant::now();
        let sid = text(&result["sid"])?;
        if !valid_id(&sid) {
            return Err(CloudError::Retry);
        }
        let key = uuid::Uuid::new_v4().simple().to_string();
        let jpeg = qr_image(&http, &sid).await?;
        *pending = Some(Pending {
            id: key.clone(),
            sid,
            verifier,
            started,
        });
        Ok(json!({"state":"scan","id":key,"jpeg":jpeg}))
    }
}
impl Api {
    async fn ali(&self, path: &str, body: Value, token: &str) -> Outcome<Value> {
        let base = if path.starts_with("/adrive/v1.0/") {
            OPEN
        } else {
            SHARE
        };
        let mut request = self
            .http
            .post(format!("{base}{path}"))
            .header("Referer", WEB);
        // 换取公开分享令牌不需要用户鉴权，避免将开放平台访问令牌跨域名发送给无鉴权接口。
        if path != "/v2/share_link/get_share_token" {
            request = request.bearer_auth(&self.session.access);
        }
        if !token.is_empty() {
            request = request.header("x-share-token", token);
        }
        send(request, Some(body)).await
    }
    pub(super) async fn ali_share(&self, loc: &Locator) -> Outcome<String> {
        let body = json!({"share_id":loc.share,"share_pwd":loc.code});
        let data = self.ali("/v2/share_link/get_share_token", body, "").await?;
        text(&data["share_token"])
    }
    pub(super) async fn ali_page(
        &self,
        loc: &Locator,
        token: &str,
        marker: &str,
    ) -> Outcome<Value> {
        let parent = if loc.fid == "0" { "root" } else { &loc.fid };
        let mut body = json!({"parent_file_id":parent,"marker":marker,"limit":100});
        let path = if loc.share.is_empty() {
            body["drive_id"] = json!(self.session.drive);
            "/adrive/v1.0/openFile/list"
        } else {
            body["share_id"] = json!(loc.share);
            "/adrive/v2/file/list_by_share"
        };
        self.ali(path, body, token).await
    }
    pub(super) async fn ali_link(
        &self,
        loc: &Locator,
        token: &str,
        file: &Node,
    ) -> Outcome<String> {
        let data = if loc.share.is_empty() {
            self.ali(
                "/adrive/v1.0/openFile/getDownloadUrl",
                json!({"drive_id":self.session.drive,"file_id":loc.fid}),
                "",
            )
            .await?
        } else {
            self.ali(
                "/v2/file/get_share_link_download_url",
                json!({"share_id":loc.share,"file_id":loc.fid}),
                token,
            )
            .await?
        };
        file.check_link(self.provider, &data)?;
        original(Provider::Aliyun, &data)
            .or_else(|| links::Signed::parse(data["url"].as_str()?, &data))
            .map(|s| s.url)
            .ok_or(CloudError::DirectOnly)
    }
    pub(super) async fn ali_free(&self) -> Outcome<u64> {
        let info = self
            .ali("/adrive/v1.0/user/getSpaceInfo", json!({}), "")
            .await?;
        let quota = &info["personal_space_info"];
        let total = number(&quota["total_size"]).ok_or(CloudError::Space)?;
        Ok(total.saturating_sub(number(&quota["used_size"]).ok_or(CloudError::Space)?))
    }
    pub(super) async fn ali_copy(
        &self,
        loc: &Locator,
        token: &str,
        intent: &CopyIntent,
    ) -> Outcome<String> {
        let folder = json!({"drive_id":self.session.drive,"parent_file_id":"root","name":intent.directory,"type":"folder","check_name_mode":"refuse"});
        let created = self.ali("/adrive/v1.0/openFile/create", folder, "").await?;
        if created["exist"] == true {
            return Err(CloudError::Review);
        }
        let parent = text(&created["file_id"])?;
        let copy = json!({"share_id":loc.share,"file_id":loc.fid,"to_drive_id":self.session.drive,"to_parent_file_id":parent,"auto_rename":false});
        let batch = json!({"resource":"file","requests":[{"id":intent.id,"method":"POST","url":"/file/copy","headers":{"Content-Type":"application/json"},"body":copy}]});
        let result = match self.ali("/adrive/v4/batch", batch, token).await {
            Ok(result) => result,
            Err(error) => {
                let _ = self
                    .ali(
                        "/adrive/v1.0/openFile/recyclebin/trash",
                        json!({"drive_id":self.session.drive,"file_id":parent}),
                        "",
                    )
                    .await;
                return Err(error);
            }
        };
        let row = &result["responses"][0];
        if row["id"] != intent.id || !matches!(number(&row["status"]), Some(200..=299)) {
            let _ = self
                .ali(
                    "/adrive/v1.0/openFile/recyclebin/trash",
                    json!({"drive_id":self.session.drive,"file_id":parent}),
                    "",
                )
                .await;
            return Err(CloudError::Review);
        }
        let id = text(&row["body"]["file_id"]).map_err(|_| CloudError::Review)?;
        Ok(format!("{parent}:{id}"))
    }
}

#[cfg(test)]
#[test]
fn cloud_aliyun_pkce_matches_rfc_7636() {
    assert_eq!(
        pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    let value = verifier();
    assert_eq!(value.len(), 43);
    assert!(valid_id(&value));
    assert_ne!(value, verifier());
}

#[cfg(test)]
#[tokio::test]
async fn cloud_aliyun_scan_binds_verifier_and_stores_public_client_session() {
    use crate::metadata::MetadataStore;

    let dir = tempfile::tempdir().unwrap();
    let store = MetadataStore::open(dir.path().join("data-v2")).unwrap();
    let mut service = CloudService::desktop(store.client());
    service.aliyun = Some(Arc::new(Aliyun::default()));
    assert_eq!(
        service.panel(0).await.unwrap().login_unavailable,
        ["aliyun"]
    );
    assert_eq!(
        service.aliyun_login(None).await,
        Err(CloudError::Configuration)
    );
    service.aliyun = Some(Arc::new(Aliyun {
        client_id: Some("fixture-app".into()),
        ..Aliyun::default()
    }));
    assert!(service.panel(0).await.unwrap().login_unavailable.is_empty());

    let mut challenge = String::new();
    let mut polls = 0;
    provider_tests::with_handler(Box::new(move |request| {
        assert_eq!(request.url().origin().ascii_serialization(), OPEN);
        let response = http::Response::builder().status(200);
        let body = match request.url().path() {
            "/oauth/authorize/qrcode" => {
                assert_eq!(request.method(), reqwest::Method::POST);
                let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
                assert_eq!(body["client_id"], "fixture-app");
                assert_eq!(body["code_challenge_method"], "S256");
                assert!(body.get("client_secret").is_none());
                assert!(body.get("code_verifier").is_none());
                challenge = text(&body["code_challenge"]).unwrap();
                json!({"sid":"fixture-sid","qrCodeUrl":"https://example.invalid/unused"})
            }
            "/oauth/qrcode/fixture-sid" => {
                assert_eq!(request.method(), reqwest::Method::GET);
                return response.header("content-type", "image/jpeg")
                    .body(vec![0xff, 0xd8, 0xff, 0xff, 0xd9]).unwrap().into();
            }
            "/oauth/qrcode/fixture-sid/status" => {
                polls += 1;
                match polls {
                    1 => json!({"status":"WaitLogin"}),
                    2 => json!({"status":"LoginSuccess","authCode":"one-use"}),
                    3 => json!({"status":"QRCodeExpired"}),
                    _ => panic!("unexpected poll"),
                }
            }
            "/oauth/access_token" => {
                assert_eq!(request.method(), reqwest::Method::POST);
                let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
                let verifier = text(&body["code_verifier"]).unwrap();
                assert_eq!(pkce_challenge(&verifier), challenge);
                assert_eq!(body, json!({"client_id":"fixture-app","grant_type":"authorization_code","code":"one-use","code_verifier":verifier}));
                json!({"access_token":"fixture-private","expires_in":2592000})
            }
            "/adrive/v1.0/user/getDriveInfo" => {
                assert_eq!(request.headers()["authorization"], "Bearer fixture-private");
                json!({"default_drive_id":"drive","user_id":"owner","nick_name":"账号"})
            }
            _ => panic!("unexpected request"),
        };
        response.body(body.to_string().into_bytes()).unwrap().into()
    }), async {
        let scan = service.aliyun_login(None).await.unwrap();
        let id = text(&scan["id"]).unwrap();
        assert_eq!(scan, json!({"state":"scan","id":id,"jpeg":"/9j//9k="}));
        assert_eq!(service.aliyun_login(Some("old-challenge".into())).await, Err(CloudError::LoginRequired));
        assert_eq!(service.aliyun_login(Some(id.clone())).await.unwrap(), json!({"state":"waiting"}));
        assert_eq!(service.aliyun_login(Some(id.clone())).await.unwrap(), json!({"state":"done"}));
        assert_eq!(service.aliyun_login(Some(id)).await, Err(CloudError::LoginRequired));
        let panel = service.panel(0).await.unwrap();
        assert_eq!(panel.accounts[0].id, Provider::Aliyun.account("owner"));
        assert!(!serde_json::to_string(&panel).unwrap().contains("fixture-private"));

        let scan = service.aliyun_login(None).await.unwrap();
        let id = text(&scan["id"]).unwrap();
        assert_eq!(service.aliyun_login(Some(id.clone())).await, Err(CloudError::LoginRequired));
        assert_eq!(service.aliyun_login(Some(id)).await, Err(CloudError::LoginRequired));
    }).await;
}

#[cfg(test)]
#[tokio::test]
async fn cloud_aliyun_expiration_requires_reauthorization_for_same_account() {
    use crate::metadata::MetadataStore;

    let dir = tempfile::tempdir().unwrap();
    let store = MetadataStore::open(dir.path().join("data-v2")).unwrap();
    let service = CloudService::desktop(store.client());
    let mut session = Session {
        access: "fixture-private".into(),
        drive: "drive".into(),
        device: String::new(),
        expires_at: Some(1),
    };
    let owner = Provider::Aliyun.account("owner");
    let save = |login| service.save_login(Provider::Aliyun, login);
    save(session.login("owner".into(), "账号".into()).unwrap())
        .await
        .unwrap();
    provider_tests::with_handler(
        Box::new(|_| panic!("expired public-client session must not make a request")),
        async {
            assert!(matches!(
                service
                    .authenticated(&owner, |drive, token| drive.list(token, ""))
                    .await,
                Err(CloudError::LoginRequired)
            ));
        },
    )
    .await;
    assert!(service.panel(0).await.unwrap().accounts[0].expired);

    session.expires_at = Some(unix_seconds().unwrap() + 3600);
    save(session.login("owner".into(), "账号".into()).unwrap())
        .await
        .unwrap();
    let panel = service.panel(0).await.unwrap();
    assert_eq!(panel.accounts.len(), 1);
    assert_eq!(panel.accounts[0].id, owner);
    assert!(!panel.accounts[0].expired);
}
