//! 安装只有目录声明的本机包，模拟用户自己预览、决定授权，再调用和撤销。
use super::*;
use zeroize::Zeroizing;

#[path = "catalog_live.rs"]
mod live;

const ID: &str = "catalog.local";
const UI: &str = "ui:info";
const PROVIDE: &str = "provide:lookup";

fn entries() -> Value {
    json!({
        "tools":[{"id":"lookup","name":"检索","description":"离线查找","op":3,
            "parameters":{"type":"object","properties":{"query":{"type":"string"}}}}],
        "provides":[{"id":"lookup","name":"本地查找","op":4,"version":"1.0.0"}],
        "ui":[{"id":"info","label":"本地信息","slot":"app.workspace",
            "view":{"kind":"text","text":"信息"}}]
    })
}

fn archive(result: Value, configure: impl FnOnce(&mut Value)) -> Vec<u8> {
    let reply = json!({"result":result}).to_string();
    let code = format!(
        r#"(data (i32.const 8192) {reply:?})
        (data (i32.const 16384) {DONE:?})
        (func (export "run") (param i32 i32) (result i32)
            local.get 0 i32.const 2 i32.eq if
                i32.const 0 i32.const 8192 i32.const {size} memory.copy i32.const {size} return
            end
            local.get 0 i32.const 3 i32.ne if unreachable end
            i32.const 0 i32.const 16384 i32.const {done_size} memory.copy i32.const {done_size})"#,
        size = reply.len(),
        done_size = DONE.len(),
    );
    bundle_with(ID, "1.0.0", &code, |m| {
        m["actions"] = json!([]);
        m["services"] = json!({"catalog":{"op":2}});
        m["permissions"]["optional"] = json!([CATALOG_PUBLISH, "host.info"]);
        configure(m);
    })
}

async fn start(host: &PluginManager, result: Value) -> Installed {
    install_with_grants(host, &archive(result, |_| {}), vec![CATALOG_PUBLISH.into()])
        .await
        .unwrap()
}

async fn review(host: &PluginManager, item: &Installed, reset: bool) -> Result<CatalogPreview> {
    host.catalog_preview(ID.into(), item.revision.clone(), reset, request())
        .await
}

async fn apply(
    host: &PluginManager,
    item: &Installed,
    preview: &CatalogPreview,
    grants: &[&str],
) -> Result<Installed> {
    host.catalog_apply(
        ID.into(),
        item.revision.clone(),
        preview.token.clone(),
        grants.iter().map(|g| g.to_string()).collect(),
        request(),
    )
    .await
}

#[tokio::test]
async fn catalog_preview_is_inert_until_user_accepts_then_restarts_and_revokes() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let old = start(&host, entries()).await;
    let preview = review(&host, &old, false).await.unwrap();
    assert_eq!(preview.dynamic_permissions, [TOOL, PROVIDE, UI]);
    assert_eq!(preview.grants, [CATALOG_PUBLISH]);
    assert!(!host.list().await.unwrap()[0].has_catalog);
    assert!(host.ui_list().await.unwrap().is_empty());
    assert!(lookup(&host, &old, Default::default()).await.is_err());
    let active = apply(&host, &old, &preview, &[CATALOG_PUBLISH, TOOL, UI])
        .await
        .unwrap();
    assert!(active.has_catalog);
    assert_eq!(active.digest, old.digest);
    assert_ne!(active.revision, old.revision);
    assert!(apply(&host, &old, &preview, &[CATALOG_PUBLISH])
        .await
        .is_err());
    assert!(lookup(&host, &old, Default::default()).await.is_err());
    let reopened = PluginManager::new(dir.path());
    let items = reopened.extension_snapshot().await.unwrap().0;
    assert_eq!(items[0].manifest, preview.manifest);
    assert_eq!(reopened.ui_list().await.unwrap().len(), 1);
    assert_eq!(
        lookup(&reopened, &active, Default::default())
            .await
            .unwrap()
            .result,
        json!({"text":"已完成"})
    );
    assert_eq!(
        lookup(&reopened, &active, Default::default())
            .await
            .unwrap()
            .result,
        json!({"text":"已完成"})
    );
    let unchanged = review(&reopened, &active, false).await.unwrap();
    assert_eq!(unchanged.grants, active.grants);
    let clearing = review(&reopened, &active, true).await.unwrap();
    assert!(clearing.dynamic_permissions.is_empty());
    assert_eq!(clearing.manifest, old.manifest);
    let clean = apply(&reopened, &active, &clearing, &[CATALOG_PUBLISH])
        .await
        .unwrap();
    assert!(!clean.has_catalog);
    assert!(host.ui_list().await.unwrap().is_empty());
    assert!(lookup(&host, &active, Default::default()).await.is_err());
    assert!(lookup(&host, &clean, Default::default()).await.is_err());
}

