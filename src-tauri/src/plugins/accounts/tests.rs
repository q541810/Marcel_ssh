mod lease_tests;

use axum::{body::Bytes, http::StatusCode, routing::post, Router};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::*;
use crate::config::keychain::SecretSlot;
use crate::plugins::credentials::vault;
use crate::plugins::execution::Target;
use crate::plugins::registry::Update;
use crate::plugins::storage::Storage;
use crate::plugins::tests::{bundle_with, ECHO};
use crate::plugins::{Change, PluginManager, ServiceChange, MODEL_PROVIDER, STORAGE_LOCAL};

const ID: &str = "test.accounts";
const KEY: &str = "account-manager-secret-should-never-reach-db";
const REFRESH: &str = "refresh+with space=original";

fn request() -> String {
    Uuid::new_v4().to_string()
}

fn grants() -> Vec<String> {
    vec![
        MODEL_PROVIDER.into(),
        ACCOUNT_USE.into(),
        STORAGE_LOCAL.into(),
    ]
}

pub(super) async fn install(m: &PluginManager, provider: Option<&str>, version: &str) -> Installed {
    install_with_origin(m, provider, provider, version).await
}

async fn install_with_origin(
    m: &PluginManager,
    provider: Option<&str>,
    origin: Option<&str>,
    version: &str,
) -> Installed {
    let bytes = bundle_with(ID, version, ECHO, |manifest| {
        manifest["api"] = json!("^2.2");
        manifest["permissions"]["required"] = json!([MODEL_PROVIDER, ACCOUNT_USE]);
        manifest["permissions"]["optional"] = json!([STORAGE_LOCAL, "host.info"]);
        manifest["modelProvider"] = json!({
            "endpoint":"https://example.invalid/test","auth":"account",
            "modelsOp":2,"requestOp":3,"eventOp":4
        });
        manifest["services"] = json!({"accounts":{}});
        if let Some(base) = provider {
            manifest["services"]["accounts"]["oauth"] = json!({
                "authorizationEndpoint":format!("{}/authorize",origin.unwrap_or(base)),
                "tokenEndpoint":format!("{base}/token"),
                "clientId":"public-client","scopes":["models"]
            });
        }
    });
    let preview = m
        .inspect(async { Ok(bytes.clone()) }, request())
        .await
        .unwrap();
    m.install(
        async { Ok(bytes) },
        preview.digest,
        preview.current.map(|p| p.revision),
        grants(),
        request(),
    )
    .await
    .unwrap()
}

fn active(item: &Installed) -> &str {
    item.services
        .as_ref()
        .unwrap()
        .active_account
        .as_deref()
        .unwrap()
}

fn add(label: &str, key: &str) -> ServiceChange {
    ServiceChange::AddKey {
        label: label.into(),
        key: Zeroizing::new(key.to_owned()),
    }
}

async fn edit(m: &PluginManager, item: &Installed, action: ServiceChange) -> Result<Installed> {
    m.configure(ID.into(), item.revision.clone(), action, request())
        .await
}

async fn change(m: &PluginManager, item: &Installed, action: Change) -> Option<Installed> {
    let permissions = match action {
        Change::Enable | Change::Rollback | Change::Permissions => grants(),
        _ => vec![],
    };
    m.change(
        ID.into(),
        item.revision.clone(),
        action,
        permissions,
        request(),
    )
    .await
    .unwrap()
}

async fn key(m: &PluginManager, item: &Installed) -> Result<Zeroizing<String>> {
    m.registry
        .account_secret(ID, &item.revision, active(item))
        .await
}

