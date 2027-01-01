//! 只审批合成目标，不构造网络请求。除跨进程用例的临时插件库外，均用内存库。
use super::*;
use crate::plugins::{
    tests::{bundle_with, install_with_grants, ECHO},
    Change, ProviderKind, ServiceChange,
};
use serde_json::json;
use tokio::time::{advance, timeout};

const ID: &str = "test.resources";
const ORIGIN: &str = "https://example.invalid";

fn request_id() -> String {
    Uuid::new_v4().to_string()
}

fn isolated(dir: &tempfile::TempDir) -> PluginManager {
    let mut host = PluginManager::new(dir.path());
    Arc::get_mut(&mut host.registry).unwrap().simulation =
        Some(Arc::new(|_| panic!("资源审批不应执行传输")));
    host
}

fn resource_package(id: &str, version: &str, account: bool) -> Vec<u8> {
    bundle_with(id, version, ECHO, |m| {
        m["api"] = json!("^2.14");
        m["permissions"] = json!({"required":[],"optional":[package::NETWORK_REQUEST]});
        m["services"] = json!({"resources":["network"]});
        if account {
            m["permissions"] = json!({
                "required":[package::ACCOUNT_USE],
                "optional":[package::NETWORK_REQUEST,"network:offline"]
            });
            m["services"]["accounts"] = json!({});
            m["services"]["routes"] = json!([{
                "id":"offline", "name":"未授权", "useAccount":true, "method":"GET",
                "endpoint":"https://example.invalid/offline"
            }]);
        }
    })
}

async fn install(host: &PluginManager, id: &str, account: bool, grant: bool) -> Installed {
    let bytes = resource_package(id, "1.0.0", account);
    let mut grants = Vec::new();
    if account {
        grants.push(package::ACCOUNT_USE.into());
    }
    if grant {
        grants.push(package::NETWORK_REQUEST.into());
    }
    install_with_grants(host, &bytes, grants).await.unwrap()
}

fn access(host: &PluginManager, item: &Installed) -> Authority {
    Authority {
        registry: host.registry.clone(),
        target: item.into(),
        kind: None,
        chain: None,
        memory: None,
        job_attempt: None,
    }
}

async fn next(host: &PluginManager) -> ResourceRequest {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(request) = host.resource_requests().pop() {
                return request;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("没有收到资源申请")
}

async fn decide(
    host: &PluginManager,
    authority: &Authority,
    cancel: &watch::Receiver<bool>,
    origin: &str,
    method: &str,
    decision: &str,
) -> Result<Permit> {
    let consent = async {
        let request = next(host).await;
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "ticket":request.ticket, "pluginId":authority.target.id, "pluginName":"本机测试",
                "revision":authority.target.revision, "origin":origin, "method":method
            })
        );
        host.resource_reply(&request.ticket, decision)
            .await
            .unwrap();
        assert!(host
            .resource_reply(&request.ticket, "session")
            .await
            .is_err());
    };
    let (result, ()) = tokio::join!(authorize(authority, origin, method, cancel), consent);
    assert!(host.resource_requests().is_empty());
    result
}

#[tokio::test]
async fn declaration_is_not_a_grant_and_headless_hosts_never_wait_for_consent() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated(&dir);
    let item = install(&host, ID, false, true).await;
    let authority = access(&host, &item);
    let (_tx, cancel) = watch::channel(false);
    assert!(matches!(
        authorize(&authority, ORIGIN, "GET", &cancel).await,
        Err(PluginError::Denied(_))
    ));
    host.observe_resources(|| {});
    let ungranted = install(&host, "test.ungranted", false, false).await;
    assert!(matches!(
        authorize(&access(&host, &ungranted), ORIGIN, "GET", &cancel).await,
        Err(PluginError::Denied(_))
    ));
    for (origin, method) in [
        ("https://example.invalid/path", "GET"),
        ("https://example.invalid?name=value", "GET"),
        ("https://name@example.invalid", "GET"),
        ("https://example.invalid:443", "GET"),
        (ORIGIN, "GET /path"),
    ] {
        assert!(matches!(
            authorize(&authority, origin, method, &cancel).await,
            Err(PluginError::Invalid(_))
        ));
    }
    assert!(host.resource_requests().is_empty());
}