#[tokio::test]
async fn catalog_definition_change_requires_new_consent_for_that_entry_only() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let old = start(&host, entries()).await;
    let preview = review(&host, &old, false).await.unwrap();
    let active = apply(&host, &old, &preview, &[CATALOG_PUBLISH, TOOL, PROVIDE, UI])
        .await
        .unwrap();
    // 模拟上次批准时同名工具还不接受 query，其他入口与本次完全相同。
    let mut previous = entries();
    previous["tools"][0]["parameters"] = json!({"type":"object"});
    host.registry
        .with_db(|db| {
            assert_eq!(
                db.execute(
                    "UPDATE plugin_catalogs SET payload=?1 WHERE id=?2 AND revision=?3",
                    rusqlite::params![previous.to_string(), ID, &active.revision],
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    let next = review(&host, &active, false).await.unwrap();
    let changes = serde_json::to_value(&next).unwrap();
    assert_eq!(
        changes["changes"],
        json!({"added": [], "removed": [], "changed": ["工具 · 检索 · lookup"]})
    );
    assert_eq!(next.grants, [CATALOG_PUBLISH, PROVIDE, UI]);
    let selected: Vec<_> = next.grants.iter().map(String::as_str).collect();
    let updated = apply(&host, &active, &next, &selected).await.unwrap();
    assert!(lookup(&host, &updated, Default::default()).await.is_err());
    assert_eq!(host.ui_list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn catalog_tokens_cannot_replay_inject_grants_or_survive_another_process() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let old = start(&host, entries()).await;
    let discarded = review(&host, &old, false).await.unwrap();
    host.catalog_discard(&discarded.token);
    assert!(apply(&host, &old, &discarded, &[CATALOG_PUBLISH])
        .await
        .is_err());
    for grants in [
        vec![CATALOG_PUBLISH, "host.info"],
        vec![TOOL],
        vec![CATALOG_PUBLISH, TOOL, TOOL],
    ] {
        let preview = review(&host, &old, false).await.unwrap();
        assert!(apply(&host, &old, &preview, &grants).await.is_err());
        assert!(apply(&host, &old, &preview, &[CATALOG_PUBLISH])
            .await
            .is_err());
    }
    let stale = review(&host, &old, false).await.unwrap();
    PluginManager::new(dir.path())
        .change(
            ID.into(),
            old.revision.clone(),
            Change::Disable,
            vec![],
            request(),
        )
        .await
        .unwrap();
    assert!(apply(&host, &old, &stale, &[CATALOG_PUBLISH, TOOL])
        .await
        .is_err());
    assert!(!host.list().await.unwrap()[0].enabled);
}

#[tokio::test]
async fn catalog_fails_closed_on_code_routes_undeclared_models_and_conflicting_operations() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let mut duplicate = entries();
    duplicate["tools"][0]["op"] = json!(2);
    let mut script = entries();
    script["ui"][0].as_object_mut().unwrap().remove("view");
    script["ui"][0]["web"] = json!({"html":"<p>内容</p>","script":"0"});
    for invalid in [
        json!({"routes":[]}),
        json!({"hooks":[]}),
        json!({"permissions":{}}),
        json!({"modelProviders":[{"id":"test","name":"模型","route":"new","modelsOp":5,"requestOp":6,"eventOp":7}]}),
        json!({"tools":[["fetch","工具","读取",{},3]]}),
        duplicate,
        script,
        json!([]),
    ] {
        let old = start(&host, invalid.clone()).await;
        assert!(review(&host, &old, false).await.is_err(), "{invalid}");
        let now = host.list().await.unwrap().remove(0);
        assert_eq!(now.revision, old.revision);
        assert!(!now.has_catalog);
        assert!(review(&host, &old, true).await.is_ok());
    }
}

#[tokio::test]
async fn catalog_model_requires_a_fixed_previously_authorized_route() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let result = json!({"modelProviders":[{"id":"one","name":"候选","route":"models","modelsOp":5,"requestOp":6,"eventOp":7}]});
    let bytes = archive(result, |m| {
        m["services"]["catalog"]["models"] = json!(true);
        m["services"]["routes"] = json!([{"id":"models","method":"POST","name":"测试","endpoint":"https://example.invalid/model"}]);
        m["permissions"] =
            json!({"required":[MODEL_PROVIDER,CATALOG_PUBLISH],"optional":["network:models"]});
    });
    let old = install_with_grants(
        &host,
        &bytes,
        vec![MODEL_PROVIDER.into(), CATALOG_PUBLISH.into()],
    )
    .await
    .unwrap();
    assert!(review(&host, &old, false).await.is_err());
    let with_network = host
        .change(
            ID.into(),
            old.revision,
            Change::Permissions,
            vec![
                MODEL_PROVIDER.into(),
                CATALOG_PUBLISH.into(),
                "network:models".into(),
            ],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    let preview = review(&host, &with_network, false).await.unwrap();
    assert!(preview.dynamic_permissions.is_empty());
    let active = apply(
        &host,
        &with_network,
        &preview,
        &[MODEL_PROVIDER, CATALOG_PUBLISH, "network:models"],
    )
    .await
    .unwrap();
    assert!(active.has_catalog);
    assert_eq!(
        active.manifest.services.unwrap().model_providers[0].id,
        "one"
    );
}

async fn add_account(host: &PluginManager, item: &Installed, label: &str) -> Installed {
    host.configure(
        ID.into(),
        item.revision.clone(),
        ServiceChange::AddKey {
            label: label.into(),
            key: Zeroizing::new("isolated-catalog-test".into()),
        },
        request(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn catalog_switches_accounts_without_inheriting_dynamic_grants_or_exporting_old_requests() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bytes = archive(entries(), |m| {
        m["services"]["accounts"] = json!({});
        m["services"]["routes"] = json!([{"id":"read","method":"GET","name":"目录","endpoint":"https://example.invalid/read","useAccount":true}]);
        m["permissions"] =
            json!({"required":[ACCOUNT_USE],"optional":[CATALOG_PUBLISH,"network:read"]});
    });
    let old = install_with_grants(
        &host,
        &bytes,
        vec![ACCOUNT_USE.into(), CATALOG_PUBLISH.into()],
    )
    .await
    .unwrap();
    let first = add_account(&host, &old, "一").await;
    let preview = review(&host, &first, false).await.unwrap();
    let active = apply(
        &host,
        &first,
        &preview,
        &[ACCOUNT_USE, CATALOG_PUBLISH, TOOL, UI],
    )
    .await
    .unwrap();
    let first_id = first
        .services
        .as_ref()
        .unwrap()
        .active_account
        .clone()
        .unwrap();
    let configured = host
        .configure(
            ID.into(),
            active.revision,
            ServiceChange::Settings {
                values: Default::default(),
            },
            request(),
        )
        .await
        .unwrap();
    assert!(configured.has_catalog);
    assert_eq!(
        configured
            .services
            .as_ref()
            .unwrap()
            .active_account
            .as_ref(),
        Some(&first_id)
    );
    let reloaded = host
        .reload(
            async { Ok(bytes.clone()) },
            ID.into(),
            configured.revision.clone(),
            configured.digest.clone(),
            configured.grants.clone(),
            request(),
        )
        .await
        .unwrap();
    assert!(reloaded.has_catalog);
    assert_eq!(
        reloaded.services.as_ref().unwrap().active_account.as_ref(),
        Some(&first_id)
    );
    assert!(lookup(&host, &reloaded, Default::default()).await.is_ok());
    let stale = review(&host, &reloaded, false).await.unwrap();
    let second = add_account(&host, &reloaded, "二").await;
    assert!(!second.has_catalog);
    assert!(second.dynamic_permissions.is_empty());
    assert_eq!(second.grants, [ACCOUNT_USE, CATALOG_PUBLISH]);
    assert_eq!(second.services.as_ref().unwrap().accounts.len(), 2);
    assert!(host.ui_list().await.unwrap().is_empty());
    assert!(apply(
        &host,
        &reloaded,
        &stale,
        &[ACCOUNT_USE, CATALOG_PUBLISH, TOOL]
    )
    .await
    .is_err());
    let back = host
        .configure(
            ID.into(),
            second.revision,
            ServiceChange::SelectAccount {
                account_id: first_id,
            },
            request(),
        )
        .await
        .unwrap();
    assert!(!back.has_catalog);
    assert!(lookup(&host, &back, Default::default()).await.is_err());
}

#[tokio::test]
async fn revoking_publish_removes_old_entries_and_cannot_retain_any_dynamic_grant() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let old = start(&host, entries()).await;
    let preview = review(&host, &old, false).await.unwrap();
    let active = apply(&host, &old, &preview, &[CATALOG_PUBLISH, TOOL, UI])
        .await
        .unwrap();
    assert!(host
        .change(
            ID.into(),
            active.revision.clone(),
            Change::Permissions,
            vec![TOOL.into()],
            request()
        )
        .await
        .is_err());
    assert_eq!(host.ui_list().await.unwrap().len(), 1);
    let changed = host
        .change(
            ID.into(),
            active.revision,
            Change::Permissions,
            vec![],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(!changed.has_catalog);
    assert!(changed.problem.is_none());
    assert!(host.ui_list().await.unwrap().is_empty());
    assert!(review(&host, &changed, false).await.is_err());
}

#[tokio::test]
async fn reload_does_not_let_changed_code_or_grants_inherit_provider_selection() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bytes = archive(entries(), |m| {
        m["services"]["providers"] = json!([{"kind":"memory","op":14}]);
        m["permissions"]["optional"] = json!([CATALOG_PUBLISH, MEMORY]);
    });
    let old = install_with_grants(&host, &bytes, vec![MEMORY.into()])
        .await
        .unwrap();
    let target = choose_memory(&host, &old).await;
    let reload = |archive: Vec<u8>, grants| {
        host.reload(
            async move { Ok(archive) },
            ID.into(),
            old.revision.clone(),
            old.digest.clone(),
            grants,
            request(),
        )
    };
    assert!(reload(archive(json!({}), |_| {}), old.grants.clone())
        .await
        .is_err());
    assert!(
        reload(bytes.clone(), vec![MEMORY.into(), CATALOG_PUBLISH.into()])
            .await
            .is_err()
    );
    assert_eq!(host.list().await.unwrap()[0].revision, old.revision);
    let next = reload(bytes.clone(), old.grants.clone()).await.unwrap();
    assert_eq!(old.digest, next.digest);
    assert_ne!(old.revision, next.revision);
    assert_eq!(
        host.provider_binding(ProviderKind::Memory)
            .await
            .unwrap()
            .target()
            .unwrap()
            .revision,
        next.revision
    );
    assert!(host
        .verify_extension_target(&target, ExtensionCall::Provider(ProviderKind::Memory))
        .await
        .is_err());
    assert!(reload(bytes, old.grants).await.is_err());
}

#[tokio::test]
async fn repairing_authorization_starts_from_the_package_without_stale_dynamic_switches() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let old = start(&host, entries()).await;
    let preview = review(&host, &old, false).await.unwrap();
    let active = apply(&host, &old, &preview, &[CATALOG_PUBLISH, TOOL, UI])
        .await
        .unwrap();
    host.registry
        .with_db(|db| {
            db.execute("UPDATE plugins SET grants='non-json' WHERE id=?1", [ID])?;
            Ok(())
        })
        .unwrap();
    let invalid = host.list().await.unwrap().remove(0);
    assert!(invalid.needs_regrant);
    assert!(!invalid.has_catalog);
    assert_eq!(invalid.manifest, old.manifest);
    let repaired = |grants| {
        host.change(
            ID.into(),
            active.revision.clone(),
            Change::Enable,
            grants,
            request(),
        )
    };
    assert!(repaired(vec![CATALOG_PUBLISH.into(), UI.into()])
        .await
        .is_err());
    assert_eq!(host.list().await.unwrap()[0].revision, active.revision);
    let next = repaired(vec![CATALOG_PUBLISH.into()])
        .await
        .unwrap()
        .unwrap();
    assert!(!next.needs_regrant);
    assert!(next.problem.is_none());
    assert!(!next.has_catalog);
    assert!(host.ui_list().await.unwrap().is_empty());
    assert_eq!(
        review(&host, &next, false)
            .await
            .unwrap()
            .dynamic_permissions,
        [TOOL, PROVIDE, UI]
    );
}
