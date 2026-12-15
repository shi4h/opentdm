use super::*;
use crate::{
    files::{DirectoryIdentity, TargetDirectory},
    tasks::{self, prepare, ErrorCode, ServiceError, TaskClient},
};
use opentdm_engine::http;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowseRequest {
    pub account: String,
    pub text: String,
    pub code: String,
    pub folder: Option<String>,
    pub recursive: bool,
}
#[derive(Clone, Serialize)]
pub struct CloudItem {
    pub id: String,
    pub path: Vec<String>,
    pub folder: bool,
    pub bytes: u64,
    #[serde(skip)]
    pub locator: String,
    #[serde(skip)]
    pub version: Option<[u8; 32]>,
}
#[derive(Serialize)]
pub struct Listing {
    pub group: String,
    pub items: Vec<CloudItem>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub group: String,
    pub ids: Vec<String>,
    pub directory: PathBuf,
    pub strategy: Strategy,
}
#[derive(Serialize)]
pub struct Submitted {
    pub item: String,
    pub task: Option<String>,
    pub duplicate: bool,
    pub error: Option<ErrorCode>,
}
#[derive(Default)]
pub(super) struct Browser {
    provider: Option<Provider>,
    account: String,
    group: String,
    items: HashMap<String, CloudItem>,
    root: String,
    selection: Option<(HashSet<String>, PathBuf, Strategy)>,
}
#[derive(Clone)]
pub(crate) struct Binding {
    provider: Provider,
    account: String,
    group: String,
    strategy: Strategy,
    locator: String,
    pub version: [u8; 32],
    pub bytes: u64,
    pub target: DirectoryIdentity,
}
impl Binding {
    // 提取码与固定文件定位按任务密封。分组和策略可离线读取，恢复时一起认证。
    pub(crate) fn seal(&self, db: &Connection, id: &str) -> Result<String> {
        let strategy = match self.strategy {
            Strategy::Smart => "smart",
            Strategy::Temporary => "temporary",
            Strategy::DirectOnly => "direct",
        };
        let prefix = format!(
            "cloud-v1:{}:{}:{strategy}",
            self.provider.name(),
            self.group
        );
        let cipher = Vault::Cloud.seal(db, &format!("{id}:{prefix}"), self.locator.as_bytes())?;
        let encoded: String = cipher.iter().map(|b| format!("{b:02x}")).collect();
        let value = format!("{prefix}:{encoded}");
        if value.len() > 8192 {
            return Err(Error::InvalidInput);
        }
        Ok(value)
    }
    pub(crate) fn provider(locator: &str) -> Option<Provider> {
        Provider::parse(locator.strip_prefix("cloud-v1:")?.split_once(':')?.0)
    }
    pub(crate) fn group(locator: &str) -> Option<String> {
        Self::provider(locator)?;
        let group = locator.split(':').nth(2)?;
        (group.len() == 32 && valid_id(group)).then(|| group.to_owned())
    }
    pub(crate) fn insert(&self, db: &Connection, id: &str) -> Result<()> {
        let inserted = db.execute(
            "INSERT INTO cloud_bindings(task_id,account,submission)
             SELECT ?1,id,?3 FROM cloud_accounts WHERE id=?2 AND provider=?4 AND NOT expired",
            params![id, self.account, self.group, self.provider.name()],
        )?;
        if inserted != 1 {
            return Err(Error::CredentialUnavailable);
        }
        Ok(())
    }
}
impl CloudService {
    pub(super) async fn open_locator(&self, row: &super::super::TaskRow) -> Outcome<String> {
        let value = row.source_locator.clone();
        if Binding::group(&value).is_none() {
            return Ok(value);
        }
        let id = row.id.clone();
        self.query(move |db| {
            let (prefix, hex) = value.rsplit_once(':').ok_or(Error::InvalidInput)?;
            if !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::InvalidInput);
            }
            let cipher = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| Error::InvalidInput))
                .collect::<Result<Vec<_>>>()?;
            String::from_utf8(Vault::Cloud.open(db, &format!("{id}:{prefix}"), cipher)?)
                .map_err(|_| Error::InvalidInput)
        })
        .await
    }
    async fn inspect(&self, account: &str, item: &mut CloudItem) -> tasks::Result<bool> {
        let _guard = self.operations.lock().await;
        let locator = item.locator.clone();
        let access = self
            .authenticated(account, move |drive, token| {
                let locator = locator.clone();
                Box::pin(async move { drive.access(token, &locator).await })
            })
            .await
            .map_err(cloud_error)?;
        if access.bytes != item.bytes || item.version.is_some_and(|v| v != access.version) {
            return Err(ServiceError::new(ErrorCode::SourceChanged));
        }
        item.version = Some(access.version);
        Ok(access.direct)
    }
    async fn account_provider(&self, account: &str) -> Outcome<Provider> {
        let account = account.to_owned();
        let name = self
            .query(move |db| {
                Ok(db
                    .query_row(
                        "SELECT provider FROM cloud_accounts WHERE id=?1 AND NOT expired",
                        [account],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?)
            })
            .await?;
        Ok(self
            .drive(&name.ok_or(CloudError::LoginRequired)?)?
            .provider())
    }
    pub async fn browse(&self, request: BrowseRequest) -> Outcome<Listing> {
        let mut browser = self.browser.lock().await;
        let account = request.account;
        let provider = self.account_provider(&account).await?;
        let (root, path) = match request.folder {
            None => {
                let root = locator::root(provider, &request.text, &request.code)?;
                *browser = Browser {
                    provider: Some(provider),
                    account: account.clone(),
                    group: uuid::Uuid::new_v4().simple().to_string(),
                    root: root.clone(),
                    ..Default::default()
                };
                (root, Vec::new())
            }
            Some(id) if account == browser.account && browser.selection.is_none() => {
                if id.is_empty() {
                    (browser.root.clone(), Vec::new())
                } else {
                    let item = browser
                        .items
                        .get(&id)
                        .filter(|i| i.folder)
                        .ok_or(Error::InvalidInput)?;
                    (item.locator.clone(), item.path.clone())
                }
            }
            _ => return Err(Error::InvalidState.into()),
        };
        let mut queue = VecDeque::from([(root, path)]);
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        while let Some((folder, path)) = queue.pop_front() {
            let visit_key = Locator::parse(provider, &folder)
                .map(|loc| format!("{}:{}", loc.share, loc.fid))
                .unwrap_or_else(|_| folder.clone());
            if path.len() > 64 || !seen.insert(visit_key) {
                return Err(Error::InvalidInput.into());
            }
            let _guard = self.operations.lock().await;
            let children = self
                .authenticated(&account, move |drive, token| {
                    let folder = folder.clone();
                    Box::pin(async move {
                        if drive.provider() != provider {
                            return Err(CloudError::Permission);
                        }
                        drive.list(token, &folder).await
                    })
                })
                .await?;
            for mut item in children {
                if item.path.len() != 1
                    || !valid_text(&item.path[0], 1024)
                    || item.bytes > http::MAX_BYTES
                {
                    return Err(Error::InvalidInput.into());
                }
                item.path.splice(0..0, path.clone());
                item.id = format!(
                    "{:x}",
                    Sha256::digest(format!("{}:{}", browser.group, item.locator))
                );
                if request.recursive && item.folder {
                    queue.push_back((item.locator.clone(), item.path.clone()));
                }
                if (!browser.items.contains_key(&item.id) && browser.items.len() >= 20000)
                    || items.len() >= 20000
                {
                    return Err(Error::Capacity.into());
                }
                browser.items.insert(item.id.clone(), item.clone());
                items.push(item);
            }
        }
        Ok(Listing {
            group: browser.group.clone(),
            items,
        })
    }
    pub(crate) async fn source(
        &self,
        row: &super::super::TaskRow,
        engine: &http::HttpEngine,
        cancel: &http::CancellationToken,
    ) -> tasks::Result<http::Source> {
        let strategy = match row.source_locator.split(':').nth(3) {
            Some("smart") => Strategy::Smart,
            Some("direct") => Strategy::DirectOnly,
            Some("temporary") => Strategy::Temporary,
            _ => return Err(ServiceError::new(ErrorCode::InvalidMetadata)),
        };
        let task = TaskVersion {
            task_id: row.id.clone(),
            generation: row.generation,
        };
        let route = tokio::select! {
            _=cancel.cancelled()=>return Err(ServiceError::new(ErrorCode::Cancelled)),
            result=self.prepare(task,strategy)=>result.map_err(cloud_error)?,
        };
        let locator = self.open_locator(row).await.map_err(cloud_error)?;
        let id = row.id.clone();
        let service = self.clone();
        let resolve: http::CloudResolver = Arc::new(move || {
            let (service, id, locator, route) =
                (service.clone(), id.clone(), locator.clone(), route.clone());
            Box::pin(async move {
                let _guard = service.operations.lock().await;
                let account = service
                    .query(move |db| {
                        Ok(db.query_row(
                            "SELECT account FROM cloud_bindings WHERE task_id=?1",
                            [id],
                            |r| r.get::<_, String>(0),
                        )?)
                    })
                    .await
                    .map_err(|_| http::Failure::CredentialUnavailable)?;
                service
                    .authenticated(&account, move |drive, token| {
                        let (locator, route) = (locator.clone(), route.clone());
                        Box::pin(async move { drive.link(token, &locator, &route).await })
                    })
                    .await
                    .map_err(|e| match e {
                        CloudError::Changed => http::Failure::SourceChanged,
                        CloudError::LoginRequired => http::Failure::CredentialUnavailable,
                        CloudError::Permission => http::Failure::Forbidden,
                        _ => http::Failure::AddressExpired,
                    })
            })
        });
        engine
            .probe_cloud(resolve, row.source_identity, row.total, cancel)
            .await
            .map_err(prepare::http_error)
    }
}
fn cloud_error(error: CloudError) -> ServiceError {
    ServiceError::new(match error {
        CloudError::Changed | CloudError::Review => ErrorCode::SourceChanged,
        CloudError::Space => ErrorCode::CloudSpace,
        CloudError::Consent => ErrorCode::CloudConsent,
        CloudError::DirectOnly => ErrorCode::CloudDirect,
        CloudError::LoginRequired => ErrorCode::CloudLogin,
        CloudError::Permission => ErrorCode::Forbidden,
        CloudError::Storage(e) => return e.into(),
        _ => ErrorCode::Network,
    })
}