fn slots(m: &PluginManager) -> Vec<SecretSlot> {
    m.registry
        .with_db(|db| {
            let mut statement =
                db.prepare("SELECT slot,part FROM plugin_account_slots ORDER BY rowid")?;
            let rows = statement.query_map([], |row| {
                let id: String = row.get(0)?;
                Ok(SecretSlot::PluginAccountKey(
                    Uuid::parse_str(&id).unwrap(),
                    row.get(1)?,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap()
}

fn assert_hidden(dir: &std::path::Path, item: &Installed, values: &[&str]) {
    let encoded = serde_json::to_string(item).unwrap();
    let file = std::fs::read(crate::data::DataSourceId::PluginRegistry.path(dir)).unwrap();
    for value in values {
        assert!(!encoded.contains(*value));
        assert!(!file
            .windows(value.len())
            .any(|bytes| bytes == value.as_bytes()));
    }
}

#[tokio::test]
async fn account_selection_survives_restart_and_never_falls_back_to_another_account() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, None, "1.0.0").await;
    for label in ["", " ", "\u{202e}", "A\nB"] {
        assert!(edit(&m, &item, add(label, KEY)).await.is_err());
    }
    let first = edit(&m, &item, add("  公司  ", KEY)).await.unwrap();
    assert_eq!(first.services.as_ref().unwrap().accounts[0].label, "公司");
    assert!(edit(&m, &first, add("公司", "replacement")).await.is_err());
    let session = m.start_model(ID, Some(&first.revision)).await.unwrap();
    let cancelled = session.cancel_receiver();
    let long_key = "long-key-for-windows-".repeat(207);
    let second = edit(&m, &first, add("个人", &long_key)).await.unwrap();
    assert!(*cancelled.borrow());
    drop(session);
    assert_ne!(active(&second), active(&first));
    assert!(key(&m, &first).await.is_err());
    assert!(m
        .registry
        .account_secret(ID, &second.revision, active(&first))
        .await
        .is_err());
    assert_eq!(key(&m, &second).await.unwrap().as_str(), long_key);
    assert!(slots(&m).len() > 2);
    assert_hidden(dir.path(), &second, &[KEY, "long-key-for-windows-"]);
    drop(m);

    let m = PluginManager::new(dir.path());
    let current = m.list().await.unwrap().remove(0);
    assert_eq!(active(&current), active(&second));
    assert_eq!(key(&m, &current).await.unwrap().as_str(), long_key);
    let back = edit(
        &m,
        &current,
        ServiceChange::SelectAccount {
            account_id: active(&first).into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(key(&m, &back).await.unwrap().as_str(), KEY);
    let removed = edit(
        &m,
        &back,
        ServiceChange::RemoveAccount {
            account_id: active(&first).into(),
        },
    )
    .await
    .unwrap();
    let state = removed.services.as_ref().unwrap();
    assert_eq!(state.accounts.len(), 1);
    assert!(state.active_account.is_none());
    assert!(m
        .registry
        .account_secret(ID, &removed.revision, active(&second))
        .await
        .is_err());
    let last = edit(
        &m,
        &removed,
        ServiceChange::SelectAccount {
            account_id: active(&second).into(),
        },
    )
    .await
    .unwrap();
    let pieces = slots(&m);
    vault::delete(&pieces[1]).unwrap();
    assert!(matches!(key(&m, &last).await, Err(PluginError::Denied(_))));
    assert!(slots(&m).is_empty());
    assert!(
        m.list().await.unwrap()[0]
            .services
            .as_ref()
            .unwrap()
            .accounts[0]
            .needs_login
    );
}

#[tokio::test]
async fn another_registry_cannot_clean_unpublished_parts_and_uninstall_still_revokes() {
    let dir = tempfile::tempdir().unwrap();
    let owner = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let file = crate::data::DataSourceId::PluginCredentialsLock.path(dir.path());
    assert!(owner.list().await.unwrap().is_empty());
    let item = install(&owner, None, "1.0.0").await;
    assert!(!file.exists(), "没用过凭据时不应创建锁文件");
    let active = edit(&owner, &item, add("A", KEY)).await.unwrap();
    let held;
    {
        let _guard = owner.registry.lock_credentials().unwrap();
        owner
            .registry
            .stage_tokens(
                ID,
                &request(),
                &Tokens {
                    access: Zeroizing::new("a".repeat(2200)),
                    refresh: Some(Zeroizing::new(REFRESH.into())),
                    expires_at: None,
                },
            )
            .unwrap();
        held = slots(&owner);
        assert_eq!(held.len(), 5);
        assert_eq!(other.registry.list().unwrap().len(), 1);
        assert_eq!(slots(&other), held);
        let ticket = other.execution.start(request(), None).unwrap();
        other
            .registry
            .publish(ID, Some(&active.revision), Update::Remove, &[], ticket)
            .unwrap();
        assert!(other.registry.current(ID).unwrap().is_none());
        assert!(held.iter().all(|s| vault::has(s).unwrap()));
    }
    // 模拟写入者在发布前退出。下一次打开列表才能取得锁，清理未发布槽及卸载遗留。
    drop(owner);
    assert!(other.list().await.unwrap().is_empty());
    assert!(held.iter().all(|s| !vault::has(s).unwrap()));
    assert!(slots(&other).is_empty());
    assert_eq!(file.metadata().unwrap().len(), 0);
}

#[tokio::test]
async fn failures_preserve_the_old_revision_and_do_not_orphan_keys() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, None, "1.0.0").await;
    let saved = edit(&m, &item, add("A", KEY)).await.unwrap();
    let old = slots(&m).remove(0);
    for bad in [
        "",
        "Bearer abc",
        "abc\r\nHost: example.invalid",
        vault::FAIL_WRITE,
    ] {
        let error = edit(&m, &saved, add("B", bad)).await.unwrap_err();
        assert!(!error.to_string().contains(vault::FAIL_WRITE));
        assert_eq!(slots(&m), vec![old.clone()]);
    }
    let bad_part = format!("{}{}", "a".repeat(1024), vault::FAIL_WRITE);
    assert!(edit(&m, &saved, add("B", &bad_part)).await.is_err());
    assert_eq!(slots(&m), vec![old.clone()]);
    vault::fail_next_read(old.clone());
    assert!(matches!(
        key(&m, &saved).await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(key(&m, &saved).await.unwrap().as_str(), KEY);

    m.registry
        .with_db(|db| {
            db.execute_batch(
                "CREATE TRIGGER fail_account BEFORE UPDATE ON plugins
                          BEGIN SELECT RAISE(ABORT,'test'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        edit(&m, &saved, add("B", "another")).await,
        Err(PluginError::Storage)
    ));
    assert_eq!(slots(&m), vec![old.clone()]);
    assert_eq!(key(&m, &saved).await.unwrap().as_str(), KEY);
    m.registry
        .with_db(|db| {
            db.execute_batch("DROP TRIGGER fail_account;")?;
            Ok(())
        })
        .unwrap();
    vault::fail_next_delete(old.clone());
    let removed = edit(
        &m,
        &saved,
        ServiceChange::RemoveAccount {
            account_id: active(&saved).into(),
        },
    )
    .await
    .unwrap();
    assert!(vault::has(&old).unwrap());
    assert!(key(&m, &saved).await.is_err());
    assert!(removed.services.unwrap().accounts.is_empty());
    m.list().await.unwrap();
    assert!(!vault::has(&old).unwrap());
    assert!(slots(&m).is_empty());
}

#[tokio::test]
async fn only_a_rejected_current_key_can_be_replaced_with_the_same_alias() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, None, "1.0.0").await;
    let first = edit(&m, &item, add("个人", KEY)).await.unwrap();
    let id = active(&first);
    let target = Target {
        id: ID.into(),
        revision: first.revision.clone(),
    };
    m.registry
        .storage(
            &target,
            Some(id),
            Storage::Set {
                key: "fixture".into(),
                value: "cache".into(),
            },
            None,
            &|| false,
        )
        .unwrap();
    m.registry
        .reject_account(ID, &first.revision, id, "other")
        .unwrap();
    assert_eq!(key(&m, &first).await.unwrap().as_str(), KEY);
    assert!(edit(&m, &first, add("个人", "secret")).await.is_err());
    m.registry
        .reject_account(ID, &first.revision, id, KEY)
        .unwrap();
    assert!(slots(&m).is_empty());
    assert!(matches!(key(&m, &first).await, Err(PluginError::Denied(_))));
    let state = m.list().await.unwrap().remove(0).services.unwrap();
    assert!(state.accounts[0].needs_login && state.has_data);
    let replacement = edit(&m, &first, add("个人", "new-secret")).await.unwrap();
    let state = replacement.services.as_ref().unwrap();
    assert_eq!(state.accounts.len(), 1);
    assert!(!state.accounts[0].needs_login && !state.has_data);
    assert_ne!(active(&replacement), id);
    assert_eq!(key(&m, &replacement).await.unwrap().as_str(), "new-secret");
    change(&m, &replacement, Change::Remove).await;
}

#[tokio::test]
async fn permission_edits_keep_the_same_accounts_but_revoke_inflight_work_and_storage_access() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, None, "1.0.0").await;
    let first = edit(&m, &item, add("A", KEY)).await.unwrap();
    let second = edit(&m, &first, add("B", "second")).await.unwrap();
    let before = slots(&m);
    let cache = |host: &PluginManager, item: &Installed, step| {
        host.registry.storage(
            &Target {
                id: ID.into(),
                revision: item.revision.clone(),
            },
            Some(active(item)),
            step,
            None,
            &|| false,
        )
    };
    cache(
        &m,
        &second,
        Storage::Set {
            key: "note".into(),
            value: "saved".into(),
        },
    )
    .unwrap();
    let session = m.start_model(ID, Some(&second.revision)).await.unwrap();
    let cancelled = session.cancel_receiver();
    // 所有名额耗尽也能撤权。中断旧请求后不读写任一账号的系统槽位。
    let busy = m
        .execution
        .reserve_group(None, false, m.execution.limit - 1)
        .await
        .unwrap();
    let updated = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        m.change(
            ID.into(),
            second.revision.clone(),
            Change::Permissions,
            vec![MODEL_PROVIDER.into(), ACCOUNT_USE.into()],
            request(),
        ),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert!(*cancelled.borrow());
    drop((busy, session));
    assert_ne!(updated.revision, second.revision);
    assert_eq!(active(&updated), active(&second));
    assert_eq!(updated.services.as_ref().unwrap().accounts.len(), 2);
    assert_eq!(slots(&m), before);
    assert!(key(&m, &second).await.is_err());
    assert_eq!(key(&m, &updated).await.unwrap().as_str(), "second");
    let note = || Storage::Get { key: "note".into() };
    assert!(matches!(
        cache(&m, &second, note()),
        Err(PluginError::Conflict)
    ));
    assert!(matches!(
        cache(&m, &updated, note()),
        Err(PluginError::Denied(_))
    ));
    drop(m);

    let m = PluginManager::new(dir.path());
    // 旧版界面仍发送 enable 时也不能清账号。
    let restored = change(&m, &updated, Change::Enable).await.unwrap();
    assert!(cache(&m, &restored, note()).unwrap().contains("saved"));
    let back = edit(
        &m,
        &restored,
        ServiceChange::SelectAccount {
            account_id: active(&first).into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(key(&m, &back).await.unwrap().as_str(), KEY);
    assert!(!cache(&m, &back, note()).unwrap().contains("saved"));
    assert_eq!(slots(&m), before);
    assert_hidden(dir.path(), &back, &[KEY]);
    change(&m, &back, Change::Remove).await;
}

#[tokio::test]
async fn a_permission_edit_cannot_silently_repair_invalid_grants_or_reenable_a_disabled_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, None, "1.0.0").await;
    let item = edit(&m, &item, add("A", KEY)).await.unwrap();
    let before = slots(&m);
    let attempt = |revision: String, permissions| {
        m.change(
            ID.into(),
            revision,
            Change::Permissions,
            permissions,
            request(),
        )
    };
    assert!(matches!(
        attempt(item.revision.clone(), vec![MODEL_PROVIDER.into()]).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(key(&m, &item).await.unwrap().as_str(), KEY);
    m.registry
        .with_db(|db| {
            db.execute("UPDATE plugins SET grants='[]' WHERE id=?1", [ID])?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        attempt(item.revision.clone(), grants()).await,
        Err(PluginError::Conflict)
    ));
    let damaged = m.list().await.unwrap().remove(0);
    assert!(damaged.needs_regrant && damaged.services.is_none());
    assert_eq!(slots(&m), before);
    let fixed = change(&m, &damaged, Change::Enable).await.unwrap();
    assert!(fixed.services.as_ref().unwrap().accounts.is_empty());
    assert!(slots(&m).is_empty());
    let off = change(&m, &fixed, Change::Disable).await.unwrap();
    assert!(matches!(
        attempt(off.revision.clone(), grants()).await,
        Err(PluginError::Conflict)
    ));
    assert!(!m.list().await.unwrap()[0].enabled);
}

#[tokio::test]
async fn package_replacements_and_disabling_revoke_every_account() {
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, None, "1.0.0").await;
    let first = edit(&m, &item, add("A", KEY)).await.unwrap();
    let mut current = install(&m, None, "2.0.0").await;
    assert!(key(&m, &first).await.is_err());
    for op in [Change::Rollback, Change::Disable, Change::Remove] {
        assert!(current.services.as_ref().unwrap().accounts.is_empty());
        let a = edit(&m, &current, add("A", KEY)).await.unwrap();
        let b = edit(&m, &a, add("B", "second")).await.unwrap();
        let next = change(&m, &b, op).await;
        assert!(key(&m, &b).await.is_err());
        assert!(slots(&m).is_empty());
        let Some(next) = next else { break };
        current = if op == Change::Disable {
            change(&m, &next, Change::Enable).await.unwrap()
        } else {
            next
        };
    }
}

type TokenResponse = oneshot::Sender<(StatusCode, String)>;

struct Provider {
    base: String,
    requests: mpsc::Receiver<(String, TokenResponse)>,
    task: JoinHandle<()>,
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Provider {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (send, requests) = mpsc::channel::<(String, TokenResponse)>(4);
        let app = Router::new().route(
            "/token",
            post(move |body: Bytes| async move {
                let fields: HashMap<_, _> =
                    url::form_urlencoded::parse(&body).into_owned().collect();
                if fields.get("client_id").map(String::as_str) != Some("public-client")
                    || fields.get("grant_type").map(String::as_str) != Some("refresh_token")
                {
                    return (StatusCode::BAD_REQUEST, String::new());
                }
                let (reply, rx) = oneshot::channel();
                let refresh = fields["refresh_token"].to_string();
                let _ = send.send((refresh, reply)).await;
                rx.await
                    .unwrap_or((StatusCode::SERVICE_UNAVAILABLE, String::new()))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base,
            requests,
            task,
        }
    }

    async fn next(&mut self, expected: &str) -> TokenResponse {
        let (refresh, reply) =
            tokio::time::timeout(std::time::Duration::from_secs(5), self.requests.recv())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(refresh, expected);
        reply
    }
}

pub(super) fn login(m: &PluginManager, item: &Installed, refresh: Option<&str>) -> Installed {
    let ticket = m.execution.start(request(), None).unwrap();
    m.registry
        .edit_account(
            ID,
            &item.revision,
            ticket,
            AccountEdit::Login {
                label: "个人".into(),
                tokens: Tokens {
                    access: Zeroizing::new(KEY.into()),
                    refresh: refresh.map(|v| Zeroizing::new(v.into())),
                    expires_at: Some(1),
                },
            },
        )
        .unwrap()
}

fn read(m: &PluginManager, item: &Installed) -> JoinHandle<Result<Zeroizing<String>>> {
    let owner = m.clone();
    let item = item.clone();
    tokio::spawn(async move { key(&owner, &item).await })
}

#[tokio::test]
async fn parallel_requests_share_rotation_and_late_rejections_cannot_invalidate_it() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, Some(&provider.base), "1.0.0").await;
    assert!(edit(&m, &item, add("个人", KEY)).await.is_err());
    let account = login(&m, &item, Some(REFRESH));
    let before = slots(&m);
    let first = read(&m, &account);
    let second = read(&m, &account);
    let reply = provider.next(REFRESH).await;
    let reject = |value: &str| {
        m.registry
            .reject_account(ID, &account.revision, active(&account), value)
            .unwrap()
    };
    reject(KEY);
    reply
        .send((
            StatusCode::OK,
            json!({
                "access_token":"access-rotated", "refresh_token":"refresh-rotated","expires_in":3600
            })
            .to_string(),
        ))
        .unwrap();
    for task in [first, second] {
        let value = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(value.as_str(), "access-rotated");
    }
    assert!(provider.requests.try_recv().is_err());
    assert!(before.iter().all(|slot| !vault::has(slot).unwrap()));
    assert_hidden(
        dir.path(),
        &account,
        &[KEY, REFRESH, "access-rotated", "refresh-rotated"],
    );
    reject(KEY);
    assert_eq!(key(&m, &account).await.unwrap().as_str(), "access-rotated");

    reject("access-rotated");
    let read_again = read(&m, &account);
    provider
        .next("refresh-rotated")
        .await
        .send((
            StatusCode::OK,
            json!({"access_token":"third-access","expires_in":3600}).to_string(),
        ))
        .unwrap();
    assert_eq!(read_again.await.unwrap().unwrap().as_str(), "third-access");
    reject("third-access");
    let retry = read(&m, &account);
    provider
        .next("refresh-rotated")
        .await
        .send((
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"invalid_grant"}).to_string(),
        ))
        .unwrap();
    assert!(matches!(retry.await.unwrap(), Err(PluginError::Runtime(_))));
    assert_eq!(slots(&m).len(), 2);
    assert!(
        !m.list().await.unwrap()[0]
            .services
            .as_ref()
            .unwrap()
            .accounts[0]
            .needs_login
    );

    let expired = read(&m, &account);
    provider
        .next("refresh-rotated")
        .await
        .send((
            StatusCode::BAD_REQUEST,
            json!({"error":"invalid_grant"}).to_string(),
        ))
        .unwrap();
    assert!(matches!(
        expired.await.unwrap(),
        Err(PluginError::Denied(_))
    ));
    assert!(slots(&m).is_empty());
    assert!(
        m.list().await.unwrap()[0]
            .services
            .as_ref()
            .unwrap()
            .accounts[0]
            .needs_login
    );
    let replaced = login(&m, &account, None);
    assert_ne!(active(&account), active(&replaced));
    assert!(replaced.services.as_ref().unwrap().accounts[0].needs_login);
    assert!(matches!(
        key(&m, &replaced).await,
        Err(PluginError::Denied(_))
    ));
    assert!(slots(&m).is_empty());
}

#[tokio::test]
async fn cancelling_during_endpoint_discovery_stops_before_sending_the_refresh_secret() {
    let mut provider = Provider::start().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (notify, mut pending) = mpsc::channel::<oneshot::Sender<String>>(1);
    let app = Router::new().route(
        "/.well-known/oauth-authorization-server",
        axum::routing::get(move || async move {
            let (reply, result) = oneshot::channel();
            notify.send(reply).await.unwrap();
            result.await.unwrap()
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install_with_origin(&m, Some(&provider.base), Some(&origin), "1.0.0").await;
    let account = login(&m, &item, Some(REFRESH));
    let request = read(&m, &account);
    let response = tokio::time::timeout(std::time::Duration::from_secs(5), pending.recv())
        .await
        .unwrap()
        .unwrap();
    let lane = m.registry.refreshes.0.lock()[active(&account)]
        .upgrade()
        .unwrap();
    request.abort();
    assert!(request.await.is_err());
    response
        .send(
            json!({
                "issuer":origin,
                "authorization_endpoint":format!("{origin}/authorize"),
                "token_endpoint":format!("{}/token",provider.base),
            })
            .to_string(),
        )
        .unwrap();
    let _done = tokio::time::timeout(std::time::Duration::from_secs(5), lane.lock_owned())
        .await
        .unwrap();
    assert!(provider.requests.try_recv().is_err());
    assert_eq!(slots(&m).len(), 2);
    change(&m, &account, Change::Remove).await;
    server.abort();
}

#[tokio::test]
async fn cancelling_the_request_does_not_drop_an_in_flight_refresh_rotation() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, Some(&provider.base), "1.0.0").await;
    let account = login(&m, &item, Some(REFRESH));
    let request = read(&m, &account);
    let reply = provider.next(REFRESH).await;
    request.abort();
    assert!(request.await.is_err());
    reply.send((StatusCode::OK,json!({
        "access_token":"access-after-cancel","refresh_token":"next-refresh","expires_in":1200
    }).to_string())).unwrap();
    let fresh = tokio::time::timeout(std::time::Duration::from_secs(5), key(&m, &account))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.as_str(), "access-after-cancel");
    assert!(provider.requests.try_recv().is_err());
    change(&m, &account, Change::Remove).await;
}

#[tokio::test]
async fn only_the_authorized_account_keeps_its_rotation_when_switching_or_editing_settings() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, Some(&provider.base), "1.0.0").await;
    let first = login(&m, &item, Some(REFRESH));
    let read_first = read(&m, &first);
    let reply = provider.next(REFRESH).await;
    let second = m
        .registry
        .edit_account(
            ID,
            &first.revision,
            m.execution.start(request(), None).unwrap(),
            AccountEdit::Login {
                label: "公司".into(),
                tokens: Tokens {
                    access: Zeroizing::new("second-access".into()),
                    refresh: None,
                    expires_at: None,
                },
            },
        )
        .unwrap();
    assert_ne!(active(&second), active(&first));
    reply.send((StatusCode::OK,json!({
        "access_token":"first-after-switch","refresh_token":"first-refresh","expires_in":1200
    }).to_string())).unwrap();
    assert!(matches!(
        read_first.await.unwrap(),
        Err(PluginError::Conflict)
    ));
    assert_eq!(key(&m, &second).await.unwrap().as_str(), "second-access");
    let back = edit(
        &m,
        &second,
        ServiceChange::SelectAccount {
            account_id: active(&first).into(),
        },
    )
    .await
    .unwrap();
    let stored = tokio::time::timeout(std::time::Duration::from_secs(5), key(&m, &back))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.as_str(), "first-after-switch");
    m.registry
        .reject_account(ID, &back.revision, active(&back), &stored)
        .unwrap();

    let read_back = read(&m, &back);
    let reply = provider.next("first-refresh").await;
    let edited = edit(
        &m,
        &back,
        ServiceChange::Settings {
            values: Default::default(),
        },
    )
    .await
    .unwrap();
    let cleared = edit(&m, &edited, ServiceChange::ClearData).await.unwrap();
    reply
        .send((
            StatusCode::OK,
            json!({
                "access_token":"first-after-settings","expires_in":1200
            })
            .to_string(),
        ))
        .unwrap();
    assert!(matches!(
        read_back.await.unwrap(),
        Err(PluginError::Conflict)
    ));
    let stored = tokio::time::timeout(std::time::Duration::from_secs(5), key(&m, &cleared))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.as_str(), "first-after-settings");
    assert!(provider.requests.try_recv().is_err());
    change(&m, &cleared, Change::Remove).await;
}

