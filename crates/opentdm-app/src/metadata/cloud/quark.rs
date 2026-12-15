//! 夸克、UC 控制面。只向固定的官方接口发送账号 Cookie，下载面只接收短期签名地址。
use super::locator::Locator;
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Instant};

const PAN: &str = "https://pan.quark.cn/";
const API: &str = "https://drive-pc.quark.cn/1/clouddrive/";
const CAS: &str = "https://uop.quark.cn/cas/ajax/";
const UC: &str = "https://drive.uc.cn/";
const QUARK_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) quark-cloud-drive/2.5.20 Chrome/100.0.4896.160 Electron/18.3.5.4-b478491100 Safari/537.36 Channel/pckk_other_ch";
const UC_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) uc-cloud-drive/2.5.20 Chrome/100.0.4896.160 Electron/18.3.5.4-b478491100 Safari/537.36 Channel/pckk_other_ch";
#[derive(Default)]
pub(super) struct Quark {
    uc: bool,
    pending: Mutex<Option<Challenge>>,
    hints: links::Hints,
}
impl Quark {
    pub(super) fn uc() -> Self {
        Self {
            uc: true,
            ..Default::default()
        }
    }
}
struct Challenge {
    id: String,
    token: String,
    start: Instant,
}
fn string(v: &Value) -> Outcome<String> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| v.as_u64().map(|n| n.to_string()))
        .ok_or(CloudError::Retry)
}
fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}
fn account_uid(obj: &Value) -> Option<String> {
    ["id", "account_id", "uid", "user_id", "uc_id"]
        .iter()
        .find_map(|key| string(&obj[*key]).ok())
}
fn version(uc: bool, item: &Value) -> Option<[u8; 32]> {
    for (algorithm, len) in [("md5", 32), ("sha1", 40), ("sha256", 64)] {
        for key in [algorithm, &format!("file_{algorithm}")] {
            let Some(hash) = item[key].as_str().map(str::trim) else {
                continue;
            };
            let normalized = if hash.len() == len
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && !hash.bytes().all(|b| b == b'0')
            {
                Some(hash.to_ascii_lowercase())
            } else if algorithm == "md5" && hash.len() == 24 {
                STANDARD
                    .decode(hash)
                    .ok()
                    .filter(|raw| raw.len() == 16 && raw.iter().any(|&b| b != 0))
                    .map(|raw| {
                        let mut hex = String::with_capacity(32);
                        for byte in raw {
                            use std::fmt::Write;
                            let _ = write!(&mut hex, "{byte:02x}");
                        }
                        hex
                    })
            } else {
                None
            };
            if let Some(hex) = normalized {
                return Some(
                    Sha256::digest(format!(
                        "{}:{algorithm}:{hex}",
                        if uc { "uc" } else { "quark" },
                    ))
                    .into(),
                );
            }
        }
    }
    None
}
struct Api {
    uc: bool,
    client: Client,
    cookies: BTreeMap<String, String>,
}
impl Api {
    fn new(uc: bool, token: &[u8]) -> Outcome<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .user_agent(if uc { UC_UA } else { QUARK_UA })
            .build()
            .map_err(|_| CloudError::Retry)?;
        let cookies = if token.is_empty() {
            BTreeMap::new()
        } else {
            serde_json::from_slice(token).map_err(|_| CloudError::LoginRequired)?
        };
        Ok(Self {
            uc,
            client,
            cookies,
        })
    }
    fn download_cookie(&self, url: &str) -> Option<String> {
        // 夸克/UC 下载节点仅接受短期 __puus，不向下载面传递长期登录凭据。
        let puus = self.cookies.get("__puus").filter(|v| !v.is_empty())?;
        let parsed = Url::parse(url).ok()?;
        let host = parsed.domain()?.trim_end_matches('.').to_ascii_lowercase();
        let suffix = if self.uc { "uc.cn" } else { "quark.cn" };
        (host == suffix || host.ends_with(&format!(".{suffix}"))).then(|| format!("__puus={puus}"))
    }
    async fn send(&mut self, request: reqwest::RequestBuilder) -> Outcome<Value> {
        let cookie = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        let mut request = request
            .header("Referer", if self.uc { UC } else { PAN })
            .header(
                reqwest::header::USER_AGENT,
                if self.uc { UC_UA } else { QUARK_UA },
            );
        if self.uc {
            if let Some(csrf) = self
                .cookies
                .get("ctoken")
                .or_else(|| self.cookies.get("csrf"))
            {
                request = request.header("x-csrf-token", csrf);
            }
        }
        if !cookie.is_empty() {
            request = request.header("Cookie", cookie);
        }
        let mut response = super::send_request(request).await?;
        match response.status().as_u16() {
            200 | 400 => (),
            401 | 412 => return Err(CloudError::LoginRequired),
            403 => return Err(CloudError::Permission),
            _ => return Err(CloudError::Retry),
        }
        for value in response.headers().get_all("set-cookie") {
            if let Some((key, v)) = value
                .to_str()
                .ok()
                .and_then(|s| s.split(';').next()?.split_once('='))
            {
                let (key, v) = (key.trim(), v.trim());
                if !v.is_empty()
                    && matches!(
                        key,
                        "__pus"
                            | "__puus"
                            | "__kp"
                            | "__kps"
                            | "__ktd"
                            | "__uid"
                            | "__sid"
                            | "ctoken"
                            | "csrf"
                    )
                {
                    self.cookies.insert(key.into(), v.into());
                }
            }
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| CloudError::Retry)? {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                return Err(CloudError::Retry);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| CloudError::Retry)
    }
    async fn call(
        &mut self,
        path: &str,
        params: &[(&str, &str)],
        body: Option<Value>,
    ) -> Outcome<Value> {
        let base = if self.uc {
            "https://pc-api.uc.cn/1/clouddrive/"
        } else {
            API
        };
        let url = format!("{base}{path}");
        let request = match body {
            Some(v) => self
                .client
                .post(url)
                .header(
                    "Origin",
                    if self.uc {
                        "https://drive.uc.cn"
                    } else {
                        "https://pan.quark.cn"
                    },
                )
                .header("Content-Type", "application/json")
                .body(v.to_string()),
            None => self.client.get(url),
        };
        let mut result = self
            .send(
                request
                    .query(&[
                        ("pr", if self.uc { "UCBrowser" } else { "ucpro" }),
                        ("fr", "pc"),
                        ("sys", "win32"),
                        ("uc_param_str", ""),
                    ])
                    .query(params),
            )
            .await?;
        match (number(&result["status"]), number(&result["code"])) {
            (Some(401 | 412), _) | (_, Some(31001)) => Err(CloudError::LoginRequired),
            (_, Some(32003)) => Err(CloudError::Space),
            (Some(200), Some(0) | None) if !result["data"].is_null() => Ok(result["data"].take()),
            (Some(429 | 500..=599), _) => Err(CloudError::Retry),
            _ => Err(CloudError::Permission),
        }
    }
    async fn account(&mut self, ticket: Option<&str>) -> Outcome<Login> {
        let mut request = self
            .client
            .get(format!("{}account/info", if self.uc { UC } else { PAN }))
            .query(&[("fr", "pc"), ("platform", "pc")]);
        if let Some(st) = ticket {
            request = request.query(&[("st", st), ("lw", "scan")]);
        }
        let info = self.send(request).await?;
        let data = &info["data"];
        if self.cookies.get("__pus").is_none_or(String::is_empty) {
            return Err(CloudError::LoginRequired);
        }
        if self.cookies.get("__puus").is_none_or(String::is_empty) {
            // 扫码或仅拿到 __pus 后，先通过 config 换取/刷新 drive 接口所需的 __puus。
            self.call("config", &[], None).await?;
        }
        let member = if ticket.is_some() || self.uc {
            Some(self.call("member", &[], None).await?)
        } else {
            None
        };
        if self.cookies.get("__pus").is_none_or(String::is_empty)
            || (self.uc && self.cookies.get("__puus").is_none_or(String::is_empty))
        {
            return Err(CloudError::LoginRequired);
        }
        // account/info 的 data 常只含昵称与头像，回退使用 Set-Cookie 中的 __uid 与 member 字段。
        let uid = account_uid(data)
            .or_else(|| self.cookies.get("__uid").filter(|v| !v.is_empty()).cloned())
            .or_else(|| member.as_ref().and_then(account_uid));
        let uid = match uid {
            Some(id) => id,
            None if member.is_none() => {
                let fetched = self.call("member", &[], None).await?;
                account_uid(&fetched)
                    .or_else(|| self.cookies.get("__uid").filter(|v| !v.is_empty()).cloned())
                    .ok_or(CloudError::LoginRequired)?
            }
            None => return Err(CloudError::LoginRequired),
        };
        Ok(Login {
            uid,
            name: string(&data["nickname"]).unwrap_or_else(|_| "网盘用户".into()),
            credential: serde_json::to_vec(&self.cookies).map_err(|_| CloudError::Retry)?,
        })
    }
    async fn token(&mut self, loc: &Locator) -> Outcome<String> {
        if loc.share.is_empty() {
            return Ok(String::new());
        }
        let data = self
            .call(
                "share/sharepage/token",
                &[],
                Some(json!({"pwd_id":loc.share,"passcode":loc.code})),
            )
            .await?;
        string(&data["stoken"])
    }
    async fn children(
        &mut self,
        share: &str,
        token: &str,
        parent: &str,
        wanted: Option<&str>,
    ) -> Outcome<Vec<Value>> {
        let mut entries = Vec::new();
        for page in 1..=400 {
            let page = page.to_string();
            let mut query = vec![
                ("pdir_fid", parent),
                ("_page", &page),
                ("_size", "50"),
                ("_fetch_total", "1"),
                ("_sort", "file_type:asc,updated_at:desc"),
            ];
            let endpoint = if share.is_empty() {
                "file/sort"
            } else {
                query.extend([
                    ("pwd_id", share),
                    ("stoken", token),
                    ("ver", "2"),
                    ("force", "0"),
                ]);
                "share/sharepage/detail"
            };
            let mut data = if self.uc && !share.is_empty() {
                let body = json!({"pwd_id":share,"stoken":token,"pdir_fid":parent,"force":"0",
                    "_page":page.parse::<u32>().map_err(|_|CloudError::Retry)?,"_size":50,"_fetch_total":"1",
                    "_sort":"file_type:asc,updated_at:desc","ver":"2"});
                self.call("share/sharepage/v2/detail", &query, Some(body))
                    .await?
            } else {
                self.call(endpoint, &query, None).await?
            };
            let list = data["list"].as_array_mut().ok_or(CloudError::Retry)?;
            if self.uc {
                for item in list.iter_mut() {
                    for (name, alternate) in [
                        ("fid", "file_id"),
                        ("file_name", "name"),
                        ("share_fid_token", "fid_token"),
                    ] {
                        if item[name].is_null() && !item[alternate].is_null() {
                            item[name] = item[alternate].take();
                        }
                    }
                    if item["dir"].is_null() {
                        if let Some(folder) = item["is_dir"]
                            .as_bool()
                            .or_else(|| number(&item["file_type"]).map(|kind| kind == 0))
                        {
                            item["dir"] = json!(folder);
                        }
                    }
                }
            }
            let finished = list.len() < 50;
            if let Some(id) = wanted {
                if let Some(item) = list
                    .iter_mut()
                    .find(|v| string(&v["fid"]).ok().as_deref() == Some(id))
                {
                    return Ok(vec![item.take()]);
                }
            } else {
                entries.append(list);
            }
            if finished {
                return Ok(entries);
            }
        }
        Err(Error::Capacity.into())
    }
    async fn file(&mut self, loc: &Locator) -> Outcome<(Value, String)> {
        let token = self.token(loc).await?;
        let file = self
            .children(&loc.share, &token, &loc.parent, Some(&loc.fid))
            .await?
            .pop()
            .ok_or(CloudError::Changed)?;
        Ok((file, token))
    }
    async fn download(
        &mut self,
        loc: &Locator,
        item: &Value,
        token: &str,
        hint: Option<String>,
    ) -> Outcome<CloudLink> {
        let raw = item["download_url"]
            .as_str()
            .and_then(|v| links::Signed::parse(v, item))
            .map(|s| s.url)
            .or(hint);
        if let (Some(url), Some(version), Some(size)) =
            (raw, version(self.uc, item), number(&item["size"]))
        {
            return Ok(CloudLink {
                cookie: self.download_cookie(&url),
                url,
                version,
                size,
                referer: if self.uc { UC } else { PAN },
                user_agent: Some(if self.uc { UC_UA } else { QUARK_UA }),
            });
        }
        if !loc.share.is_empty() && item["share_fid_token"].as_str().is_none_or(str::is_empty) {
            return Err(CloudError::DirectOnly);
        }
        let body = if loc.share.is_empty() {
            json!({"fids":[loc.fid]})
        } else {
            json!({"fids":[loc.fid],"fids_token":[string(&item["share_fid_token"])?],"pwd_id":loc.share,"stoken":token})
        };
        let data = self.call("file/download", &[], Some(body)).await?;
        let mut link = Self::parse_download(self.uc, loc, item, &data)?;
        link.referer = if self.uc { UC } else { PAN };
        link.user_agent = Some(if self.uc { UC_UA } else { QUARK_UA });
        link.cookie = self.download_cookie(&link.url);
        Ok(link)
    }

    fn parse_download(uc: bool, loc: &Locator, item: &Value, data: &Value) -> Outcome<CloudLink> {
        let result = data
            .as_array()
            .or_else(|| data["list"].as_array())
            .or_else(|| data["files"].as_array())
            .and_then(|a| a.first())
            .unwrap_or(data);
        let stable = version(uc, item)
            .or_else(|| version(uc, result))
            .ok_or(CloudError::Changed)?;
        let size = number(&item["size"]).ok_or(CloudError::Changed)?;
        let result_fid = string(&result["fid"])
            .or_else(|_| string(&result["file_id"]))
            .ok();
        if result_fid.as_deref().is_some_and(|f| f != loc.fid)
            || version(uc, result).is_some_and(|v| v != stable)
            || number(&result["size"]).is_some_and(|n| n != size)
        {
            return Err(CloudError::Changed);
        }
        let url = result["download_url"]
            .as_str()
            .or_else(|| result["url"].as_str())
            .and_then(|url| links::Signed::parse(url, result))
            .ok_or(CloudError::DirectOnly)?
            .url;
        Ok(CloudLink {
            url,
            version: stable,
            size,
            referer: PAN,
            user_agent: None,
            cookie: None,
        })
    }
    async fn copy(&mut self, intent: &CopyIntent, expected: &str) -> Outcome<CopyReceipt> {
        let data = self
            .call(
                "file/info/path_list",
                &[],
                Some(json!({"file_path":[format!("/{}",intent.directory)],"namespace":"0"})),
            )
            .await?;
        let parent = string(&data[0]["fid"])
            .or_else(|_| string(&data[0]["file_id"]))
            .map_err(|_| CloudError::Review)?;
        let list = self.children("", "", &parent, None).await?;
        if list.len() != 1
            || version(self.uc, &list[0]) != Some(intent.version)
            || number(&list[0]["size"]) != Some(intent.bytes)
        {
            return Err(CloudError::Review);
        }
        let fid = string(&list[0]["fid"]).or_else(|_| string(&list[0]["file_id"]))?;
        if expected != format!("{parent}:{fid}") {
            return Err(CloudError::Review);
        }
        Ok(CopyReceipt {
            intent: intent.clone(),
            object_id: format!("{parent}:{fid}"),
            created: true,
        })
    }
}

