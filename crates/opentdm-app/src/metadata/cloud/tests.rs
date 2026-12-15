use super::*;
use crate::metadata::{tests::submission, MetadataStore};
use std::sync::Mutex as SyncMutex;

#[derive(Default)]
struct Fixture {
    uid: u8,
    direct: bool,
    denied: bool,
    changed: bool,
    expired: bool,
    fail_renew: bool,
    free: u64,
    lose_reply: bool,
    fail_delete: bool,
    copies: HashMap<String, CopyReceipt>,
    writes: usize,
    deleted: usize,
    renewals: usize,
}

struct DriveFixture(SyncMutex<Fixture>);
impl DriveFixture {
    fn state(&self) -> std::sync::MutexGuard<'_, Fixture> {
        self.0.lock().unwrap()
    }
    fn credentials(uid: u8) -> Login {
        Login {
            uid: uid.to_string(),
            name: "相同昵称".into(),
            credential: format!("fixture-private-{uid}").into_bytes(),
        }
    }
    fn owner(token: &[u8]) -> String {
        let uid = token.last().unwrap() - b'0';
        Provider::Quark.account(&uid.to_string())
    }
}
impl Drive for DriveFixture {
    fn provider(&self) -> Provider {
        Provider::Quark
    }
    fn login(&self) -> Remote<'_, Login> {
        Box::pin(async move { Ok(Self::credentials(self.state().uid)) })
    }
    fn renew<'a>(&'a self, token: &'a [u8]) -> Remote<'a, Login> {
        Box::pin(async move {
            let mut state = self.state();
            state.renewals += 1;
            if state.fail_renew {
                return Err(CloudError::LoginRequired);
            }
            state.expired = false;
            Ok(Self::credentials(token.last().unwrap() - b'0'))
        })
    }
    fn free_space<'a>(&'a self, _: &'a [u8]) -> Remote<'a, u64> {
        Box::pin(async move { Ok(self.state().free) })
    }
    fn access<'a>(&'a self, _: &'a [u8], _: &'a str) -> Remote<'a, Access> {
        Box::pin(async move {
            let state = self.state();
            if state.denied {
                return Err(CloudError::Permission);
            }
            if state.expired {
                return Err(CloudError::LoginRequired);
            }
            Ok(Access {
                version: if state.changed { [1; 32] } else { [9; 32] },
                bytes: 10,
                direct: state.direct,
            })
        })
    }
    fn create<'a>(
        &'a self,
        token: &'a [u8],
        _: &'a str,
        intent: &'a CopyIntent,
    ) -> Remote<'a, CopyReceipt> {
        Box::pin(async move {
            let mut state = self.state();
            assert_eq!(Self::owner(token), intent.account);
            state.writes += 1;
            let receipt = CopyReceipt {
                intent: intent.clone(),
                object_id: format!("new-{}", intent.id),
                created: true,
            };
            assert!(state
                .copies
                .insert(intent.id.clone(), receipt.clone())
                .is_none());
            if state.lose_reply {
                return Err(CloudError::Retry);
            }
            Ok(receipt)
        })
    }
    fn lookup<'a>(
        &'a self,
        token: &'a [u8],
        intent: &'a CopyIntent,
        _: Option<&'a str>,
    ) -> Remote<'a, Lookup> {
        Box::pin(async move {
            assert_eq!(Self::owner(token), intent.account);
            Ok(self
                .state()
                .copies
                .get(&intent.id)
                .cloned()
                .map_or(Lookup::Absent, Lookup::Found))
        })
    }
    fn remove_if_owned<'a>(&'a self, token: &'a [u8], receipt: &'a CopyReceipt) -> Remote<'a, ()> {
        Box::pin(async move {
            let mut state = self.state();
            assert_eq!(Self::owner(token), receipt.intent.account);
            if state.fail_delete {
                return Err(CloudError::Retry);
            }
            if state.copies.get(&receipt.intent.id) != Some(receipt) {
                return Err(CloudError::Review);
            }
            state.copies.remove(&receipt.intent.id);
            state.deleted += 1;
            Ok(())
        })
    }
}

