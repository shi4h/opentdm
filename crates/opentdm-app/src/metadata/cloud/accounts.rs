use super::*;

/// 一次提交可以分多批，提交 ID 由应用接收层生成并在该组内固定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Grant {
    Submission(String),
    Session,
    Always,
    Direct,
    Revoke,
}

impl CloudService {
    pub async fn login(&self, provider: Provider) -> Outcome<String> {
        let _guard = self.operations.lock().await;
        let login = remote(self.drive(provider.name())?.login()).await?;
        let account = provider.account(&login.uid);
        self.save_login(provider, login).await?;
        Ok(account)
    }

    pub(super) async fn save_login(&self, provider: Provider, login: Login) -> Outcome<()> {
        let mut name = String::new();
        for ch in login.name.trim().chars().filter(|c| !c.is_control()) {
            if name.len() + ch.len_utf8() > 128 {
                break;
            }
            name.push(ch);
        }
        if name.is_empty() {
            name.push_str("网盘用户");
        }
        if !valid_text(&login.uid, 512)
            || !valid_text(&name, 128)
            || !(1..=65536).contains(&login.credential.len())
        {
            return Err(Error::InvalidInput.into());
        }
        let id = provider.account(&login.uid);
        self.query(move |db| {
            let context = format!("cloud:{}:{id}", provider.name());
            let cipher = Vault::Cloud.seal(db, &context, &login.credential)?;
            db.execute(
                "INSERT INTO cloud_accounts(id,provider,name,cipher,is_default)
                 VALUES(?1,?2,?3,?4,NOT EXISTS(SELECT 1 FROM cloud_accounts WHERE provider=?2 AND is_default))
                 ON CONFLICT(id) DO UPDATE SET name=excluded.name,cipher=excluded.cipher,expired=0",
                params![id, provider.name(), name, cipher],
            )?;
            Ok(())
        }).await
    }

    /// 仅服务端明确拒绝凭据才尝试续期，失败后保留原任务等待用户重登。
    pub(super) async fn authenticated<T: Send>(
        &self,
        id: &str,
        request: impl for<'a> Fn(&'a dyn Drive, &'a [u8]) -> Remote<'a, T>,
    ) -> Outcome<T> {
        self.request_with_session(id, true, request).await
    }