impl Drive for Quark {
    fn provider(&self) -> Provider {
        if self.uc {
            Provider::Uc
        } else {
            Provider::Quark
        }
    }
    fn login(&self) -> Remote<'_, Login> {
        Box::pin(async { Err(CloudError::LoginRequired) })
    }
    fn renew<'a>(&'a self, token: &'a [u8]) -> Remote<'a, Login> {
        Box::pin(async move {
            let mut api = Api::new(self.uc, token)?;
            api.cookies.remove("__puus");
            api.call("config", &[], None).await?;
            if api.cookies.get("__puus").is_none_or(String::is_empty) {
                return Err(CloudError::LoginRequired);
            }
            api.account(None).await
        })
    }
    fn list<'a>(&'a self, token: &'a [u8], folder: &'a str) -> Remote<'a, Vec<CloudItem>> {
        Box::pin(async move {
            let mut api = Api::new(self.uc, token)?;
            let loc = Locator::parse(self.provider(), folder)?;
            let share_token = api.token(&loc).await?;
            api.children(&loc.share, &share_token, &loc.fid, None)
                .await?
                .into_iter()
                .map(|item| {
                    let child = Locator {
                        parent: loc.fid.clone(),
                        fid: string(&item["fid"])?,
                        ..loc.clone()
                    };
                    let folder = item["dir"].as_bool().ok_or(CloudError::Retry)?;
                    let entry = CloudItem {
                        id: String::new(),
                        locator: child.encode(self.provider())?,
                        path: vec![string(&item["file_name"])?],
                        folder,
                        bytes: if folder {
                            0
                        } else {
                            number(&item["size"]).ok_or(CloudError::Retry)?
                        },
                        version: version(self.uc, &item),
                    };
                    self.hints.remember(
                        token,
                        &entry,
                        item["download_url"]
                            .as_str()
                            .and_then(|v| links::Signed::parse(v, &item)),
                    );
                    Ok(entry)
                })
                .collect()
        })
    }
    fn access<'a>(&'a self, token: &'a [u8], locator: &'a str) -> Remote<'a, Access> {
        Box::pin(async move {
            let mut api = Api::new(self.uc, token)?;
            let loc = Locator::parse(self.provider(), locator)?;
            let (file, stoken) = api.file(&loc).await?;
            let mut stable = version(self.uc, &file);
            let direct = if loc.share.is_empty() && stable.is_some() {
                true
            } else {
                let hint = self.hints.lookup(
                    token,
                    locator,
                    stable,
                    number(&file["size"]).ok_or(CloudError::Changed)?,
                    false,
                );
                match api.download(&loc, &file, &stoken, hint).await {
                    Ok(link) => {
                        stable = Some(link.version);
                        true
                    }
                    // 分享项已确认可访问，直链接口被拒时降级走临时转存。
                    Err(CloudError::DirectOnly | CloudError::Permission)
                        if !loc.share.is_empty() =>
                    {
                        false
                    }
                    Err(e) => return Err(e),
                }
            };
            Ok(Access {
                direct,
                version: stable.ok_or(CloudError::Changed)?,
                bytes: number(&file["size"]).ok_or(CloudError::Changed)?,
            })
        })
    }
    fn free_space<'a>(&'a self, token: &'a [u8]) -> Remote<'a, u64> {
        Box::pin(async move {
            let mut api = Api::new(self.uc, token)?;
            let info = api.call("member", &[], None).await?;
            number(&info["total_capacity"])
                .zip(number(&info["use_capacity"]).or_else(|| number(&info["used_capacity"])))
                .map(|(all, used)| all.saturating_sub(used))
                .ok_or(CloudError::Space)
        })
    }
    fn link<'a>(
        &'a self,
        token: &'a [u8],
        locator: &'a str,
        route: &'a Route,
    ) -> Remote<'a, CloudLink> {
        Box::pin(async move {
            let mut api = Api::new(self.uc, token)?;
            let mut loc = Locator::parse(self.provider(), locator)?;
            if let Route::Temporary(object) = route {
                let (parent, fid) = object.split_once(':').ok_or(CloudError::Review)?;
                loc = Locator {
                    parent: parent.into(),
                    fid: fid.into(),
                    share: String::new(),
                    code: String::new(),
                };
            }
            let (file, stoken) = api.file(&loc).await?;
            let hint = if matches!(route, Route::Direct) {
                self.hints.lookup(
                    token,
                    locator,
                    version(self.uc, &file),
                    number(&file["size"]).ok_or(CloudError::Changed)?,
                    true,
                )
            } else {
                None
            };
            api.download(&loc, &file, &stoken, hint).await
        })
    }
    fn create<'a>(
        &'a self,
        token: &'a [u8],
        locator: &'a str,
        intent: &'a CopyIntent,
    ) -> Remote<'a, CopyReceipt> {
        Box::pin(async move {
            let mut api = Api::new(self.uc, token)?;
            let loc = Locator::parse(self.provider(), locator)?;
            if loc.share.is_empty() {
                return Err(CloudError::Permission);
            }
            let (file, stoken) = api.file(&loc).await?;
            if version(self.uc, &file) != Some(intent.version)
                || number(&file["size"]) != Some(intent.bytes)
            {
                return Err(CloudError::Changed);
            }
            let fid_token = string(&file["share_fid_token"])?;
            let directory = json!({
                "pdir_fid":"0", "file_name":"", "dir_path":format!("/{}",intent.directory),
                "dir_init_lock":false
            });
            let folder = api.call("file", &[], Some(directory)).await?;
            let parent = string(&folder["fid"]).or_else(|_| string(&folder["file_id"]))?;
            let body = json!({
                "fid_list":[loc.fid], "fid_token_list":[fid_token], "to_pdir_fid":parent,
                "pwd_id":loc.share, "stoken":stoken, "pdir_fid":"0", "scene":"link"
            });
            let save = api
                .call("share/sharepage/save", &[("app", "clouddrive")], Some(body))
                .await?;
            let task = string(&save["task_id"])?;
            for attempt in 0..15 {
                let data = api
                    .call(
                        "task",
                        &[("task_id", &task), ("retry_index", &attempt.to_string())],
                        None,
                    )
                    .await?;
                if number(&data["status"]) == Some(2) {
                    let fid = string(&data["save_as"]["save_as_top_fids"][0])?;
                    return api.copy(intent, &format!("{parent}:{fid}")).await;
                }
                if number(&data["failed_code"]).is_some_and(|n| n != 0) {
                    return Err(CloudError::Review);
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(CloudError::Retry)
        })
    }
    fn lookup<'a>(
        &'a self,
        token: &'a [u8],
        intent: &'a CopyIntent,
        object: Option<&'a str>,
    ) -> Remote<'a, Lookup> {
        Box::pin(async move {
            // 缺失创建回执时，原路径消失或无权查询都不能证明副本不存在。
            let id = object.ok_or(CloudError::Review)?;
            Api::new(self.uc, token)?
                .copy(intent, id)
                .await
                .map(Lookup::Found)
        })
    }
    fn remove_if_owned<'a>(&'a self, _: &'a [u8], _: &'a CopyReceipt) -> Remote<'a, ()> {
        // 夸克删除接口只接受 fid，无法携带目录与版本前置条件。
        Box::pin(async { Err(CloudError::Review) })
    }
}

