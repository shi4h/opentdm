//! 迅雷网页授权。仅使用本次用户登录签发的会话，服务端要求额外验证时交回网页登录。
use super::{personal::*, *};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};

pub(super) const WEB: &str = "https://pan.xunlei.com/";
const BASE: &str = "https://api-pan.xunlei.com/drive/v1";

fn normalize_device(device: &str) -> String {
    let trimmed = device.trim();
    if trimmed.len() > 32 && trimmed.contains('.') {
        if let Some(part) = trimmed.split('.').nth(1) {
            let prefix: String = part.chars().take(32).collect();
            if !prefix.is_empty() {
                return prefix;
            }
        }
    }
    trimmed.to_owned()
}

fn normalize_access(access: &str) -> Outcome<String> {
    let trimmed = access.trim();
    let token = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .unwrap_or(trimmed)
        .trim();
    if token.is_empty() {
        return Err(CloudError::LoginRequired);
    }
    Ok(token.to_owned())
}

impl CloudService {
    pub async fn xunlei_login(&self, access: String, device: String) -> Outcome<()> {
        let session = Session {
            access: normalize_access(&access)?,
            device: normalize_device(&device),
            drive: String::new(),
            expires_at: None,
        };
        let api = Api {
            provider: Provider::Xunlei,
            session,
            http: client()?,
        };
        let info = tokio::time::timeout(Duration::from_secs(30), api.xl("/about", &[], None))
            .await
            .map_err(|_| CloudError::Retry)??;
        // 服务端接受会话后，用该会话主体补齐仅返回配额的 about 响应。
        let uid = text(&info["user"]["id"])
            .or_else(|_| text(&info["user_id"]))
            .or_else(|_| {
                let payload = api
                    .session
                    .access
                    .split('.')
                    .nth(1)
                    .ok_or(CloudError::LoginRequired)?
                    .trim_end_matches('=');
                let bytes = URL_SAFE_NO_PAD
                    .decode(payload)
                    .map_err(|_| CloudError::LoginRequired)?;
                let claims: Value =
                    serde_json::from_slice(&bytes).map_err(|_| CloudError::LoginRequired)?;
                text(&claims["sub"])
                    .or_else(|_| text(&claims["user_id"]))
                    .map_err(|_| CloudError::LoginRequired)
            })?;
        let name = text(&info["name"])
            .or_else(|_| text(&info["user"]["name"]))
            .unwrap_or_else(|_| "迅雷用户".into());
        let _guard = self.operations.lock().await;
        self.save_login(Provider::Xunlei, api.session.login(uid, name)?)
            .await
    }
}
impl Api {
    async fn xl(&self, path: &str, query: &[(&str, &str)], body: Option<Value>) -> Outcome<Value> {
        let url = format!("{BASE}{path}");
        let request = if body.is_some() {
            self.http.post(url)
        } else {
            self.http.get(url)
        };
        let mut request = request
            .query(query)
            .header("Referer", WEB)
            .bearer_auth(&self.session.access);
        if !self.session.device.is_empty() {
            request = request.header("X-Device-Id", &self.session.device);
        }
        send(request, body).await
    }
    pub(super) async fn xl_share(&self, loc: &Locator) -> Outcome<String> {
        let result = self.xl_root(loc, "").await?;
        Ok(result["pass_code_token"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }
    async fn xl_root(&self, loc: &Locator, marker: &str) -> Outcome<Value> {
        let query = [
            ("share_id", loc.share.as_str()),
            ("pass_code", &loc.code),
            ("page_token", marker),
            ("limit", "100"),
        ];
        let data = self.xl("/share", &query, None).await?;
        if data["share_status"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("OK"))
        {
            return Err(CloudError::Permission);
        }
        Ok(data)
    }
    pub(super) async fn xl_page(&self, loc: &Locator, token: &str, marker: &str) -> Outcome<Value> {
        let parent = if loc.fid == "0" { "" } else { &loc.fid };
        let mut query = vec![
            ("parent_id", parent),
            ("limit", "100"),
            ("page_token", marker),
        ];
        if loc.share.is_empty() {
            return self.xl("/files", &query, None).await;
        }
        if parent.is_empty() {
            return self.xl_root(loc, marker).await;
        }
        query.extend([("share_id", loc.share.as_str()), ("pass_code_token", token)]);
        self.xl("/share/detail", &query, None).await
    }
    pub(super) async fn xl_link(&self, loc: &Locator, file: &Node) -> Outcome<String> {
        if !valid_id(&loc.fid) {
            return Err(CloudError::Changed);
        }
        let data = self
            .xl(&format!("/files/{}", loc.fid), &[("_magic", "2021")], None)
            .await?;
        file.check_link(self.provider, &data)?;
        original(Provider::Xunlei, &data)
            .map(|s| s.url)
            .ok_or(CloudError::Permission)
    }
    pub(super) async fn xl_free(&self) -> Outcome<u64> {
        let info = self.xl("/about", &[], None).await?;
        let quota = &info["quota"];
        Ok(number(&quota["limit"])
            .ok_or(CloudError::Space)?
            .saturating_sub(number(&quota["usage"]).ok_or(CloudError::Space)?))
    }
    pub(super) async fn xl_copy(
        &self,
        loc: &Locator,
        token: &str,
        intent: &CopyIntent,
    ) -> Outcome<String> {
        let folder = json!({"kind":"drive#folder","parent_id":"","name":intent.directory});
        let data = self.xl("/files", &[], Some(folder)).await?;
        if data["exist"] == true || data["file"]["exist"] == true {
            return Err(CloudError::Review);
        }
        let parent = text(&data["file"]["id"]).or_else(|_| text(&data["id"]))?;
        let body = json!({"share_id":loc.share,"pass_code":loc.code,"pass_code_token":token,
            "parent_id":parent,"ancestor_ids":[],"file_ids":[loc.fid],"specify_parent_id":true});
        let result = self.xl("/share/restore", &[], Some(body)).await?;
        let trace = &result["params"]["trace_file_ids"];
        let map: Value = if let Some(encoded) = trace.as_str() {
            serde_json::from_str(encoded).map_err(|_| CloudError::Review)?
        } else {
            trace.clone()
        };
        let fid = text(&map[&loc.fid])
            .or_else(|_| text(&result["file_id"]))
            .map_err(|_| CloudError::Review)?;
        Ok(format!("{parent}:{fid}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_xunlei_device_id_and_bearer_token() {
        assert_eq!(
            normalize_device("wdi10.0123456789abcdef0123456789abcdef.extra"),
            "0123456789abcdef0123456789abcdef"
        );
        assert_eq!(normalize_device("plain-device-id"), "plain-device-id");
        assert_eq!(normalize_access("Bearer tok-1").unwrap(), "tok-1");
        assert_eq!(
            normalize_access("  ").unwrap_err(),
            CloudError::LoginRequired
        );
    }

    #[tokio::test]
    async fn xunlei_login_normalizes_device_and_extracts_jwt_uid() {
        use crate::metadata::MetadataStore;

        let dir = tempfile::tempdir().unwrap();
        let store = MetadataStore::open(dir.path().join("data-v2")).unwrap();
        let service = CloudService::desktop(store.client());
        let claims = URL_SAFE_NO_PAD.encode(br#"{"sub":"xl-user-7"}"#);
        let jwt = format!("header.{claims}.sig");
        let expected_auth = format!("Bearer {jwt}");
        provider_tests::with_handler(
            Box::new(move |request| {
                assert_eq!(request.url().path(), "/drive/v1/about");
                assert_eq!(request.headers()["authorization"], expected_auth);
                assert_eq!(
                    request.headers()["x-device-id"],
                    "0123456789abcdef0123456789abcdef"
                );
                http::Response::builder()
                    .status(200)
                    .body(
                        json!({"quota": {"limit": 100, "usage": 10}})
                            .to_string()
                            .into_bytes(),
                    )
                    .unwrap()
                    .into()
            }),
            async {
                service
                    .xunlei_login(
                        format!("Bearer {jwt}"),
                        "wdi10.0123456789abcdef0123456789abcdef.suffix".into(),
                    )
                    .await
                    .unwrap();
                let panel = service.panel(0).await.unwrap();
                assert_eq!(panel.accounts.len(), 1);
                assert_eq!(panel.accounts[0].id, Provider::Xunlei.account("xl-user-7"));
            },
        )
        .await;
    }
}