    pub(super) async fn request_with_session<T: Send>(
        &self,
        id: &str,
        replay_safe: bool,
        request: impl for<'a> Fn(&'a dyn Drive, &'a [u8]) -> Remote<'a, T>,
    ) -> Outcome<T> {
        let key = id.to_owned();
        let session = self
            .query(move |db| {
                let row: Option<(String, Vec<u8>)> = db
                    .query_row(
                        "SELECT provider,cipher FROM cloud_accounts WHERE id=?1 AND NOT expired",
                        [&key],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                row.map(|(provider, cipher)| {
                    let context = format!("cloud:{provider}:{key}");
                    Ok((provider, Vault::Cloud.open(db, &context, cipher)?))
                })
                .transpose()
            })
            .await?;
        let (provider, credential) = session.ok_or(CloudError::LoginRequired)?;
        let drive = self.drive(&provider)?;
        let first = remote(request(drive, &credential)).await;
        if !matches!(first, Err(CloudError::LoginRequired)) {
            return first;
        }
        let renewed = remote(drive.renew(&credential)).await;
        match renewed {
            Ok(login) if drive.provider().account(&login.uid) == id => {
                let refreshed = login.credential.clone();
                self.save_login(drive.provider(), login).await?;
                // 转存申请可能已经提交，轮询中失效只续期，下次按原意图核对。
                if !replay_safe {
                    return Err(CloudError::Retry);
                }
                let result = remote(request(drive, &refreshed)).await;
                if !matches!(result, Err(CloudError::LoginRequired)) {
                    return result;
                }
            }
            Err(CloudError::Retry) => return Err(CloudError::Retry),
            _ => {}
        }
        let key = id.to_owned();
        self.query(move |db| {
            db.execute("UPDATE cloud_accounts SET expired=1 WHERE id=?1", [key])?;
            Ok(())
        })
        .await?;
        Err(CloudError::LoginRequired)
    }

    pub async fn default_account(&self, provider: Provider) -> Outcome<Option<String>> {
        self.query(move |db| {
            Ok(db
                .query_row(
                    "SELECT id FROM cloud_accounts WHERE provider=?1 AND is_default",
                    [provider.name()],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .await
    }

    pub async fn set_default(&self, id: String) -> Outcome<()> {
        let _guard = self.operations.lock().await;
        self.query(move |db| {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE cloud_accounts SET is_default=0
                 WHERE provider=(SELECT provider FROM cloud_accounts WHERE id=?1)",
                [&id],
            )?;
            if tx.execute("UPDATE cloud_accounts SET is_default=1 WHERE id=?1", [id])? != 1 {
                return Err(Error::NotFound);
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn remove_account(&self, id: String) -> Outcome<()> {
        let _guard = self.operations.lock().await;
        self.query(move |db| {
            let tx = db.transaction()?;
            let removed: Option<(String, bool)> = tx
                .query_row(
                    "SELECT provider,is_default FROM cloud_accounts WHERE id=?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            tx.execute("DELETE FROM cloud_grants WHERE account=?1", [&id])?;
            tx.execute(
                "UPDATE cloud_copies SET authorized=0 WHERE account=?1",
                [&id],
            )?;
            tx.execute("DELETE FROM cloud_accounts WHERE id=?1", [&id])?;
            if let Some((provider, true)) = removed {
                tx.execute(
                    "UPDATE cloud_accounts SET is_default=1
                     WHERE rowid=(SELECT rowid FROM cloud_accounts WHERE provider=?1 ORDER BY expired,rowid LIMIT 1)",
                    [provider],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn authorize(&self, id: String, grant: Grant) -> Outcome<()> {
        let _guard = self.operations.lock().await;
        self.query(move |db| {
            let tx = db.transaction()?;
            // 一次授权只接受已在等待的提交。多组同时下载时，各组独立核对。
            if let Grant::Submission(key) = &grant {
                let pending: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM cloud_bindings b
                     JOIN tasks t ON t.id=b.task_id JOIN cloud_accounts a ON a.id=b.account
                     WHERE b.account=?1 AND b.submission=?2 AND b.needs_consent
                     AND NOT a.expired AND a.policy='ask'
                     AND t.state IN ('paused','failed','queued','downloading'))",
                    params![id, key], |r| r.get(0),
                )?;
                if !pending { return Err(Error::InvalidState); }
            } else {
                tx.execute("DELETE FROM cloud_grants WHERE account=?1", [&id])?;
            }
            let policy = match grant {
                Grant::Always => "always",
                Grant::Direct => "direct",
                _ => "ask",
            };
            if tx.execute(
                "UPDATE cloud_accounts SET policy=?2 WHERE id=?1",
                params![id, policy],
            )? != 1
            {
                return Err(Error::NotFound);
            }
            let scope = match grant {
                Grant::Submission(key) if valid_id(&key) => Some(key),
                Grant::Submission(_) => return Err(Error::InvalidInput),
                Grant::Session => Some(String::new()),
                _ => None,
            };
            if let Some(scope) = scope {
                tx.execute("INSERT OR IGNORE INTO cloud_grants VALUES(?1,?2)", params![id, scope])?;
            }
            tx.execute(
                "UPDATE cloud_bindings SET needs_consent=0 WHERE account=?1 AND
                    (?2<>'ask' OR EXISTS(SELECT 1 FROM cloud_grants WHERE account=?1 AND scope IN ('',submission)))",
                params![id, policy],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// 先通过原定位核验新账号的权限和版本，再一次提交换号与旧账号的清理责任。
    pub async fn bind(
        &self,
        task: TaskVersion,
        account: String,
        submission: String,
    ) -> Outcome<()> {
        if !valid_id(&submission) {
            return Err(Error::InvalidInput.into());
        }
        let _guard = self.operations.lock().await;
        let row = self.db.task_row(task.task_id.clone())?.resolve().await?;
        if row.generation != task.generation || !matches!(row.state.as_str(), "paused" | "failed") {
            return Err(Error::InvalidState.into());
        }
        self.access(&account, &row).await?;
        self.query(move |db| {
            let tx = db.transaction()?;
            let changed = tx.execute(
                "INSERT INTO cloud_bindings(task_id,account,submission)
                 SELECT id,?2,?7 FROM tasks WHERE id=?1 AND generation=?3 AND state IN ('paused','failed')
                    AND source_identity=?4 AND source_locator=?5 AND total_bytes=?6
                 ON CONFLICT(task_id) DO UPDATE SET account=excluded.account,needs_consent=0
                 WHERE cloud_bindings.submission=excluded.submission",
                params![
                    task.task_id, account, task.generation, row.source_identity,
                    row.source_locator, row.total as i64, submission,
                ],
            )?;
            if changed != 1 { return Err(Error::StaleGeneration); }
            tx.execute(
                "UPDATE cloud_copies SET released=1 WHERE task_id=?1 AND account<>?2",
                params![task.task_id, account],
            )?;
            tx.commit()?;
            Ok(())
        }).await
    }

    pub(super) async fn access(
        &self,
        account: &str,
        row: &super::super::TaskRow,
    ) -> Outcome<Access> {
        let locator = self.open_locator(row).await?;
        let access = self
            .authenticated(account, move |drive, token| {
                let locator = locator.clone();
                Box::pin(async move {
                    if !locator.starts_with(&format!("cloud-v1:{}:", drive.provider().name())) {
                        return Err(CloudError::Permission);
                    }
                    drive.access(token, &locator).await
                })
            })
            .await?;
        if access.version != row.source_identity || access.bytes != row.total {
            return Err(CloudError::Changed);
        }
        Ok(access)
    }
}
