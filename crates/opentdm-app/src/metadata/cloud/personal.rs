//! 阿里和迅雷的文件选择、内容身份、签名链接与转存回执共用同一条校验路径。
use super::links::{Hints, Signed};
use super::*;
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Serialize, Deserialize)]
pub(super) struct Session {
    pub access: String,
    pub drive: String,
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}
impl Session {
    pub fn login(&self, uid: String, name: String) -> Outcome<Login> {
        Ok(Login {
            uid,
            name,
            credential: serde_json::to_vec(self).map_err(|_| CloudError::Retry)?,
        })
    }
}
pub(super) fn text(value: &Value) -> Outcome<String> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|n| n.to_string()))
        .ok_or(CloudError::Retry)
}
pub(super) fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}
pub(super) fn client() -> Outcome<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| CloudError::Retry)
}
pub(super) async fn send(request: RequestBuilder, body: Option<Value>) -> Outcome<Value> {
    let request = if let Some(body) = body {
        request
            .header("Content-Type", "application/json")
            .body(body.to_string())
    } else {
        request
    };
    let mut response = super::send_request(request).await?;
    let status = response.status().as_u16();
    match status {
        401 => return Err(CloudError::LoginRequired),
        200..=299 | 400 | 403 | 404 | 410 => (),
        _ => return Err(CloudError::Retry),
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| CloudError::Retry)? {
        if data.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(CloudError::Retry);
        }
        data.extend_from_slice(&chunk);
    }
    let result: Value = match serde_json::from_slice(&data) {
        Ok(value) => value,
        Err(_) if matches!(status, 403 | 404 | 410) => return Err(CloudError::Permission),
        Err(_) => return Err(CloudError::Retry),
    };
    let error = result["error"]
        .as_str()
        .or_else(|| result["code"].as_str())
        .unwrap_or_default();
    // 先识别各家显式鉴权失效码（含迅雷 gRPC code=16 / unauthenticated），再归类为普通权限错误。
    if matches!(
        error,
        "AccessTokenInvalid" | "AccessTokenExpired" | "invalid_grant" | "unauthenticated"
    ) || number(&result["code"]) == Some(16)
    {
        return Err(CloudError::LoginRequired);
    }
    if matches!(status, 403 | 404 | 410) || number(&result["code"]).is_some_and(|code| code != 0) {
        return Err(CloudError::Permission);
    }
    match error {
        "" | "0" if status < 400 => Ok(result),
        _ => Err(CloudError::Permission),
    }
}

// 只接受原文件字段，预览与转码链接的字节身份不同。
pub(super) fn original(provider: Provider, file: &Value) -> Option<Signed> {
    let raw = match provider {
        Provider::Aliyun => file["download_url"].as_str(),
        Provider::Xunlei => file["web_content_link"]
            .as_str()
            .filter(|v| !v.is_empty())
            .or_else(|| file["link"]["url"].as_str()),
        _ => None,
    }?;
    Signed::parse(raw, file)
}

