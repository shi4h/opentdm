use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Strategy {
    DirectOnly,
    Smart,
    Temporary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Direct,
    Temporary(String),
}

/// id 是每次写入前生成并持久化的幂等键。目录由应用指定，不能用文件名推断归属。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyIntent {
    pub id: String,
    pub account: String,
    pub directory: String,
    pub version: [u8; 32],
    pub bytes: u64,
}

/// 适配器由服务端创建记录还原全部字段，返回已有对象或无法证明归属时必须拒绝。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyReceipt {
    pub intent: CopyIntent,
    pub object_id: String,
    pub created: bool,
}

pub enum Lookup {
    Found(CopyReceipt),
    /// 已确认操作终结且没有副本。异步处理中、无权限或仅原路径缺失应返回错误。
    Absent,
}

struct Record {
    intent: CopyIntent,
    object: Option<String>,
    released: bool,
    authorized: bool,
    review: bool,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

impl CloudService {
    /// 只为已绑定且版本复核通过的任务取链。已有意图先查原操作，避免再次写入。
    pub async fn prepare(&self, task: TaskVersion, strategy: Strategy) -> Outcome<Route> {
        let _guard = self.operations.lock().await;
        let key = task.task_id.clone();
        let (row, account, existing, policy, allowed) = self.query(move |db| {
            let row = super::super::lifecycle::row(db, &key)?;
            if row.generation != task.generation || !matches!(
                row.state.as_str(), "paused" | "failed" | "queued" | "downloading"
            ) {
                return Err(Error::InvalidState);
            }
            let (account, existing, policy, allowed) = db.query_row(
                "SELECT b.account,c.id,a.policy, a.policy='always' OR EXISTS(
                    SELECT 1 FROM cloud_grants WHERE account=b.account AND scope IN ('',b.submission))
                 FROM cloud_bindings b LEFT JOIN cloud_accounts a ON a.id=b.account
                 LEFT JOIN cloud_copies c ON c.task_id=b.task_id AND NOT c.released
                 WHERE b.task_id=?1",
                [key],
                |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<bool>>(3)?,
                )),
            ).optional()?.ok_or(Error::InvalidState)?;
            Ok((row, account, existing, policy, allowed))
        }).await?;
        let policy = policy.ok_or(CloudError::LoginRequired)?;
        // 已授权且留存的副本按回执复核。原分享后来失效时仍可从本人网盘恢复。
        if let Some(id) =
            existing.filter(|_| strategy != Strategy::DirectOnly && policy != "direct")
        {
            let record = self.record(&id).await?;
            if record.intent.account != account
                || record.intent.version != row.source_identity
                || record.intent.bytes != row.total
            {
                return Err(self.failure(&id, CloudError::Review).await);
            }
            return self
                .reconcile(record)
                .await?
                .map(Route::Temporary)
                .ok_or(CloudError::Retry);
        }
        let access = self.access(&account, &row).await?;
        if access.direct && strategy != Strategy::Temporary {
            return Ok(Route::Direct);
        }
        if strategy == Strategy::DirectOnly || policy == "direct" {
            return Err(CloudError::DirectOnly);
        }
        if allowed != Some(true) {
            self.query(move |db| {
                db.execute(
                    "UPDATE cloud_bindings SET needs_consent=1 WHERE task_id=?1 AND account=?2",
                    params![task.task_id, account],
                )?;
                Ok(())
            })
            .await?;
            return Err(CloudError::Consent);
        }
        // 智能选择已经命中直链时不会到达这里。容量未知或不足时拒绝远端写入。
        let free = self
            .authenticated(&account, |drive, token| drive.free_space(token))
            .await?;
        if free < access.bytes {
            return Err(CloudError::Space);
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let directory = match super::Binding::provider(&row.source_locator) {
            Some(Provider::Aliyun | Provider::Xunlei) => format!("OpenTDM-{id}"),
            _ => format!("OpenTDM/Temporary/{account}/{id}"),
        };
        let intent = CopyIntent {
            directory,
            id,
            account,
            version: access.version,
            bytes: access.bytes,
        };
        let write = intent.clone();
        self.query(move |db| {
            let inserted = db.execute(
                "INSERT INTO cloud_copies(id,task_id,provider,account,directory,version,bytes,retry_at)
                 SELECT ?1,t.id,a.provider,b.account,?4,t.source_identity,t.total_bytes,?8
                 FROM tasks t JOIN cloud_bindings b ON t.id=b.task_id JOIN cloud_accounts a ON a.id=b.account
                 WHERE t.id=?2 AND b.account=?3 AND t.generation=?5 AND t.source_identity=?6 AND t.total_bytes=?7
                 AND t.state IN ('paused','failed','queued','downloading') AND NOT a.expired",
                params![
                    write.id, task.task_id, write.account, write.directory,
                    task.generation, write.version, write.bytes as i64, now() + 60,
                ],
            )?;
            if inserted != 1 { return Err(Error::StaleGeneration); }
            Ok(())
        }).await?;
        let request = intent.clone();
        let locator = self.open_locator(&row).await?;
        let receipt = self
            .request_with_session(&intent.account, false, move |drive, token| {
                let request = request.clone();
                let locator = locator.clone();
                Box::pin(async move { drive.create(token, &locator, &request).await })
            })
            .await;
        let record = self.record(&intent.id).await?;
        match receipt {
            Ok(receipt) => {
                self.confirm(&record, &receipt).await?;
                if record.released {
                    return Err(Error::InvalidState.into());
                }
                Ok(Route::Temporary(receipt.object_id))
            }
            Err(error) => Err(self.failure(&intent.id, error).await),
        }
    }

    async fn record(&self, id: &str) -> Outcome<Record> {
        let id = id.to_owned();
        self.query(move |db| {
            db.query_row(
                "SELECT account,directory,version,bytes,object_id,released,authorized,status FROM cloud_copies WHERE id=?1",
                [&id], |r| Ok(Record {
                    intent: CopyIntent {
                        id: id.clone(),
                        account: r.get(0)?,
                        directory: r.get(1)?,
                        version: r.get(2)?,
                        bytes: r.get::<_, i64>(3)? as u64,
                    },
                    object: r.get(4)?,
                    released: r.get(5)?,
                    authorized: r.get(6)?,
                    review: r.get::<_, String>(7)? == "review",
                }),
            ).optional()?.ok_or(Error::NotFound)
        }).await
    }

    async fn confirm(&self, record: &Record, receipt: &CopyReceipt) -> Outcome<()> {
        let intent = &record.intent;
        if !receipt.created
            || receipt.intent != *intent
            || !valid_text(&receipt.object_id, 512)
            || record
                .object
                .as_ref()
                .is_some_and(|id| *id != receipt.object_id)
        {
            return Err(self.failure(&intent.id, CloudError::Review).await);
        }
        let id = intent.id.clone();
        let object = receipt.object_id.clone();
        self.query(move |db| {
            let updated = db.execute(
                "UPDATE cloud_copies SET object_id=?2,status='owned',retry_at=0
                 WHERE id=?1 AND (object_id IS NULL OR object_id=?2) AND authorized AND status<>'review'",
                params![id, object],
            )?;
            if updated != 1 { return Err(Error::InvalidState); }
            Ok(())
        }).await
    }

    async fn failure(&self, id: &str, error: CloudError) -> CloudError {
        let id = id.to_owned();
        let state = if matches!(error, CloudError::Review | CloudError::Changed) {
            "review"
        } else {
            "failed"
        };
        match self
            .query(move |db| {
                db.execute(
                    "UPDATE cloud_copies SET status=?2,retry_at=?3 WHERE id=?1",
                    params![id, state, now() + 60],
                )?;
                Ok(())
            })
            .await
        {
            Ok(()) => error,
            Err(storage) => storage,
        }
    }

    /// 只有本地发布、删除或显式换号已经释放副本，才向原账号发出条件清理请求。
    async fn reconcile(&self, record: Record) -> Outcome<Option<String>> {
        if !record.authorized {
            return Err(CloudError::Consent);
        }
        if record.review {
            return Err(CloudError::Review);
        }
        let intent = record.intent.clone();
        let id = record.intent.id.clone();
        let account = &record.intent.account;
        let object = record.object.clone();
        let found = self
            .authenticated(account, move |drive, token| {
                let intent = intent.clone();
                let object = object.clone();
                Box::pin(async move { drive.lookup(token, &intent, object.as_deref()).await })
            })
            .await;
        match found {
            Ok(Lookup::Found(receipt)) => {
                self.confirm(&record, &receipt).await?;
                if !record.released {
                    return Ok(Some(receipt.object_id));
                }
                let result = self
                    .authenticated(account, move |drive, token| {
                        let receipt = receipt.clone();
                        Box::pin(async move { drive.remove_if_owned(token, &receipt).await })
                    })
                    .await;
                if let Err(error) = result {
                    return Err(self.failure(&id, error).await);
                }
            }
            Ok(Lookup::Absent) => {}
            Err(CloudError::LoginRequired) if !record.released && record.object.is_some() => {
                // 账号过期时保留既有 owned 状态，允许用户查看并选择保留副本。
                return Err(CloudError::LoginRequired);
            }
            Err(error) => return Err(self.failure(&id, error).await),
        }
        self.forget(id).await?;
        Ok(None)
    }

    async fn forget(&self, id: String) -> Outcome<()> {
        self.query(move |db| {
            db.execute("DELETE FROM cloud_copies WHERE id=?1", [id])?;
            Ok(())
        })
        .await
    }

    pub async fn keep(&self, id: String) -> Outcome<()> {
        let _guard = self.operations.lock().await;
        self.query(move |db| {
            let tx = db.transaction()?;
            let ended = tx.execute(
                "DELETE FROM cloud_copies WHERE id=?1 AND (released OR status='review')",
                [&id],
            )?;
            if ended == 0 && tx.execute(
                "UPDATE cloud_copies SET retained=1 WHERE id=?1 AND NOT released AND status='owned'",
                [id],
            )? != 1 {
                return Err(Error::InvalidState);
            }
            tx.commit()?;
            Ok(())
        }).await
    }

    pub async fn reauthorize(&self, id: String) -> Outcome<()> {
        let _guard = self.operations.lock().await;
        self.query(move |db| {
            let updated = db.execute(
                "UPDATE cloud_copies SET authorized=1,retry_at=0 WHERE id=?1 AND NOT authorized
                 AND EXISTS(SELECT 1 FROM cloud_accounts WHERE id=cloud_copies.account AND NOT expired)",
                [id],
            )?;
            if updated != 1 {
                return Err(Error::InvalidState);
            }
            Ok(())
        }).await
    }

    pub async fn retry(&self, id: String) -> Outcome<()> {
        let _guard = self.operations.lock().await;
        self.reconcile(self.record(&id).await?).await?;
        Ok(())
    }

    /// 每轮限制为 16 项。已确认的活跃副本、人工核对项和离线账号都跳过。
    pub async fn maintain(&self) -> Outcome<()> {
        let ids = self.query(|db| {
            let mut statement = db.prepare(
                "SELECT c.id FROM cloud_copies c JOIN cloud_accounts a ON a.id=c.account
                 WHERE NOT a.expired AND c.authorized AND c.status<>'review' AND (c.released OR c.status<>'owned')
                 AND c.retry_at<=?1 ORDER BY c.retry_at,c.rowid LIMIT 16")?;
            let ids = statement.query_map([now()], |r| r.get::<_,String>(0))?;
            Ok(ids.collect::<rusqlite::Result<Vec<_>>>()?)
        }).await?;
        for id in ids {
            if let Err(CloudError::Storage(e)) = self.retry(id).await {
                if e != Error::NotFound {
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }
}