impl TaskClient {
    pub async fn submit_cloud(&self, request: Selection) -> Outcome<Vec<Submitted>> {
        let mut browser = self.cloud.browser.lock().await;
        let account = browser.account.clone();
        let provider = browser.provider.ok_or(Error::InvalidState)?;
        let personal = Locator::parse(provider, &browser.root)?.share.is_empty();
        let strategy = if personal {
            Strategy::DirectOnly
        } else {
            request.strategy
        };
        if request.group != browser.group
            || !request.directory.is_absolute()
            || request.ids.is_empty()
            || request.ids.len() > 10000
        {
            return Err(Error::InvalidInput.into());
        }
        let ids: HashSet<_> = request.ids.iter().cloned().collect();
        if ids.len() != request.ids.len()
            || !ids
                .iter()
                .all(|id| browser.items.get(id).is_some_and(|i| !i.folder))
            || browser
                .selection
                .as_ref()
                .is_some_and(|(allowed, dir, strategy)| {
                    !ids.is_subset(allowed)
                        || dir != &request.directory
                        || strategy != &request.strategy
                })
        {
            return Err(Error::InvalidInput.into());
        }
        let root = request.directory.clone();
        let (target, mut free) = tokio::task::spawn_blocking(move || {
            let target = TargetDirectory::open(&root).map_err(|_| Error::InvalidInput)?;
            let free = target.available_bytes().ok_or(Error::InvalidInput)?;
            Ok::<_, Error>((target, free))
        })
        .await
        .map_err(|_| Error::InvalidState)??;
        browser
            .selection
            .get_or_insert((ids, request.directory.clone(), request.strategy));
        let mut slots = self
            .cloud
            .query(|db| {
                Ok(10000u32.saturating_sub(db.query_row(
                    "SELECT (SELECT count(*) FROM tasks)+(SELECT count(*) FROM bt_tasks)",
                    [],
                    |r| r.get::<_, u32>(0),
                )?))
            })
            .await?;
        let key = account.clone();
        let direct_only = strategy == Strategy::DirectOnly
            || self
                .cloud
                .query(move |db| {
                    Ok(db.query_row(
                "SELECT EXISTS (SELECT 1 FROM cloud_accounts WHERE id=?1 AND policy='direct')",
                [key],
                |r| r.get(0),
            )?)
                })
                .await?;
        let mut results = Vec::new();
        for batch in request.ids.chunks(100) {
            for id in batch {
                let item = browser.items.get_mut(id).ok_or(Error::InvalidInput)?;
                let result = async {
                    let checked = if item.version.is_none() {
                        Some(self.cloud.inspect(&account, item).await?)
                    } else {
                        None
                    };
                    let version = item
                        .version
                        .ok_or(ServiceError::new(ErrorCode::SourceChanged))?;
                    let payload = serde_json::to_vec(&(
                        &account,
                        &request.directory,
                        &item.path,
                        version,
                        item.bytes,
                        request.strategy,
                    ))
                    .map_err(|_| ServiceError::new(ErrorCode::InvalidInput))?;
                    let fingerprint = Sha256::digest(payload).into();
                    let key = format!("cloud_{id}");
                    if let Some(previous) = self
                        .cloud
                        .db
                        .lookup_submission(key.clone(), fingerprint)?
                        .resolve()
                        .await?
                    {
                        return match previous {
                            Acceptance::Accepted(id) | Acceptance::Existing(id) => {
                                Ok(tasks::AddResult {
                                    id,
                                    duplicate: true,
                                })
                            }
                            Acceptance::Deleted(_) => Err(ServiceError::new(ErrorCode::Deleted)),
                        };
                    }
                    if slots == 0 {
                        return Err(ServiceError::new(ErrorCode::Capacity));
                    }
                    if item.bytes > free {
                        return Err(ServiceError::new(ErrorCode::DiskSpace));
                    }
                    // 重放先读回执。新分享项在创建本地子目录和任务之前逐项检查免转存能力。
                    if direct_only && !personal {
                        if strategy == Strategy::Temporary {
                            return Err(ServiceError::new(ErrorCode::CloudDirect));
                        }
                        let direct = match checked {
                            Some(value) => value,
                            None => self.cloud.inspect(&account, item).await?,
                        };
                        if !direct {
                            return Err(ServiceError::new(ErrorCode::CloudDirect));
                        }
                    }
                    let mut directory = request.directory.clone();
                    let mut path = item.path.clone();
                    let filename = path
                        .pop()
                        .ok_or(ServiceError::new(ErrorCode::InvalidInput))?;
                    let root = target.clone();
                    let checked = filename.clone();
                    let (directory, identity) = tokio::task::spawn_blocking(move || {
                        let mut parent = root;
                        for part in &path {
                            parent.check_name(part)?;
                        }
                        parent.check_name(&checked)?;
                        let mut created = Vec::new();
                        for part in path {
                            let next = match parent.child_directory(&part, false) {
                                Err(crate::files::Error::Io {
                                    kind: std::io::ErrorKind::NotFound,
                                    ..
                                }) => {
                                    let child = parent.child_directory(&part, true)?;
                                    created.push((parent.clone(), part.clone(), child.identity().clone()));
                                    child
                                }
                                result => result?,
                            };
                            parent = next;
                            directory.push(part);
                        }
                        if let Err(error) = parent.ensure_target_available(&checked) {
                            drop(parent);
                            for (owner, name, id) in created.into_iter().rev() {
                                let _ = owner.remove_owned_directory(&name, &id);
                            }
                            return Err(error);
                        }
                        Ok::<_, crate::files::Error>((directory, parent.identity().clone()))
                    })
                    .await
                    .map_err(|_| ServiceError::new(ErrorCode::Internal))?
                    .map_err(prepare::file_error)?;
                    let binding = Binding {
                        provider,
                        account: account.clone(),
                        group: request.group.clone(),
                        strategy,
                        locator: item.locator.clone(),
                        version,
                        bytes: item.bytes,
                        target: identity,
                    };
                    self.add_cloud(prepare::ValidatedAdd {
                        key,
                        url: String::new(),
                        directory,
                        filename: Some(filename),
                        connections: 48,
                        fingerprint,
                        cloud: Some(Box::new(binding)),
                    })
                    .await
                }
                .await;
                if result
                    .as_ref()
                    .is_err_and(|e| e.code == ErrorCode::ResultUnknown)
                {
                    return Err(Error::ResultUnknown.into());
                }
                if matches!(&result,Ok(add) if !add.duplicate) {
                    slots -= 1;
                    free -= item.bytes;
                }
                results.push(Submitted {
                    item: id.clone(),
                    task: result.as_ref().ok().map(|a| a.id.clone()),
                    duplicate: result.as_ref().is_ok_and(|a| a.duplicate),
                    error: result.err().map(|e| e.code),
                });
            }
        }
        Ok(results)
    }
}
