//! 使用部署方注册的阿里云盘应用扫码授权。设备授权码只存在于当前进程。
use super::{personal::*, *};
use serde_json::{json, Value};
use std::time::Instant;

pub(super) const WEB: &str = "https://www.alipan.com/";
const OPEN: &str = "https://openapi.aliyundrive.com";
const SHARE: &str = "https://api.aliyundrive.com";

#[derive(Default)]
pub(super) struct Aliyun(Mutex<Option<(String, String, Instant)>>);
fn application() -> Outcome<(String, String)> {
    let get = |key| {
        std::env::var(key)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or(CloudError::Configuration)
    };
    Ok((
        get("OPENTDM_ALIPAN_CLIENT_ID")?,
        get("OPENTDM_ALIPAN_CLIENT_SECRET")?,
    ))
}
fn scan_bits(sid: &str) -> Outcome<String> {
    if !valid_id(sid) {
        return Err(CloudError::Retry);
    }
    // qrCodeUrl 指向展示二维码的页面，手机扫描的是授权会话链接。
    super::qr_bits(&format!(
        "https://www.aliyundrive.com/o/oauth/authorize?sid={sid}"
    ))
}
async fn exchange(grant: &str, value: &str) -> Outcome<Login> {
    let (id, secret) = application()?;
    let mut body = json!({"client_id":id,"client_secret":secret,"grant_type":grant});
    body[if grant == "authorization_code" {
        "code"
    } else {
        "refresh_token"
    }] = json!(value);
    let http = client()?;
    let token = send(http.post(format!("{OPEN}/oauth/access_token")), Some(body)).await?;
    let access = text(&token["access_token"])?;
    let info = send(
        http.post(format!("{OPEN}/adrive/v1.0/user/getDriveInfo"))
            .bearer_auth(&access),
        Some(json!({})),
    )
    .await?;
    let session = Session {
        access,
        refresh: text(&token["refresh_token"])?,
        drive: text(&info["default_drive_id"])?,
        device: String::new(),
    };
    session.login(
        text(&info["user_id"])?,
        text(&info["name"]).or_else(|_| text(&info["nick_name"]))?,
    )
}
pub(super) async fn renew(refresh: &str) -> Outcome<Login> {
    exchange("refresh_token", refresh).await
}
impl CloudService {
    pub async fn aliyun_login(&self, challenge: Option<String>) -> Outcome<Value> {
        let drive = self.aliyun.as_ref().ok_or(CloudError::Unavailable)?;
        let mut pending = drive.0.lock().await;
        let http = client()?;
        if let Some(key) = challenge {
            let (_, sid, _) = pending
                .as_ref()
                .filter(|(id, _, start)| id == &key && start.elapsed() < Duration::from_secs(180))
                .ok_or(CloudError::LoginRequired)?;
            let result = send(http.get(format!("{OPEN}/oauth/qrcode/{sid}/status")), None).await?;
            match result["status"].as_str() {
                Some("WaitLogin" | "ScanSuccess") => return Ok(json!({"state":"waiting"})),
                Some("LoginSuccess") => (),
                _ => return Err(CloudError::LoginRequired),
            }
            *pending = None;
            let login = exchange("authorization_code", &text(&result["authCode"])?).await?;
            let _guard = self.operations.lock().await;
            self.save_login(Provider::Aliyun, login).await?;
            return Ok(json!({"state":"done"}));
        }
        let (id, secret) = application()?;
        let body = json!({"client_id":id,"client_secret":secret,"scopes":["user:base","file:all:read","file:all:write"]});
        let result = send(
            http.post(format!("{OPEN}/oauth/authorize/qrcode")),
            Some(body),
        )
        .await?;
        let sid = text(&result["sid"])?;
        let key = uuid::Uuid::new_v4().simple().to_string();
        let bits = scan_bits(&sid)?;
        *pending = Some((key.clone(), sid, Instant::now()));
        Ok(json!({"state":"scan","id":key,"bits":bits}))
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
            .header("Referer", WEB)
            .bearer_auth(&self.session.access);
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
        let result = self.ali("/adrive/v4/batch", batch, token).await?;
        let row = &result["responses"][0];
        if row["id"] != intent.id || !matches!(number(&row["status"]), Some(200..=299)) {
            return Err(CloudError::Review);
        }
        let id = text(&row["body"]["file_id"]).map_err(|_| CloudError::Review)?;
        Ok(format!("{parent}:{id}"))
    }
}

#[cfg(test)]
#[test]
fn cloud_qr_encodes_session_link() {
    assert_eq!(
        scan_bits("session-123").unwrap(),
        super::qr_bits("https://www.aliyundrive.com/o/oauth/authorize?sid=session-123").unwrap()
    );
    assert!(scan_bits("../other").is_err());
}
