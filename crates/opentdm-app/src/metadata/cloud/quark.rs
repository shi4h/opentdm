//! 夸克、UC 控制面。只向固定的官方接口发送账号 Cookie，下载面只接收短期签名地址。
use super::locator::Locator;
use super::*;
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Instant};

const PAN: &str = "https://pan.quark.cn/";
const API: &str = "https://drive-pc.quark.cn/1/clouddrive/";
const CAS: &str = "https://uop.quark.cn/cas/ajax/";
const UC: &str = "https://drive.uc.cn/";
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
fn version(uc: bool, item: &Value) -> Option<[u8; 32]> {
    for (algorithm, len) in [("md5", 32), ("sha1", 40), ("sha256", 64)] {
        for key in [algorithm, &format!("file_{algorithm}")] {
            let Some(hash) = item[key].as_str() else {
                continue;
            };
            if hash.len() == len
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && !hash.bytes().all(|b| b == b'0')
            {
                return Some(
                    Sha256::digest(format!(
                        "{}:{algorithm}:{}",
                        if uc { "uc" } else { "quark" },
                        hash.to_ascii_lowercase()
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
            .user_agent("OpenTDM/2")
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
    async fn send(&mut self, request: reqwest::RequestBuilder) -> Outcome<Value> {
        let cookie = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        let mut request = request.header("Referer", if self.uc { UC } else { PAN });
        if self.uc {
            if let Some(csrf) = self
                .cookies
                .get("ctoken")
                .or_else(|| self.cookies.get("csrf"))
            {
                request = request.header("x-csrf-token", csrf);
            }
        }
        let mut response = super::send_request(request.header("Cookie", cookie)).await?;
        match response.status().as_u16() {
            200 => (),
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
                if matches!(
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
                ) {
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
                        ("uc_param_str", ""),
                    ])
                    .query(params),
            )
            .await?;
        match (number(&result["status"]), number(&result["code"])) {
            (Some(401 | 412), _) => Err(CloudError::LoginRequired),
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
        let uid = ["id", "account_id", "uid", "user_id", "uc_id"]
            .iter()
            .find_map(|key| string(&data[*key]).ok())
            .ok_or(CloudError::LoginRequired)?;
        if ticket.is_some() || self.uc {
            self.call("member", &[], None).await?;
        }
        if self.cookies.get("__pus").is_none_or(String::is_empty)
            || (self.uc && self.cookies.get("__puus").is_none_or(String::is_empty))
        {
            return Err(CloudError::LoginRequired);
        }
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
                url,
                version,
                size,
                referer: if self.uc { UC } else { PAN },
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
        if self.uc {
            link.referer = UC;
        }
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
            let free = if loc.share.is_empty() {
                None
            } else {
                let info = match api.call("member", &[], None).await {
                    Ok(info) => info,
                    Err(e @ (CloudError::LoginRequired | CloudError::Retry)) => return Err(e),
                    Err(_) => Value::Null,
                };
                number(&info["total_capacity"])
                    .zip(number(&info["use_capacity"]).or_else(|| number(&info["used_capacity"])))
                    .map(|(all, used)| all.saturating_sub(used))
            };
            Ok(Access {
                direct,
                free,
                version: stable.ok_or(CloudError::Changed)?,
                bytes: number(&file["size"]).ok_or(CloudError::Changed)?,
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
            let mut api = Api::new(self.uc, token)?;
            if let Some(expected) = object {
                return api.copy(intent, expected).await.map(Lookup::Found);
            }
            // 未收到创建回执时先确认专用中转目录是否尚未创建，避免转存中断永久锁死任务。
            match api
                .call(
                    "file/info/path_list",
                    &[],
                    Some(json!({"file_path":[format!("/{}",intent.directory)],"namespace":"0"})),
                )
                .await
            {
                Ok(data) if data.as_array().is_some_and(Vec::is_empty) => Ok(Lookup::Absent),
                Ok(_) => Err(CloudError::Review),
                Err(CloudError::Permission) => Ok(Lookup::Absent),
                Err(e) => Err(e),
            }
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
                .query(&[("token", &current.token)]);
            let status = tokio::time::timeout(Duration::from_secs(30), api.send(request))
                .await
                .map_err(|_| CloudError::Retry)??;
            if number(&status["status"]) == Some(50004001) {
                return Ok(json!({"state":"waiting"}));
            }
            if matches!(number(&status["status"]), Some(50004002 | 50004003)) {
                *pending = None;
                return Err(CloudError::LoginRequired);
            }
            if number(&status["status"]) != Some(2000000) {
                return Err(CloudError::Retry);
            }
            if status["data"]["members"]["service_ticket"].is_null() {
                return Ok(json!({"state":"waiting"}));
            }
            let ticket = string(&status["data"]["members"]["service_ticket"])?;
            *pending = None;
            let login =
                tokio::time::timeout(Duration::from_secs(30), api.account(Some(&ticket)))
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
}