fn version(provider: Provider, value: &Value) -> Option<[u8; 32]> {
    value
        .as_str()
        .filter(|v| {
            matches!(v.len(), 32 | 40 | 64)
                && v.bytes().all(|b| b.is_ascii_hexdigit())
                && v.bytes().any(|b| b != b'0')
        })
        .map(|v| Sha256::digest(format!("{}:{}", provider.name(), v.to_ascii_lowercase())).into())
}
pub(super) struct Node {
    pub id: String,
    name: String,
    folder: bool,
    pub bytes: u64,
    pub version: Option<[u8; 32]>,
    pub direct: Option<Signed>,
}
impl Node {
    fn parse(provider: Provider, file: &Value) -> Outcome<Self> {
        let (id, kind, hash) = if provider == Provider::Aliyun {
            ("file_id", "type", "content_hash")
        } else {
            ("id", "kind", "hash")
        };
        let id = text(&file[id]).or_else(|_| text(&file["file_id"]))?;
        if !valid_id(&id) {
            return Err(CloudError::Changed);
        }
        let folder = matches!(file[kind].as_str(), Some("folder" | "drive#folder"));
        let version = version(provider, &file[hash]);
        Ok(Self {
            id,
            name: text(&file["name"])?,
            folder,
            bytes: if folder {
                0
            } else {
                number(&file["size"]).ok_or(CloudError::Changed)?
            },
            version,
            direct: original(provider, file),
        })
    }
    pub fn check_link(&self, provider: Provider, value: &Value) -> Outcome<()> {
        let (id, hash) = if provider == Provider::Aliyun {
            ("file_id", "content_hash")
        } else {
            ("id", "hash")
        };
        if (!value[id].is_null() && text(&value[id])? != self.id)
            || (!value["size"].is_null() && number(&value["size"]) != Some(self.bytes))
            || (!value[hash].is_null() && version(provider, &value[hash]) != self.version)
        {
            return Err(CloudError::Changed);
        }
        Ok(())
    }
    pub fn verify(&self, intent: &CopyIntent) -> Outcome<()> {
        if self.folder || self.version != Some(intent.version) || self.bytes != intent.bytes {
            return Err(CloudError::Changed);
        }
        Ok(())
    }
}
pub(super) struct Api {
    pub provider: Provider,
    pub session: Session,
    pub http: Client,
}
impl Api {
    fn new(provider: Provider, token: &[u8]) -> Outcome<Self> {
        let session: Session = serde_json::from_slice(token).map_err(|_| CloudError::LoginRequired)?;
        if let Some(deadline) = session.expires_at {
            if aliyun::unix_seconds().ok_or(CloudError::Retry)? >= deadline {
                return Err(CloudError::LoginRequired);
            }
        }
        Ok(Self {
            provider,
            session,
            http: client()?,
        })
    }
    async fn children(&self, loc: &Locator, wanted: Option<&str>) -> Outcome<(Vec<Node>, String)> {
        let mut token = if loc.share.is_empty() {
            String::new()
        } else if self.provider == Provider::Aliyun {
            self.ali_share(loc).await?
        } else if loc.fid == "0" {
            String::new()
        } else {
            self.xl_share(loc).await?
        };
        let mut nodes = Vec::new();
        let mut marker = String::new();
        let mut seen = HashSet::new();
        for _ in 0..200 {
            let (result, key, next) = if self.provider == Provider::Aliyun {
                (
                    self.ali_page(loc, &token, &marker).await?,
                    "items",
                    "next_marker",
                )
            } else {
                (
                    self.xl_page(loc, &token, &marker).await?,
                    "files",
                    "next_page_token",
                )
            };
            if self.provider == Provider::Xunlei && loc.fid == "0" && !loc.share.is_empty() {
                if let Some(pass) = result["pass_code_token"].as_str() {
                    token = pass.to_owned();
                }
            }
            let files = result[key]
                .as_array()
                .or_else(|| result["list"].as_array())
                .ok_or(CloudError::Retry)?;
            for file in files {
                let node = Node::parse(self.provider, file)?;
                if wanted == Some(node.id.as_str()) {
                    return Ok((vec![node], token));
                }
                if wanted.is_none() {
                    nodes.push(node);
                }
            }
            marker = result[next].as_str().unwrap_or_default().to_owned();
            if marker.is_empty() {
                return Ok((nodes, token));
            }
            if !seen.insert(marker.clone()) {
                return Err(CloudError::Retry);
            }
        }
        Err(Error::Capacity.into())
    }
    async fn file(&self, loc: &Locator) -> Outcome<(Node, String)> {
        let folder = Locator {
            fid: loc.parent.clone(),
            ..loc.clone()
        };
        let (mut files, token) = self.children(&folder, Some(&loc.fid)).await?;
        let node = files.pop().ok_or(CloudError::Permission)?;
        if node.folder || node.version.is_none() {
            return Err(CloudError::Changed);
        }
        Ok((node, token))
    }
    async fn resolve(
        &self,
        loc: &Locator,
        file: &Node,
        token: &str,
        hint: Option<String>,
    ) -> Outcome<String> {
        if let Some(link) = &file.direct {
            return Ok(link.url.clone());
        }
        if let Some(url) = hint {
            return Ok(url);
        }
        if self.provider == Provider::Aliyun {
            self.ali_link(loc, token, file).await
        } else if loc.share.is_empty() {
            self.xl_link(loc, file).await
        } else {
            Err(CloudError::DirectOnly)
        }
    }
    async fn receipt(&self, intent: &CopyIntent, object: &str) -> Outcome<CopyReceipt> {
        let loc = copy_locator(object)?;
        let root = Locator {
            share: String::new(),
            code: String::new(),
            parent: "0".into(),
            fid: "0".into(),
        };
        let (roots, _) = self.children(&root, None).await.map_err(|e| match e {
            CloudError::Changed | CloudError::Permission => CloudError::Review,
            _ => e,
        })?;
        if !roots
            .iter()
            .any(|node| node.folder && node.id == loc.parent && node.name == intent.directory)
        {
            return Err(CloudError::Review);
        }
        let dir = Locator {
            share: String::new(),
            code: String::new(),
            parent: "0".into(),
            fid: loc.parent.clone(),
        };
        let (children, _) = self.children(&dir, None).await.map_err(|e| match e {
            CloudError::Changed | CloudError::Permission => CloudError::Review,
            _ => e,
        })?;
        if children.len() != 1 || children[0].id != loc.fid {
            return Err(CloudError::Review);
        }
        children[0].verify(intent).map_err(|_| CloudError::Review)?;
        Ok(CopyReceipt {
            intent: intent.clone(),
            object_id: object.to_owned(),
            created: true,
        })
    }
}
fn copy_locator(object: &str) -> Outcome<Locator> {
    let (parent, id) = object.split_once(':').ok_or(CloudError::Review)?;
    if !valid_id(parent) || !valid_id(id) {
        return Err(CloudError::Review);
    }
    Ok(Locator {
        share: String::new(),
        code: String::new(),
        parent: parent.into(),
        fid: id.into(),
    })
}