fn task() -> TaskVersion {
    TaskVersion {
        task_id: "cloud".into(),
        generation: 1,
    }
}
async fn setup() -> (
    tempfile::TempDir,
    MetadataStore,
    Arc<DriveFixture>,
    CloudService,
    String,
) {
    let temp = tempfile::tempdir().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let drive = Arc::new(DriveFixture(SyncMutex::new(Fixture {
        uid: 1,
        free: 100,
        ..Default::default()
    })));
    let service = CloudService::new(store.client(), vec![drive.clone()]);
    let account = service.login(Provider::Quark).await.unwrap();
    let mut input = submission("cloud");
    input.source_locator = "cloud-v1:quark:stable-object".into();
    service.db.accept(input).unwrap().resolve().await.unwrap();
    service
        .query(|db| {
            db.execute_batch(
                "UPDATE tasks SET total_bytes=10,generation=1 WHERE id='cloud';
            INSERT INTO ranges VALUES('cloud',0,1,0,10,4);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    service
        .bind(task(), account.clone(), "group".into())
        .await
        .unwrap();
    (temp, store, drive, service, account)
}
async fn copy(service: &CloudService) -> Outcome<Route> {
    service.prepare(task(), Strategy::Smart).await
}
async fn release(service: &CloudService) {
    assert_eq!(
        service
            .db
            .begin_delete(task())
            .unwrap()
            .resolve()
            .await
            .unwrap(),
        DeleteResult::Pending(2)
    );
    service
        .db
        .confirm_cleanup(TaskVersion {
            generation: 2,
            ..task()
        })
        .unwrap()
        .resolve()
        .await
        .unwrap();
}

#[tokio::test]
async fn accounts_bind_by_provider_and_uid_and_gate_switches_on_access() {
    let (_temp, _store, drive, service, first) = setup().await;
    drive.state().uid = 2;
    let second = service.login(Provider::Quark).await.unwrap();
    assert_ne!(first, second);
    assert_ne!(first, Provider::Uc.account("1"));
    service.set_default(second.clone()).await.unwrap();
    assert_eq!(
        service.default_account(Provider::Quark).await.unwrap(),
        Some(second.clone())
    );
    service
        .authorize(first.clone(), Grant::Always)
        .await
        .unwrap();
    drive.state().denied = true;
    assert_eq!(
        service.bind(task(), second.clone(), "group".into()).await,
        Err(CloudError::Permission)
    );
    drive.state().denied = false;
    drive.state().changed = true;
    assert_eq!(
        service.bind(task(), second.clone(), "group".into()).await,
        Err(CloudError::Changed)
    );
    drive.state().changed = false;
    drive.state().expired = true;
    copy(&service).await.unwrap();
    assert_eq!(drive.state().renewals, 1);
    let panel = service.panel(0).await.unwrap();
    assert_eq!(panel.accounts[0].name, panel.accounts[1].name);
    assert_eq!(panel.copies[0].account, first);
    assert!(!serde_json::to_string(&panel)
        .unwrap()
        .contains("fixture-private"));
    service
        .bind(task(), second.clone(), "group".into())
        .await
        .unwrap();
    service.maintain().await.unwrap();
    assert_eq!(drive.state().deleted, 1);
    drive.state().expired = true;
    drive.state().fail_renew = true;
    assert_eq!(copy(&service).await, Err(CloudError::LoginRequired));
    assert!(service.panel(0).await.unwrap().accounts[1].expired);
    drive.state().expired = false;
    assert_eq!(service.login(Provider::Quark).await.unwrap(), second);
    assert_eq!(copy(&service).await, Err(CloudError::Consent));
    assert_eq!(
        service
            .db
            .task_row(task().task_id)
            .unwrap()
            .resolve()
            .await
            .unwrap()
            .saved,
        4
    );
}

#[tokio::test]
async fn authorization_and_capacity_rejections_have_zero_remote_writes() {
    let (_temp, _store, drive, service, id) = setup().await;
    assert_eq!(copy(&service).await, Err(CloudError::Consent));
    drive.state().direct = true;
    assert_eq!(copy(&service).await, Ok(Route::Direct));
    drive.state().direct = false;
    service.authorize(id.clone(), Grant::Always).await.unwrap();
    assert_eq!(
        service.prepare(task(), Strategy::DirectOnly).await,
        Err(CloudError::DirectOnly)
    );
    service.authorize(id.clone(), Grant::Direct).await.unwrap();
    assert_eq!(copy(&service).await, Err(CloudError::DirectOnly));
    service.authorize(id.clone(), Grant::Session).await.unwrap();
    drive.state().free = 9;
    assert_eq!(copy(&service).await, Err(CloudError::Space));
    service.authorize(id.clone(), Grant::Revoke).await.unwrap();
    drive.state().free = 10;
    assert_eq!(copy(&service).await, Err(CloudError::Consent));
    assert!(service
        .authorize(id.clone(), Grant::Submission("other".into()))
        .await
        .is_err());
    assert!(service
        .bind(task(), id.clone(), "other".into())
        .await
        .is_err());
    assert_eq!(copy(&service).await, Err(CloudError::Consent));
    let panel = service.panel(0).await.unwrap();
    assert_eq!(panel.accounts[0].pending.as_deref(), Some("group"));
    service
        .apply(Action::Once {
            id,
            submission: "group".into(),
        })
        .await
        .unwrap();
    assert!(service.panel(0).await.unwrap().accounts[0]
        .pending
        .is_none());
    assert_eq!(drive.state().writes, 0);
    let (a, b) = tokio::join!(copy(&service), copy(&service));
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(drive.state().writes, 1);
}

#[tokio::test]
async fn lost_reply_restart_and_retry_preserve_one_copy() {
    let (temp, store, drive, service, id) = setup().await;
    service.authorize(id.clone(), Grant::Session).await.unwrap();
    drive.state().lose_reply = true;
    assert_eq!(copy(&service).await, Err(CloudError::Retry));
    store.close().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let service = CloudService::new(store.client(), vec![drive.clone()]);
    assert_eq!(service.panel(0).await.unwrap().accounts[0].policy, "ask");
    assert!(matches!(copy(&service).await, Ok(Route::Temporary(_))));
    service.maintain().await.unwrap();
    let panel = service.panel(0).await.unwrap();
    assert_eq!(panel.copies[0].state, "paused");
    assert_eq!(drive.state().writes, 1);
    assert_eq!(drive.state().deleted, 0);
    service.authorize(id, Grant::Always).await.unwrap();
    release(&service).await;
    drive.state().fail_delete = true;
    service.maintain().await.unwrap();
    store.close().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let service = CloudService::new(store.client(), vec![drive.clone()]);
    let panel = service.panel(0).await.unwrap();
    assert_eq!(panel.accounts[0].policy, "always");
    assert_eq!(panel.copies[0].state, "failed");
    drive.state().fail_delete = false;
    service.retry(panel.copies[0].id.clone()).await.unwrap();
    assert_eq!(drive.state().deleted, 1);
    assert!(service.panel(0).await.unwrap().copies.is_empty());
}

#[tokio::test]
async fn removal_clears_login_and_original_account_must_consent_again() {
    let (_temp, _store, drive, service, id) = setup().await;
    service.authorize(id.clone(), Grant::Always).await.unwrap();
    copy(&service).await.unwrap();
    service.remove_account(id.clone()).await.unwrap();
    let panel = service.panel(0).await.unwrap();
    assert!(panel.accounts.is_empty());
    assert_eq!(panel.copies[0].state, "login");
    let copy_id = panel.copies[0].id.clone();
    assert_eq!(
        service
            .db
            .task_row(task().task_id)
            .unwrap()
            .resolve()
            .await
            .unwrap()
            .saved,
        4
    );
    release(&service).await;
    drive.state().uid = 2;
    service.login(Provider::Quark).await.unwrap();
    assert!(service.reauthorize(copy_id.clone()).await.is_err());
    drive.state().uid = 1;
    assert_eq!(service.login(Provider::Quark).await.unwrap(), id);
    service.maintain().await.unwrap();
    assert_eq!(drive.state().deleted, 0);
    assert_eq!(service.panel(0).await.unwrap().copies[0].state, "consent");
    service.reauthorize(copy_id).await.unwrap();
    service.maintain().await.unwrap();
    assert_eq!(drive.state().deleted, 1);
}

#[tokio::test]
async fn credential_cipher_is_bound_to_account_and_provider() {
    let (_temp, _store, drive, service, id) = setup().await;
    service
        .query(move |db| {
            let cipher: Vec<u8> = db.query_row(
                "SELECT cipher FROM cloud_accounts WHERE id=?1",
                [&id],
                |r| r.get(0),
            )?;
            assert!(!cipher.windows(15).any(|part| part == b"fixture-private"));
            for context in [
                format!("cloud:uc:{id}"),
                format!("cloud:quark:{}", Provider::Quark.account("2")),
            ] {
                assert_eq!(
                    Vault::Cloud.open(db, &context, cipher.clone()).unwrap_err(),
                    Error::CredentialUnavailable
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(drive.state().writes, 0);
}

#[tokio::test]
async fn retain_before_release_survives_resume_restart_and_deletion() {
    let (temp, store, drive, service, id) = setup().await;
    service.authorize(id, Grant::Session).await.unwrap();
    let route = copy(&service).await.unwrap();
    let key = service.panel(0).await.unwrap().copies[0].id.clone();
    service.apply(Action::Keep { id: key }).await.unwrap();
    store.close().unwrap();
    let store = MetadataStore::open(temp.path().join("data-v2")).unwrap();
    let service = CloudService::new(store.client(), vec![drive.clone()]);
    assert!(service.panel(0).await.unwrap().copies[0].retained);
    assert_eq!(copy(&service).await.unwrap(), route);
    release(&service).await;
    service.maintain().await.unwrap();
    assert!(service.panel(0).await.unwrap().copies.is_empty());
    assert_eq!(drive.state().deleted, 0);
    assert_eq!(drive.state().copies.len(), 1);
}

#[tokio::test]
async fn publication_protects_moved_replaced_ambiguous_and_kept_objects() {
    for case in [
        "moved",
        "replaced",
        "existing",
        "ambiguous",
        "keep",
        "owned",
    ] {
        let (_temp, _store, drive, service, id) = setup().await;
        service.authorize(id, Grant::Session).await.unwrap();
        copy(&service).await.unwrap();
        let key = service.panel(0).await.unwrap().copies[0].id.clone();
        {
            let mut state = drive.state();
            let receipt = state.copies.get_mut(&key).unwrap();
            match case {
                "moved" => receipt.intent.directory = "Photos".into(),
                "replaced" => receipt.object_id = "external".into(),
                "existing" => receipt.created = false,
                "ambiguous" => receipt.intent.id = "unknown".into(),
                _ => {}
            }
        }
        // 以元数据终态模拟本地发布，实际文件发布由 disposition 短测覆盖。
        service
            .query(|db| {
                db.execute("UPDATE tasks SET state='completed' WHERE id='cloud'", [])?;
                Ok(())
            })
            .await
            .unwrap();
        if case == "keep" {
            service.keep(key.clone()).await.unwrap();
        }
        service.maintain().await.unwrap();
        if !matches!(case, "owned" | "keep") {
            assert_eq!(service.panel(0).await.unwrap().copies[0].state, "review");
            assert_eq!(service.retry(key.clone()).await, Err(CloudError::Review));
            service.keep(key).await.unwrap();
        }
        assert!(service.panel(0).await.unwrap().copies.is_empty());
        assert_eq!(drive.state().deleted, usize::from(case == "owned"));
    }
}