#[tokio::test]
async fn once_and_deny_do_not_cache_and_a_new_session_never_revives_old_permits() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated(&dir);
    host.observe_resources(|| {});
    let item = install(&host, ID, false, true).await;
    let authority = access(&host, &item);
    let (tx, cancel) = watch::channel(false);
    assert!(matches!(
        decide(&host, &authority, &cancel, ORIGIN, "GET", "deny").await,
        Err(PluginError::Denied(_))
    ));
    let once = decide(&host, &authority, &cancel, ORIGIN, "GET", "once")
        .await
        .unwrap();
    once.verify().await.unwrap();
    assert!(host.resource_grants(ID, &item.revision).unwrap().is_empty());
    let session = decide(&host, &authority, &cancel, ORIGIN, "GET", "session")
        .await
        .unwrap();
    let cached = authorize(&authority, ORIGIN, "GET", &cancel).await.unwrap();
    let grants = host.resource_grants(ID, &item.revision).unwrap();
    assert_eq!(grants.len(), 1);
    let token = &grants[0].token;
    assert_eq!(
        serde_json::to_value(&grants[0]).unwrap(),
        json!({
            "token":token, "origin":ORIGIN, "method":"GET"
        })
    );
    assert!(host
        .resource_revoke("another", &item.revision, token)
        .is_err());
    assert!(host.resource_revoke(ID, "old", token).is_err());
    session.verify().await.unwrap();
    for (origin, method) in [(ORIGIN, "POST"), ("https://example.invalid:8443", "GET")] {
        assert!(matches!(
            decide(&host, &authority, &cancel, origin, method, "deny").await,
            Err(PluginError::Denied(_))
        ));
    }
    let other = install(&host, "test.other", false, true).await;
    assert!(matches!(
        decide(
            &host,
            &access(&host, &other),
            &cancel,
            ORIGIN,
            "GET",
            "deny"
        )
        .await,
        Err(PluginError::Denied(_))
    ));
    // 同一个安装修订也不能借用已经失效的服务选择。
    let mut stale = authority.clone();
    stale.kind = Some(ProviderKind::Memory);
    stale.target.selection = Some(request_id());
    assert!(matches!(
        authorize(&stale, ORIGIN, "GET", &cancel).await,
        Err(PluginError::Conflict)
    ));
    host.resource_revoke(ID, &item.revision, token).unwrap();
    assert!(session.verify().await.is_err());
    let fresh = decide(&host, &authority, &cancel, ORIGIN, "GET", "session")
        .await
        .unwrap();
    assert_ne!(
        &host.resource_grants(ID, &item.revision).unwrap()[0].token,
        token
    );
    assert!(host.resource_revoke(ID, &item.revision, token).is_err());
    assert!(session.clone().verify().await.is_err());
    assert!(cached.verify().await.is_err());
    fresh.verify().await.unwrap();
    tx.send(true).unwrap();
    assert!(matches!(once.verify().await, Err(PluginError::Cancelled)));
    assert!(matches!(fresh.verify().await, Err(PluginError::Cancelled)));
}

#[tokio::test]
async fn cancellation_timeout_drop_and_close_each_retire_the_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated(&dir);
    let item = install(&host, ID, false, true).await;
    let authority = access(&host, &item);
    host.observe_resources(|| {});
    let (_sender, live) = watch::channel(false);
    let current = decide(&host, &authority, &live, ORIGIN, "POST", "session")
        .await
        .unwrap();
    tokio::time::pause();
    for reason in ["drop", "cancel", "timeout", "close"] {
        let (tx, cancel) = watch::channel(false);
        let mut waiting = Box::pin(authorize(&authority, ORIGIN, "GET", &cancel));
        let request = tokio::select! {
            request = next(&host) => request,
            _ = &mut waiting => panic!("尚未审批就结束等待"),
        };
        assert!(host.resource_reply(&request.ticket, "bogus").await.is_err());
        assert_eq!(host.resource_requests().len(), 1);
        match reason {
            "drop" => drop(waiting),
            _ => {
                match reason {
                    "cancel" => tx.send(true).unwrap(),
                    "timeout" => advance(APPROVAL_TIMEOUT).await,
                    _ => host.shutdown(),
                }
                assert!(matches!(waiting.await, Err(PluginError::Cancelled)));
            }
        }
        assert!(host.registry.resources.state.lock().queue.is_empty());
        assert!(host
            .resource_reply(&request.ticket, "session")
            .await
            .is_err());
    }
    assert!(current.verify().await.is_err());
    assert!(host.resource_grants(ID, &item.revision).unwrap().is_empty());
    assert!(matches!(
        authorize(&authority, ORIGIN, "POST", &live).await,
        Err(PluginError::Cancelled)
    ));
}