impl CloudService {
    pub async fn uc_login(&self, cookies: BTreeMap<String, String>) -> Outcome<()> {
        let mut api = Api::new(true, &[])?;
        api.cookies = cookies;
        let login = remote(Box::pin(api.account(None))).await?;
        let _guard = self.operations.lock().await;
        self.save_login(Provider::Uc, login).await
    }
    pub async fn quark_login(&self, challenge: Option<String>) -> Outcome<Value> {
        let drive = self.quark.as_ref().ok_or(CloudError::Unavailable)?;
        let mut pending = drive.pending.lock().await;
        let mut api = Api::new(false, &[])?;
        let params = [("client_id", "532"), ("v", "1.2")];
        if let Some(id) = challenge {
            let current = pending
                .as_ref()
                .filter(|c| c.id == id && c.start.elapsed() < Duration::from_secs(180))
                .ok_or(CloudError::LoginRequired)?;
            let request = api
                .client
                .get(format!("{CAS}getServiceTicketByQrcodeToken"))
                .query(&params)
                .query(&[("token", &current.token), ("request_id", &current.id)]);
            let status = tokio::time::timeout(Duration::from_secs(30), api.send(request))
                .await
                .map_err(|_| CloudError::Retry)??;
            // 50004001 为未扫码，50004003 为已扫码待手机端确认，均应继续轮询。
            if matches!(number(&status["status"]), Some(50004001 | 50004003)) {
                return Ok(json!({"state":"waiting"}));
            }
            if number(&status["status"]) == Some(50004002) {
                *pending = None;
                return Err(CloudError::LoginRequired);
            }
            if number(&status["status"]) != Some(2000000) {
                return Err(CloudError::Retry);
            }
            let Ok(ticket) = string(&status["data"]["members"]["service_ticket"]) else {
                return Ok(json!({"state":"waiting"}));
            };
            *pending = None;
            let login = tokio::time::timeout(Duration::from_secs(30), api.account(Some(&ticket)))
                .await
                .map_err(|_| CloudError::Retry)??;
            let _guard = self.operations.lock().await;
            self.save_login(Provider::Quark, login).await?;
            return Ok(json!({"state":"done"}));
        }
        *pending = None;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let request = api
            .client
            .get(format!("{CAS}getTokenForQrcodeLogin"))
            .query(&params)
            .query(&[("request_id", &id)]);
        let response = tokio::time::timeout(Duration::from_secs(30), api.send(request))
            .await
            .map_err(|_| CloudError::Retry)??;
        if number(&response["status"]) != Some(2000000) {
            return Err(CloudError::Retry);
        }
        let token = string(&response["data"]["members"]["token"])?;
        let url = Url::parse_with_params(
            "https://su.quark.cn/4_eMHBJ",
            &[
                ("token", token.as_str()),
                ("client_id", "532"),
                ("ssb", "weblogin"),
                ("uc_param_str", ""),
                (
                    "uc_biz_str",
                    "S:custom|OPT:SAREA@0|OPT:IMMERSIVE@1|OPT:BACK_BTN_STYLE@0",
                ),
            ],
        )
        .map_err(|_| CloudError::Retry)?;
        let bits = super::qr_bits(url.as_str())?;
        *pending = Some(Challenge {
            id: id.clone(),
            token,
            start: Instant::now(),
        });
        Ok(json!({"state":"scan","id":id,"bits":bits}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_code_and_personal_root() {
        let root = |text: &str, code: &str| locator::root(Provider::Quark, text, code);
        for (text, code, expected) in [
            (
                "我分享了文件\nhttps://pan.quark.cn/s/key-1\n提取码：aB23",
                "",
                "aB23",
            ),
            ("https://pan.quark.cn/s/key-1?pwd=A123", "", "A123"),
            ("https://pan.quark.cn/s/key-1?pwd=A123", "bc45", "bc45"),
        ] {
            let loc = Locator::parse(Provider::Quark, &root(text, code).unwrap()).unwrap();
            assert_eq!(loc.share, "key-1");
            assert_eq!(loc.code, expected);
        }
        assert!(root("https://pan.quark.cn.invalid/s/key-1", "").is_err());
        assert!(Locator::parse(Provider::Quark, &root("", "").unwrap())
            .unwrap()
            .share
            .is_empty());
    }

    #[test]
    fn link_metadata_can_prove_version_but_not_override_conflicting_listing() {
        let loc = Locator {
            share: String::new(),
            code: String::new(),
            parent: "0".into(),
            fid: "f".into(),
        };
        let file = json!({"fid":"f","size":"8"});
        let result = json!({"fid":"f","size":8,"md5":"a".repeat(32),"download_url":"https://example.invalid/f"});
        let link = Api::parse_download(false, &loc, &file, &json!({"files":[result]})).unwrap();
        assert_eq!(Some(link.version), version(false, &result));
        for bad in [json!({"size":9}), json!({"size":8,"md5":"b".repeat(32)})] {
            assert!(matches!(
                Api::parse_download(false, &loc, &bad, &result),
                Err(CloudError::Changed)
            ));
        }
        assert!(matches!(
            Api::parse_download(false, &loc, &file, &file),
            Err(CloudError::Changed)
        ));
    }

    #[tokio::test]
    async fn quark_scan_waits_on_scanned_state_and_uses_uid_cookie_fallback() {
        use crate::metadata::MetadataStore;

        let dir = tempfile::tempdir().unwrap();
        let store = MetadataStore::open(dir.path().join("data-v2")).unwrap();
        let service = CloudService::desktop(store.client());
        let mut polls = 0u8;
        provider_tests::with_handler(
            Box::new(move |request| {
                let mut response = http::Response::builder().status(200);
                let body = match (request.url().host_str(), request.url().path()) {
                    (Some("uop.quark.cn"), "/cas/ajax/getTokenForQrcodeLogin") => {
                        json!({"status": 2000000, "data": {"members": {"token": "qr-tok"}}})
                    }
                    (Some("uop.quark.cn"), "/cas/ajax/getServiceTicketByQrcodeToken") => {
                        polls += 1;
                        match polls {
                            1 => json!({"status": 50004001, "message": "Query result is empty"}),
                            2 => json!({"status": 50004003, "message": "Scanned waiting confirm"}),
                            3 => json!({"status": 2000000, "data": {"members": {"service_ticket": "st-1"}}}),
                            4 => json!({"status": 50004002, "message": "Token Not Found"}),
                            _ => panic!("unexpected poll"),
                        }
                    }
                    (Some("pan.quark.cn"), "/account/info") => {
                        if request.url().query().unwrap_or_default().contains("st=st-1") {
                            response = response
                                .header("set-cookie", "__pus=pus-1; Path=/; Domain=.quark.cn; HttpOnly")
                                .header("set-cookie", "__uid=uid-42; Path=/; Domain=.quark.cn");
                        }
                        // 真实夸克 account/info 的 data 常只含昵称和头像，不含 id/uid 字段。
                        json!({"success": true, "code": "OK", "data": {"nickname": "夸克测试", "avatarUri": "https://example.invalid/a.png"}})
                    }
                    (Some("drive-pc.quark.cn"), "/1/clouddrive/config") => {
                        assert!(request.headers()["cookie"].to_str().unwrap().contains("__pus=pus-1"));
                        response = response
                            .header("set-cookie", "__puus=puus-1; Path=/; Domain=.quark.cn; HttpOnly");
                        json!({"status": 200, "code": 0, "data": {"ok": true}})
                    }
                    (Some("drive-pc.quark.cn"), "/1/clouddrive/member") => {
                        let cookie = request.headers()["cookie"].to_str().unwrap();
                        assert!(cookie.contains("__pus=pus-1") && cookie.contains("__puus=puus-1"));
                        json!({"status": 200, "code": 0, "data": {"total_capacity": 100, "use_capacity": 10}})
                    }
                    _ => panic!("unexpected request: {}", request.url()),
                };
                response.body(body.to_string().into_bytes()).unwrap().into()
            }),
            async {
                let scan = service.quark_login(None).await.unwrap();
                let id = string(&scan["id"]).unwrap();
                assert_eq!(scan["state"], "scan");
                assert_eq!(service.quark_login(Some(id.clone())).await.unwrap(), json!({"state": "waiting"}));
                assert_eq!(service.quark_login(Some(id.clone())).await.unwrap(), json!({"state": "waiting"}));
                assert_eq!(service.quark_login(Some(id.clone())).await.unwrap(), json!({"state": "done"}));
                assert_eq!(service.quark_login(Some(id)).await, Err(CloudError::LoginRequired));

                let panel = service.panel(0).await.unwrap();
                assert_eq!(panel.accounts.len(), 1);
                assert_eq!(panel.accounts[0].id, Provider::Quark.account("uid-42"));
                assert_eq!(panel.accounts[0].name, "夸克测试");

                // 续期后 uid 必须保持与初次登录完全一致。
                let token = json!({"__pus": "pus-1", "__uid": "uid-42", "__puus": "old"}).to_string();
                let renewed = Quark::default().renew(token.as_bytes()).await.unwrap();
                assert_eq!(renewed.uid, "uid-42");

                // 50004002 过期应清空会话并返回 LoginRequired。
                let second = service.quark_login(None).await.unwrap();
                let id2 = string(&second["id"]).unwrap();
                assert_eq!(service.quark_login(Some(id2.clone())).await, Err(CloudError::LoginRequired));
                assert_eq!(service.quark_login(Some(id2)).await, Err(CloudError::LoginRequired));
            },
        )
        .await;
    }

    #[tokio::test]
    async fn uc_login_fetches_puus_via_config_and_uses_uid_cookie() {
        use crate::metadata::MetadataStore;

        let dir = tempfile::tempdir().unwrap();
        let store = MetadataStore::open(dir.path().join("data-v2")).unwrap();
        let service = CloudService::desktop(store.client());
        provider_tests::with_handler(
            Box::new(move |request| {
                let mut response = http::Response::builder().status(200);
                let body = match (request.url().host_str(), request.url().path()) {
                    (Some("drive.uc.cn"), "/account/info") => {
                        json!({"success": true, "code": "OK", "data": {"nickname": "UC测试"}})
                    }
                    (Some("pc-api.uc.cn"), "/1/clouddrive/config") => {
                        response = response
                            .header("set-cookie", "__puus=uc-puus-1; Path=/; Domain=.uc.cn; HttpOnly");
                        json!({"status": 200, "code": 0, "data": {"ok": true}})
                    }
                    (Some("pc-api.uc.cn"), "/1/clouddrive/member") => {
                        let cookie = request.headers()["cookie"].to_str().unwrap();
                        assert!(cookie.contains("__pus=uc-pus-1") && cookie.contains("__puus=uc-puus-1"));
                        json!({"status": 200, "code": 0, "data": {"total_capacity": 100, "use_capacity": 5}})
                    }
                    _ => panic!("unexpected request: {}", request.url()),
                };
                response.body(body.to_string().into_bytes()).unwrap().into()
            }),
            async {
                let cookies = BTreeMap::from([
                    ("__pus".into(), "uc-pus-1".into()),
                    ("__uid".into(), "uc-uid-9".into()),
                ]);
                service.uc_login(cookies).await.unwrap();
                let panel = service.panel(0).await.unwrap();
                assert_eq!(panel.accounts.len(), 1);
                assert_eq!(panel.accounts[0].id, Provider::Uc.account("uc-uid-9"));
                assert_eq!(panel.accounts[0].name, "UC测试");
            },
        )
        .await;
    }

    #[tokio::test]
    async fn quark_download_uses_desktop_ua_base64_md5_and_scoped_puus_cookie() {
        let hex_md5 = "0123456789abcdef0123456789abcdef";
        let raw_md5: Vec<u8> = (0..16)
            .map(|i| u8::from_str_radix(&hex_md5[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        let b64_md5 = STANDARD.encode(raw_md5);
        assert_eq!(
            version(false, &json!({"md5": b64_md5})),
            version(false, &json!({"md5": hex_md5}))
        );

        let token = json!({"__pus": "secret-pus", "__puus": "short-puus"}).to_string();
        let locator = Locator {
            share: String::new(),
            code: String::new(),
            parent: "dir-1".into(),
            fid: "fid-1".into(),
        }
        .encode(Provider::Quark)
        .unwrap();
        let drive = Quark::default();
        provider_tests::with_handler(
            Box::new(move |request| {
                assert_eq!(request.headers()["user-agent"], QUARK_UA);
                let body = match request.url().path() {
                    "/1/clouddrive/file/sort" => json!({
                        "status": 200,
                        "code": 0,
                        "data": {"list": [{"fid": "fid-1", "file_name": "big.mkv", "dir": false, "size": 4_724_464_025u64}]}
                    }),
                    "/1/clouddrive/file/download" => {
                        assert_eq!(request.headers()["origin"], "https://pan.quark.cn");
                        json!({
                            "status": 200,
                            "code": 0,
                            "data": [{
                                "fid": "fid-1",
                                "size": 4_724_464_025u64,
                                "md5": b64_md5,
                                "download_url": "https://dl-pc-zb.pds.quark.cn/download/big.mkv"
                            }]
                        })
                    }
                    other => panic!("unexpected path: {other}"),
                };
                http::Response::builder()
                    .status(200)
                    .body(body.to_string().into_bytes())
                    .unwrap()
                    .into()
            }),
            async {
                let link = drive
                    .link(token.as_bytes(), &locator, &Route::Direct)
                    .await
                    .unwrap();
                assert_eq!(link.user_agent, Some(QUARK_UA));
                assert_eq!(link.cookie.as_deref(), Some("__puus=short-puus"));
                assert_eq!(link.referer, PAN);
                assert_eq!(Some(link.version), version(false, &json!({"md5": hex_md5})));
            },
        )
        .await;
    }
}