#[tokio::test]
async fn revoke_during_refresh_prevents_late_credentials_from_being_published() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, Some(&provider.base), "1.0.0").await;
    let account = login(&m, &item, Some(REFRESH));
    let request = read(&m, &account);
    let reply = provider.next(REFRESH).await;
    let disabled = change(&m, &account, Change::Disable).await.unwrap();
    reply
        .send((
            StatusCode::OK,
            json!({
                "access_token":"late", "refresh_token":"late-refresh", "expires_in":1200
            })
            .to_string(),
        ))
        .unwrap();
    assert!(matches!(request.await.unwrap(), Err(PluginError::Conflict)));
    assert!(slots(&m).is_empty());
    let enabled = change(&m, &disabled, Change::Enable).await.unwrap();
    assert!(enabled.services.unwrap().accounts.is_empty());
}

#[tokio::test]
async fn the_same_package_and_alias_with_new_authorization_cannot_adopt_a_previous_rotation() {
    let mut provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let m = PluginManager::new(dir.path());
    let item = install(&m, Some(&provider.base), "1.0.0").await;
    let first = login(&m, &item, Some(REFRESH));
    let inflight = read(&m, &first);
    let reply = provider.next(REFRESH).await;
    let disabled = change(&m, &first, Change::Disable).await.unwrap();
    let reset = change(&m, &disabled, Change::Enable).await.unwrap();
    assert_eq!(reset.digest, first.digest);
    let next = login(&m, &reset, Some("new-login-refresh"));
    let new_slots = slots(&m);
    assert_ne!(active(&first), active(&next));
    reply
        .send((
            StatusCode::OK,
            json!({"access_token":"invalid-late-secret","expires_in":1200}).to_string(),
        ))
        .unwrap();
    assert!(matches!(
        inflight.await.unwrap(),
        Err(PluginError::Conflict)
    ));
    assert_eq!(slots(&m), new_slots);
    let current = read(&m, &next);
    provider
        .next("new-login-refresh")
        .await
        .send((
            StatusCode::OK,
            json!({"access_token":"right-access","expires_in":1200}).to_string(),
        ))
        .unwrap();
    assert_eq!(current.await.unwrap().unwrap().as_str(), "right-access");
    change(&m, &next, Change::Remove).await;
}