async fn post_session(
    host: &PluginManager,
    item: &Installed,
    cancel: &watch::Receiver<bool>,
) -> Permit {
    let authority = access(host, item);
    let permit = decide(host, &authority, cancel, ORIGIN, "POST", "session")
        .await
        .unwrap();
    let state = &host.registry.resources.state;
    assert!(state.lock().grants.contains_key(&permit.scope));
    permit
}

#[tokio::test]
async fn switching_accounts_and_back_cannot_revive_a_previous_session() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated(&dir);
    host.observe_resources(|| {});
    let mut item = install(&host, ID, true, true).await;
    let first = request_id();
    let second = request_id();
    // 只填合成摘要。未授权固定路由，也不读写任何账号凭据。
    host.registry
        .with_db(|db| {
            db.execute(
            "INSERT INTO plugin_accounts(plugin_id,revision,account_id,label,active,access_slot)
             VALUES(?1,?2,?3,'甲',1,'offline-a'),(?1,?2,?4,'乙',0,'offline-b')",
            rusqlite::params![ID, item.revision, first, second],
        )?;
            Ok(())
        })
        .unwrap();
    let (_tx, cancel) = watch::channel(false);
    let old = post_session(&host, &item, &cancel).await;
    for account_id in [second, first] {
        item = host
            .configure(
                ID.into(),
                item.revision.clone(),
                ServiceChange::SelectAccount { account_id },
                request_id(),
            )
            .await
            .unwrap();
        // 公开列表只显示当前修订，不能据此判断旧授权已从进程内移除。
        assert!(host.registry.resources.state.lock().grants.is_empty());
        assert!(old.verify().await.is_err());
        assert!(host.resource_grants(ID, &item.revision).unwrap().is_empty());
        assert!(matches!(
            decide(
                &host,
                &access(&host, &item),
                &cancel,
                ORIGIN,
                "POST",
                "deny"
            )
            .await,
            Err(PluginError::Denied(_))
        ));
    }
}

#[tokio::test]
async fn local_replacement_and_revocation_remove_only_the_changed_plugins_grants() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated(&dir);
    host.observe_resources(|| {});
    let item = install(&host, ID, false, true).await;
    let other = install(&host, "test.other", false, true).await;
    let (_tx, cancel) = watch::channel(false);
    let unaffected = post_session(&host, &other, &cancel).await;
    let old = post_session(&host, &item, &cancel).await;
    let state = &host.registry.resources.state;

    let bytes = resource_package(ID, "1.1.0", false);
    let updated = install_with_grants(&host, &bytes, item.grants.clone())
        .await
        .unwrap();
    assert_ne!(updated.digest, item.digest);
    assert!(!state.lock().grants.contains_key(&old.scope));
    assert!(old.verify().await.is_err());
    assert!(host
        .resource_grants(ID, &updated.revision)
        .unwrap()
        .is_empty());
    unaffected.verify().await.unwrap();

    let fresh = post_session(&host, &updated, &cancel).await;
    let revoked = host
        .change(
            ID.into(),
            updated.revision,
            Change::Permissions,
            vec![],
            request_id(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(!state.lock().grants.contains_key(&fresh.scope));
    assert!(fresh.verify().await.is_err());
    assert!(matches!(
        host.resource_grants(ID, &revoked.revision),
        Err(PluginError::Denied(_))
    ));
    unaffected.verify().await.unwrap();
}

#[tokio::test]
async fn a_second_host_shares_the_revision_but_neither_approval_nor_cancel_signals() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    host.observe_resources(|| {});
    let item = install(&host, ID, false, true).await;
    let authority = access(&host, &item);
    let (_tx, cancel) = watch::channel(false);
    let old = decide(&host, &authority, &cancel, ORIGIN, "POST", "session")
        .await
        .unwrap();
    let other = PluginManager::new(dir.path());
    assert!(other
        .resource_grants(ID, &item.revision)
        .unwrap()
        .is_empty());
    let mut waiting = Box::pin(authorize(&authority, ORIGIN, "GET", &cancel));
    let request = tokio::select! {
        request = next(&host) => request,
        _ = &mut waiting => panic!("尚未审批就结束等待"),
    };
    other
        .change(
            ID.into(),
            item.revision.clone(),
            Change::Permissions,
            vec![],
            request_id(),
        )
        .await
        .unwrap();
    assert!(matches!(
        host.resource_reply(&request.ticket, "session").await,
        Err(PluginError::Conflict)
    ));
    assert!(waiting.await.is_err());
    assert!(old.verify().await.is_err());
    assert!(host.resource_grants(ID, &item.revision).is_err());
    assert!(host.registry.resources.state.lock().grants.is_empty());
    assert!(host.resource_requests().is_empty());
}