pub(super) struct Personal {
    provider: Provider,
    hints: Hints,
}
impl Personal {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            hints: Hints::default(),
        }
    }
}
impl Drive for Personal {
    fn provider(&self) -> Provider {
        self.provider
    }
    fn login(&self) -> Remote<'_, Login> {
        Box::pin(async { Err(CloudError::LoginRequired) })
    }
    fn renew<'a>(&'a self, _: &'a [u8]) -> Remote<'a, Login> {
        Box::pin(async { Err(CloudError::LoginRequired) })
    }
    fn list<'a>(&'a self, token: &'a [u8], folder: &'a str) -> Remote<'a, Vec<CloudItem>> {
        Box::pin(async move {
            let api = Api::new(self.provider, token)?;
            let loc = Locator::parse(self.provider, folder)?;
            let (children, _) = api.children(&loc, None).await?;
            children
                .into_iter()
                .map(|node| {
                    let child = Locator {
                        parent: loc.fid.clone(),
                        fid: node.id,
                        ..loc.clone()
                    };
                    let item = CloudItem {
                        id: String::new(),
                        path: vec![node.name],
                        folder: node.folder,
                        bytes: node.bytes,
                        version: node.version,
                        locator: child.encode(self.provider)?,
                    };
                    self.hints.remember(token, &item, node.direct);
                    Ok(item)
                })
                .collect()
        })
    }
    fn access<'a>(&'a self, token: &'a [u8], locator: &'a str) -> Remote<'a, Access> {
        Box::pin(async move {
            let api = Api::new(self.provider, token)?;
            let loc = Locator::parse(self.provider, locator)?;
            let (file, share) = api.file(&loc).await?;
            let hint = self
                .hints
                .lookup(token, locator, file.version, file.bytes, false);
            let direct = match api.resolve(&loc, &file, &share, hint).await {
                Ok(_) => true,
                // 分享项已通过列表核实可访问；直链接口被拒时降级为需要转存而非阻断下载。
                Err(CloudError::DirectOnly | CloudError::Permission) if !loc.share.is_empty() => {
                    false
                }
                Err(e) => return Err(e),
            };
            let free = if loc.share.is_empty() {
                None
            } else {
                let space = if self.provider == Provider::Aliyun {
                    api.ali_free().await
                } else {
                    api.xl_free().await
                };
                match space {
                    Ok(bytes) => Some(bytes),
                    Err(e @ (CloudError::LoginRequired | CloudError::Retry)) => return Err(e),
                    Err(_) => None,
                }
            };
            Ok(Access {
                version: file.version.ok_or(CloudError::Changed)?,
                bytes: file.bytes,
                direct,
                free,
            })
        })
    }
    fn link<'a>(
        &'a self,
        token: &'a [u8],
        locator: &'a str,
        route: &'a Route,
    ) -> Remote<'a, CloudLink> {
        Box::pin(async move {
            let api = Api::new(self.provider, token)?;
            let loc = match route {
                Route::Direct => Locator::parse(self.provider, locator)?,
                Route::Temporary(object) => copy_locator(object)?,
            };
            let (file, share) = api.file(&loc).await?;
            let hint = if matches!(route, Route::Direct) {
                self.hints
                    .lookup(token, locator, file.version, file.bytes, true)
            } else {
                None
            };
            let url = api.resolve(&loc, &file, &share, hint).await?;
            Ok(CloudLink {
                url,
                referer: if self.provider == Provider::Aliyun {
                    aliyun::WEB
                } else {
                    xunlei::WEB
                },
                size: file.bytes,
                version: file.version.ok_or(CloudError::Changed)?,
            })
        })
    }
    fn create<'a>(
        &'a self,
        token: &'a [u8],
        locator: &'a str,
        intent: &'a CopyIntent,
    ) -> Remote<'a, CopyReceipt> {
        Box::pin(async move {
            let api = Api::new(self.provider, token)?;
            let loc = Locator::parse(self.provider, locator)?;
            if loc.share.is_empty() {
                return Err(CloudError::Permission);
            }
            let (file, share) = api.file(&loc).await?;
            file.verify(intent)?;
            let object = if self.provider == Provider::Aliyun {
                api.ali_copy(&loc, &share, intent).await?
            } else {
                api.xl_copy(&loc, &share, intent).await?
            };
            for _ in 0..6 {
                match api.receipt(intent, &object).await {
                    Err(CloudError::Review) => tokio::time::sleep(Duration::from_millis(500)).await,
                    result => return result,
                }
            }
            Err(CloudError::Review)
        })
    }
    fn lookup<'a>(
        &'a self,
        token: &'a [u8],
        intent: &'a CopyIntent,
        object: Option<&'a str>,
    ) -> Remote<'a, Lookup> {
        Box::pin(async move {
            let api = Api::new(self.provider, token)?;
            if let Some(id) = object {
                return api.receipt(intent, id).await.map(Lookup::Found);
            }
            // 未记录 object_id 时先确认专用中转目录是否尚未创建，避免转存中断永久锁死任务。
            let root = Locator {
                share: String::new(),
                code: String::new(),
                parent: "0".into(),
                fid: "0".into(),
            };
            let (roots, _) = api.children(&root, None).await?;
            if roots
                .iter()
                .any(|node| node.folder && node.name == intent.directory)
            {
                return Err(CloudError::Review);
            }
            Ok(Lookup::Absent)
        })
    }
    fn remove_if_owned<'a>(&'a self, _: &'a [u8], _: &'a CopyReceipt) -> Remote<'a, ()> {
        Box::pin(async { Err(CloudError::Review) })
    }
}
