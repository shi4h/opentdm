use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Panel {
    pub providers: Vec<&'static str>,
    pub login_unavailable: Vec<&'static str>,
    pub accounts: Vec<AccountView>,
    pub copies: Vec<CopyView>,
    pub more: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub id: String,
    pub provider: String,
    pub name: String,
    pub is_default: bool,
    pub expired: bool,
    pub policy: String,
    pub pending: Option<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyView {
    pub id: String,
    pub provider: String,
    pub account: String,
    pub bytes: u64,
    pub directory: String,
    pub state: String,
    pub released: bool,
    pub retained: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Action {
    Login { provider: String },
    Default { id: String },
    Remove { id: String },
    Policy { id: String, policy: String },
    Once { id: String, submission: String },
    Reauthorize { id: String },
    Retry { id: String },
    Keep { id: String },
}
impl CloudService {
    pub async fn apply(&self, action: Action) -> Outcome<()> {
        match action {
            Action::Login { provider } => {
                self.login(self.drive(&provider)?.provider()).await?;
                Ok(())
            }
            Action::Default { id } => self.set_default(id).await,
            Action::Remove { id } => self.remove_account(id).await,
            Action::Once { id, submission } => {
                self.authorize(id, Grant::Submission(submission)).await
            }
            Action::Policy { id, policy } => {
                let grant = match policy.as_str() {
                    "ask" => Grant::Revoke,
                    "session" => Grant::Session,
                    "always" => Grant::Always,
                    "direct" => Grant::Direct,
                    _ => return Err(Error::InvalidInput.into()),
                };
                self.authorize(id, grant).await
            }
            Action::Reauthorize { id } => self.reauthorize(id).await,
            Action::Retry { id } => self.retry(id).await,
            Action::Keep { id } => self.keep(id).await,
        }
    }

    pub async fn panel(&self, page: u32) -> Outcome<Panel> {
        let providers = [
            Provider::Quark,
            Provider::Uc,
            Provider::Aliyun,
            Provider::Xunlei,
        ]
        .into_iter()
        .map(Provider::name)
        .filter(|p| self.drives.contains_key(p))
        .collect();
        let login_unavailable = if self.aliyun.as_ref().is_some_and(|drive| !drive.configured()) {
            vec![Provider::Aliyun.name()]
        } else {
            Vec::new()
        };
        self.query(move |db| {
            let mut stmt = db.prepare(
                "SELECT a.id,provider,name,is_default,expired,
                    CASE WHEN EXISTS(SELECT 1 FROM cloud_grants WHERE account=a.id AND scope='') THEN 'session'
                         WHEN EXISTS(SELECT 1 FROM cloud_grants g JOIN cloud_bindings b
                             ON b.account=g.account AND b.submission=g.scope JOIN tasks t ON t.id=b.task_id
                             WHERE g.account=a.id AND t.state NOT IN ('completed','removing')) THEN 'submission'
                         ELSE policy END,
                    (SELECT submission FROM cloud_bindings b JOIN tasks t ON t.id=b.task_id
                     WHERE b.account=a.id AND b.needs_consent AND t.state IN ('paused','failed','queued','downloading')
                     ORDER BY b.rowid LIMIT 1)
                 FROM cloud_accounts a ORDER BY a.provider,a.rowid")?;
            let accounts = stmt.query_map([], |r| Ok(AccountView {
                id: r.get(0)?,
                provider: r.get(1)?,
                name: r.get(2)?,
                is_default: r.get(3)?,
                expired: r.get(4)?,
                policy: r.get(5)?,
                pending: r.get(6)?,
            }))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut stmt = db.prepare(
                "SELECT c.id,c.provider,c.account,c.bytes,c.directory,c.released,
                    CASE WHEN c.status='review' THEN 'review'
                         WHEN a.id IS NULL OR a.expired THEN 'login'
                         WHEN NOT c.authorized THEN 'consent'
                         WHEN c.status='failed' THEN 'failed'
                         WHEN c.status='intent' THEN 'checking'
                         WHEN c.released THEN 'pending'
                         WHEN t.state IN ('paused','failed') THEN 'paused'
                         ELSE 'active' END, c.retained
                 FROM cloud_copies c LEFT JOIN cloud_accounts a ON a.id=c.account
                 LEFT JOIN tasks t ON t.id=c.task_id ORDER BY c.rowid LIMIT 51 OFFSET ?1")?;
            let mut copies = stmt.query_map([i64::from(page) * 50], |r| Ok(CopyView {
                id: r.get(0)?,
                provider: r.get(1)?,
                account: r.get(2)?,
                bytes: r.get::<_, i64>(3)? as u64,
                directory: r.get(4)?,
                released: r.get(5)?,
                state: r.get(6)?,
                retained: r.get(7)?,
            }))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let more = copies.len() > 50;
            copies.truncate(50);
            Ok(Panel { providers, login_unavailable, accounts, copies, more })
        }).await
    }
}
