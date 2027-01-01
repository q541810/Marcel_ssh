use super::*;
use crate::plugins::tests::{bundle_with, ECHO};
use crate::plugins::{Change, HookEvent, ServiceChange};
use serde_json::json;
use ProviderKind::{Memory, WebFetch, WebSearch};

fn request() -> String {
    Uuid::new_v4().to_string()
}

fn bundle(version: &str) -> Vec<u8> {
    bundle_with("demo.providers", version, ECHO, |m| {
        m["api"] = json!("^2.3");
        m["permissions"]["optional"] = json!(["provider:memory", "provider:webSearch"]);
        m["services"] = json!({
            "providers":[{"kind":"memory","op":2},{"kind":"webSearch","op":3}],
            "settings":[{"id":"title","kind":"text","label":"名称","default":"原名"}]
        });
    })
}

const BOTH: &[&str] = &["provider:memory", "provider:webSearch"];

async fn install(manager: &PluginManager, bytes: &[u8], grants: &[&str]) -> Installed {
    let preview = manager
        .inspect(async { Ok(bytes.to_vec()) }, request())
        .await
        .unwrap();
    manager
        .install(
            async { Ok(bytes.to_vec()) },
            preview.digest,
            preview.current.map(|old| old.revision),
            grants.iter().map(|s| s.to_string()).collect(),
            request(),
        )
        .await
        .unwrap()
}

async fn change(manager: &PluginManager, item: &Installed, op: Change) -> Option<Installed> {
    let grants = if matches!(op, Change::Disable | Change::Remove) {
        vec![]
    } else {
        BOTH.iter().map(|s| s.to_string()).collect()
    };
    manager
        .change(
            item.manifest.id.clone(),
            item.revision.clone(),
            op,
            grants,
            request(),
        )
        .await
        .unwrap()
}

fn find(rows: Vec<ProviderBinding>, kind: ProviderKind) -> ProviderBinding {
    rows.into_iter().find(|row| row.kind == kind).unwrap()
}

async fn read(manager: &PluginManager, kind: ProviderKind) -> ProviderBinding {
    find(manager.provider_bindings().await.unwrap(), kind)
}

async fn choose(manager: &PluginManager, kind: ProviderKind, item: &Installed) -> ProviderBinding {
    let token = read(manager, kind).await.selection;
    let rows = manager
        .select_provider(kind, token, Some(item.into()))
        .await
        .unwrap();
    let binding = find(rows, kind);
    assert_eq!(binding.target().unwrap().revision, item.revision);
    binding
}

async fn unavailable(manager: &PluginManager, original: &ProviderBinding) {
    let binding = read(manager, original.kind).await;
    assert_eq!(binding.plugin_id, original.plugin_id);
    assert_eq!(binding.name, original.name);
    assert!(binding.plugin_id.is_some() && binding.revision.is_none());
    assert!(binding.target().is_err());
    assert!(matches!(
        manager
            .provider_guard(original.kind, &original.target().unwrap())
            .await,
        Err(PluginError::Conflict)
    ));
}

#[tokio::test]
async fn restore_all_is_atomic_keeps_unaffected_tokens_and_accepts_uninstalled_targets() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host, &bundle("1.0.0"), BOTH).await;
    let snapshot = |rows: Vec<ProviderBinding>| {
        rows.into_iter()
            .map(|b| (b.kind, b.selection))
            .collect::<Vec<_>>()
    };
    let memory = choose(&host, Memory, &item).await;
    let running = host
        .provider_guard(Memory, &memory.target().unwrap())
        .await
        .unwrap();
    let old = snapshot(host.provider_bindings().await.unwrap());
    let other = PluginManager::new(dir.path());
    let search = choose(&other, WebSearch, &item).await;
    let both = host.provider_bindings().await.unwrap();
    let mut duplicate = snapshot(both.clone());
    duplicate[1] = duplicate[0].clone();
    for stale in [old, duplicate, vec![]] {
        assert!(matches!(
            host.reset_providers(stale).await,
            Err(PluginError::Conflict)
        ));
        assert_eq!(host.provider_bindings().await.unwrap(), both);
        assert!(running.check().is_ok());
    }
    let reset = host.reset_providers(snapshot(both.clone())).await.unwrap();
    assert!(reset.iter().all(|b| b.plugin_id.is_none()));
    assert_eq!(find(reset.clone(), WebFetch), find(both, WebFetch));
    assert_ne!(find(reset, WebSearch).selection, search.selection);
    assert!(running.check().is_err());
    let old = choose(&host, Memory, &item).await;
    change(&host, &item, Change::Remove).await;
    unavailable(&host, &old).await;
    let expected = snapshot(host.provider_bindings().await.unwrap());
    let cleared = host.reset_providers(expected).await.unwrap();
    assert!(find(cleared, Memory).plugin_id.is_none());
}

#[tokio::test]
async fn permission_alone_never_selects_a_service_and_each_kind_needs_its_own_grant() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, &bundle("1.0.0"), &["provider:memory"]).await;
    let initial = manager.provider_bindings().await.unwrap();
    assert_eq!(initial.len(), ProviderKind::ALL.len());
    for kind in ProviderKind::ALL {
        let empty = find(initial.clone(), kind);
        assert_eq!(empty.changed_at, 0);
        assert!(empty.selection.is_empty() && empty.plugin_id.is_none() && empty.target().is_err());
    }
    for kind in [WebSearch, WebFetch] {
        assert!(matches!(
            manager
                .select_provider(kind, String::new(), Some((&item).into()))
                .await,
            Err(PluginError::Denied(_))
        ));
    }
    assert!(manager
        .provider_guard(Memory, &(&item).into())
        .await
        .is_err());
    let active = choose(&manager, Memory, &item).await;
    assert!(!active.selection.is_empty() && active.changed_at > 0);
    assert_eq!(active.name.as_deref(), Some("本机测试"));
    assert_eq!(active.plugin_id.as_deref(), Some("demo.providers"));
    drop(manager);
    let restored = PluginManager::new(dir.path());
    assert_eq!(read(&restored, Memory).await, active);
    let other_dir = tempfile::tempdir().unwrap();
    let other = PluginManager::new(other_dir.path());
    assert_eq!(other.provider_bindings().await.unwrap(), initial);
}

#[tokio::test]
async fn device_and_conversation_providers_have_separate_grants_and_switches() {
    use ProviderKind::{ConversationTitle, FileEdit, FilePreview, HistorySearch};
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let bytes = bundle_with("demo.choices", "1.0.0", ECHO, |m| {
        m["api"] = json!("^2.7");
        m["permissions"]["optional"] = json!([
            "provider:conversationTitle",
            "provider:historySearch",
            "provider:filePreview",
            "provider:fileEdit"
        ]);
        m["services"] = json!({"providers":[
            {"kind":"conversationTitle","op":2},{"kind":"historySearch","op":3},
            {"kind":"filePreview","op":4},{"kind":"fileEdit","op":5}
        ]});
    });
    let item = install(
        &manager,
        &bytes,
        &["provider:historySearch", "provider:filePreview"],
    )
    .await;
    for kind in [ConversationTitle, FileEdit] {
        assert!(matches!(
            manager
                .select_provider(kind, String::new(), Some((&item).into()))
                .await,
            Err(PluginError::Denied(_))
        ));
    }
    let search = choose(&manager, HistorySearch, &item).await;
    let preview = choose(&manager, FilePreview, &item).await;
    let guard = manager
        .provider_guard(HistorySearch, &search.target().unwrap())
        .await
        .unwrap();
    let updated = manager
        .select_provider(FilePreview, preview.selection, None)
        .await
        .unwrap();
    assert_eq!(find(updated, HistorySearch), search);
    assert!(!guard.cancelled());
    // 选择本身没变。运行时同时监听安装修订，停用后本次结果不能交付。
    let pending = manager
        .while_provider(&search, None, async {
            change(&manager, &item, Change::Disable).await
        })
        .await;
    assert!(pending.is_err());
    unavailable(&manager, &search).await;
}

#[tokio::test]
async fn extension_snapshot_is_complete_when_empty_and_old_snapshots_cannot_follow_a_switch() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let (snapshot, other_snapshot) =
        tokio::join!(manager.extension_snapshot(), other.extension_snapshot());
    let (items, rows) = snapshot.unwrap();
    let (other_items, other_rows) = other_snapshot.unwrap();
    assert!(other_items.is_empty());
    assert_eq!(other_rows, rows);
    manager
        .registry
        .with_db(|db| {
            let auto_vacuum: i64 = db.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
            assert_eq!(auto_vacuum, 1);
            Ok(())
        })
        .unwrap();
    assert!(items.is_empty());
    assert_eq!(rows, manager.provider_bindings().await.unwrap());
    assert_eq!(rows.len(), ProviderKind::ALL.len());
    let original = find(rows, Memory);
    assert!(original.plugin_id.is_none());

    let action = bundle_with("demo.action", "1.0.0", ECHO, |_| {});
    install(&manager, &action, &[]).await;
    let item = install(&manager, &bundle("1.0.0"), BOTH).await;
    choose(&manager, Memory, &item).await;
    choose(&manager, WebSearch, &item).await;
    let (items, rows) = manager.extension_snapshot().await.unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0].services_available());
    assert!(items[0].provider_authorized(Memory));
    assert!(items[0].provider_authorized(WebSearch));
    assert_eq!(rows, manager.provider_bindings().await.unwrap());
    assert!(manager.while_builtin(&original, async {}).await.is_err());
    let previous = find(rows, Memory);
    let target = previous.target().unwrap();
    let running = manager.provider_guard(Memory, &target).await.unwrap();
    manager
        .select_provider(Memory, previous.selection, None)
        .await
        .unwrap();
    assert!(running.cancelled());
    assert!(manager.provider_guard(Memory, &target).await.is_err());
    let (_, rows) = other.extension_snapshot().await.unwrap();
    assert!(find(rows.clone(), Memory).plugin_id.is_none());
    assert_eq!(
        find(rows, WebSearch).target().unwrap().revision,
        item.revision
    );
    assert!(change(&manager, &item, Change::Disable).await.is_some());
    let (items, rows) = manager.extension_snapshot().await.unwrap();
    assert!(items.is_empty());
    assert_eq!(rows, manager.provider_bindings().await.unwrap());
    let inactive = find(rows, WebSearch);
    assert_eq!(inactive.plugin_id, Some(item.manifest.id));
    assert!(inactive.target().is_err());
}

fn corrupt_settings(manager: &PluginManager, item: &Installed) {
    manager
        .registry
        .with_db(|db| {
            db.execute(
                "INSERT INTO plugin_state(plugin_id,digest,settings) VALUES (?1,?2,'invalid')",
                params![item.manifest.id, item.digest],
            )?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn corrupt_settings_hide_the_extension_but_never_switch_to_builtin() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, &bundle("1.0.0"), BOTH).await;
    let memory = choose(&manager, Memory, &item).await;
    corrupt_settings(&manager, &item);
    let (items, rows) = manager.extension_snapshot().await.unwrap();
    assert!(items.is_empty());
    assert_eq!(rows, manager.provider_bindings().await.unwrap());
    unavailable(&manager, &memory).await;
    let rows = manager
        .select_provider(Memory, memory.selection, None)
        .await
        .unwrap();
    assert!(find(rows, Memory).plugin_id.is_none());
}

fn hook_package(required: &[&str]) -> Vec<u8> {
    bundle_with("demo.guard", "1.0.0", ECHO, |m| {
        let optional: Vec<_> = HookEvent::ALL
            .iter()
            .map(|event| format!("hook:{}", event.as_str()))
            .filter(|permission| !required.contains(&permission.as_str()))
            .collect();
        let hooks: Vec<_> = HookEvent::ALL
            .iter()
            .enumerate()
            .map(|(idx, event)| json!({"event":event,"op":idx+2}))
            .collect();
        m["api"] = json!("^2.3");
        m["permissions"] = json!({"required":required,"optional":optional});
        m["services"] = json!({"hooks":hooks,"outputTools":["job_list"],"chainTools":["job_list"]});
    })
}

async fn assert_guard_stopped_task(manager: &PluginManager, stage: &str) {
    let error = manager.extension_snapshot().await.unwrap_err();
    let PluginError::Denied(message) = error else {
        panic!("不可用的检查应阻止任务并指出修复方式");
    };
    assert!(
        message.contains(stage) && message.contains("demo.guard"),
        "{message}"
    );
    assert!(
        message.contains("本机插件") && message.contains("停用"),
        "{message}"
    );
    let entries = manager.list().await.unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].enabled && entries[0].problem.is_some());
    assert!(entries[0].grants.is_empty());
}

#[tokio::test]
async fn incompatible_or_unreadable_enabled_guard_stops_tasks_until_explicitly_disabled() {
    for (permission, expected, field) in [
        ("hook:userMessage", "用户消息", "app"),
        ("hook:beforeModel", "模型请求", "api"),
        ("hook:beforeTool", "工具执行", "corrupt"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(dir.path());
        let item = install(&manager, &hook_package(&[]), &[permission]).await;
        assert_eq!(manager.extension_snapshot().await.unwrap().0.len(), 1);
        let stored = if field == "corrupt" {
            "invalid".to_string()
        } else {
            let mut manifest = serde_json::to_value(&item.manifest).unwrap();
            manifest[field] = json!(">=9999.0.0");
            manifest.to_string()
        };
        manager
            .registry
            .with_db(|db| {
                db.execute(
                    "UPDATE plugins SET manifest=?1 WHERE id=?2",
                    params![stored, item.manifest.id],
                )?;
                Ok(())
            })
            .unwrap();
        assert_guard_stopped_task(&manager, expected).await;
        assert!(change(&manager, &item, Change::Disable).await.is_some());
        assert!(manager.extension_snapshot().await.unwrap().0.is_empty());
    }
}

#[tokio::test]
async fn corrupt_settings_block_only_authorized_guards_and_can_be_repaired_by_regrant() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let bytes = hook_package(&[]);
    let item = install(&manager, &bytes, &["hook:beforeTool"]).await;
    corrupt_settings(&manager, &item);
    assert_guard_stopped_task(&manager, "工具执行").await;
    let repaired = manager
        .change(
            item.manifest.id,
            item.revision,
            Change::Enable,
            vec!["hook:beforeTool".into()],
            request(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        manager.extension_snapshot().await.unwrap().0[0].revision,
        repaired.revision
    );

    for grants in [
        &[][..],
        &[
            "hook:afterTool",
            "hook:taskFinished",
            "hook:conversationEnd",
        ][..],
    ] {
        let other_dir = tempfile::tempdir().unwrap();
        let other = PluginManager::new(other_dir.path());
        let observer = install(&other, &bytes, grants).await;
        corrupt_settings(&other, &observer);
        assert!(other.extension_snapshot().await.unwrap().0.is_empty());
    }
}

#[tokio::test]
async fn unreadable_grants_only_imply_required_checks_of_an_enabled_package() {
    for required in [&[][..], &["hook:userMessage"][..]] {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(dir.path());
        install(&manager, &hook_package(required), required).await;
        manager
            .registry
            .with_db(|db| {
                db.execute("UPDATE plugins SET grants=CAST(X'FF' AS TEXT)", [])?;
                Ok(())
            })
            .unwrap();
        if required.is_empty() {
            assert!(manager.extension_snapshot().await.unwrap().0.is_empty());
        } else {
            assert_guard_stopped_task(&manager, "用户消息").await;
        }
    }
}

#[tokio::test]
async fn switching_even_to_same_package_cancels_only_the_selected_service_and_fences_stale_windows()
{
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, &bundle("1.0.0"), BOTH).await;
    let memory = choose(&manager, Memory, &item).await;
    let search = choose(&manager, WebSearch, &item).await;
    let old = memory.target().unwrap();
    assert!(manager.provider_guard(WebSearch, &old).await.is_err());
    let guard = manager.provider_guard(Memory, &old).await.unwrap();
    let search_guard = manager
        .provider_guard(WebSearch, &search.target().unwrap())
        .await
        .unwrap();
    let fresh = choose(&manager, Memory, &item).await;
    assert_ne!(fresh.selection, memory.selection);
    assert!(guard.cancelled());
    assert!(!search_guard.cancelled());
    assert!(manager.provider_guard(Memory, &old).await.is_err());
    let current_guard = manager
        .provider_guard(Memory, &fresh.target().unwrap())
        .await
        .unwrap();
    assert!(matches!(
        manager
            .select_provider(Memory, memory.selection, None)
            .await,
        Err(PluginError::Conflict)
    ));
    assert!(!current_guard.cancelled());
    let rows = manager
        .select_provider(Memory, fresh.selection.clone(), None)
        .await
        .unwrap();
    let builtin = find(rows, Memory);
    assert!(builtin.plugin_id.is_none() && builtin.target().is_err());
    assert!(!builtin.selection.is_empty() && builtin.selection != fresh.selection);
    assert!(current_guard.cancelled() && !search_guard.cancelled());
    assert!(matches!(
        manager
            .select_provider(Memory, String::new(), Some((&item).into()))
            .await,
        Err(PluginError::Conflict)
    ));
    assert_eq!(read(&PluginManager::new(dir.path()), Memory).await, builtin);
    assert_eq!(read(&manager, WebSearch).await, search);
    drop((guard, search_guard, current_guard));
    assert_eq!(manager.counts().0, 0);
}

#[tokio::test]
async fn concurrent_choices_from_same_snapshot_commit_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let first = PluginManager::new(dir.path());
    let item = install(&first, &bundle("1.0.0"), BOTH).await;
    let second = PluginManager::new(dir.path());
    let initial = read(&second, Memory).await;
    let (a, b) = tokio::join!(
        first.select_provider(Memory, initial.selection.clone(), Some((&item).into())),
        second.select_provider(Memory, initial.selection, None),
    );
    let committed = match (a, b) {
        (Ok(rows), Err(PluginError::Conflict)) | (Err(PluginError::Conflict), Ok(rows)) => rows,
        other => panic!("预期恰好一个窗口成功，实际为 {other:?}"),
    };
    assert_eq!(first.provider_bindings().await.unwrap(), committed);
    assert_eq!(second.provider_bindings().await.unwrap(), committed);
}

#[tokio::test]
async fn switching_away_from_builtin_cancels_work_and_blocks_late_writes_even_after_switch_back() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, &bundle("1.0.0"), BOTH).await;
    let initial = manager.provider_binding(Memory).await.unwrap();
    assert_eq!(manager.commit_builtin(&initial, || 42).unwrap(), 42);
    let (started, ready) = tokio::sync::oneshot::channel();
    let pending = manager.while_builtin(&initial, async move {
        started.send(()).unwrap();
        std::future::pending::<()>().await
    });
    let switch = async {
        ready.await.unwrap();
        choose(&manager, Memory, &item).await
    };
    let (result, plugin) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(pending, switch)
    })
    .await
    .expect("切换时应唤醒并取消挂起的内置请求");
    assert!(matches!(result, Err(PluginError::Cancelled)));
    let mut ran = false;
    assert!(manager.commit_builtin(&plugin, || ran = true).is_err());
    assert!(manager.commit_builtin(&initial, || ran = true).is_err());
    let rows = manager
        .select_provider(Memory, plugin.selection, None)
        .await
        .unwrap();
    assert!(manager.commit_builtin(&initial, || ran = true).is_err());
    assert!(manager
        .while_builtin(&initial, async { ran = true })
        .await
        .is_err());
    assert!(!ran);
    let fresh = find(rows, Memory);
    assert_eq!(manager.while_builtin(&fresh, async { 3 }).await.unwrap(), 3);
    manager.commit_builtin(&fresh, || ran = true).unwrap();
    assert!(ran);
    assert_eq!(manager.counts().0, 0);
    manager.shutdown();
    assert!(matches!(
        manager.commit_builtin(&fresh, || ()),
        Err(PluginError::Cancelled)
    ));
}

#[tokio::test]
async fn builtin_result_is_checked_again_when_another_instance_changed_selection() {
    let dir = tempfile::tempdir().unwrap();
    let first = PluginManager::new(dir.path());
    let item = install(&first, &bundle("1.0.0"), BOTH).await;
    let second = PluginManager::new(dir.path());
    let initial = first.provider_binding(Memory).await.unwrap();
    let result = first
        .while_builtin(&initial, async {
            choose(&second, Memory, &item).await;
            "旧结果"
        })
        .await;
    assert!(matches!(result, Err(PluginError::Conflict)));
    assert!(matches!(
        first.commit_builtin(&initial, || ()),
        Err(PluginError::Conflict)
    ));
}

#[tokio::test]
async fn settings_advance_all_active_services_but_keep_selection_and_abort_the_old_revision() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, &bundle("1.0.0"), BOTH).await;
    let memory = choose(&manager, Memory, &item).await;
    let search = choose(&manager, WebSearch, &item).await;
    let old_request = manager
        .execution
        .start(
            request(),
            Some(Target {
                id: item.manifest.id.clone(),
                revision: item.revision.clone(),
            }),
        )
        .unwrap();
    let save = |value| ServiceChange::Settings {
        values: json!({"title":value}).as_object().unwrap().clone(),
    };
    assert!(manager
        .configure(
            item.manifest.id.clone(),
            item.revision.clone(),
            save(json!(false)),
            request()
        )
        .await
        .is_err());
    assert!(!old_request.cancelled());
    assert_eq!(read(&manager, Memory).await, memory);
    let updated = manager
        .configure(
            item.manifest.id.clone(),
            item.revision.clone(),
            save(json!("别名")),
            request(),
        )
        .await
        .unwrap();
    assert!(old_request.cancelled());
    for old in [memory, search] {
        let new = read(&manager, old.kind).await;
        assert_eq!(new.selection, old.selection);
        assert_eq!(new.changed_at, old.changed_at);
        assert_eq!(new.target().unwrap().revision, updated.revision);
        assert!(manager
            .provider_guard(old.kind, &old.target().unwrap())
            .await
            .is_err());
        assert!(manager
            .provider_guard(old.kind, &new.target().unwrap())
            .await
            .is_ok());
        assert!(matches!(
            manager
                .select_provider(old.kind, new.selection, Some((&item).into()))
                .await,
            Err(PluginError::Conflict)
        ));
    }
}

#[tokio::test]
async fn local_account_switch_preserves_selection_without_reading_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let bytes = bundle_with("demo.account", "1.0.0", ECHO, |m| {
        m["api"] = json!("^2.3");
        m["permissions"] =
            json!({"required":["provider:memory","account.use","network:local"],"optional":[]});
        m["services"] = json!({
            "providers":[{"kind":"memory","op":2}],
            "accounts":{},
            "routes":[{"id":"local","name":"测试","endpoint":"http://127.0.0.1/",
                       "method":"GET","useAccount":true}]
        });
    });
    let item = install(
        &manager,
        &bytes,
        &["provider:memory", "account.use", "network:local"],
    )
    .await;
    let memory = choose(&manager, Memory, &item).await;
    let account = request();
    manager
        .registry
        .with_db(|db| {
            db.execute(
                "UPDATE plugin_provider_bindings SET changed_at=42 WHERE kind='memory'",
                [],
            )?;
            db.execute(
                "INSERT INTO plugin_accounts(
                    plugin_id,revision,account_id,label,active,access_slot
                 ) VALUES (?1,?2,?3,'测试',0,?4)",
                params![item.manifest.id, item.revision, account, request()],
            )?;
            Ok(())
        })
        .unwrap();
    let updated = manager
        .configure(
            item.manifest.id.clone(),
            item.revision.clone(),
            ServiceChange::SelectAccount {
                account_id: account.clone(),
            },
            request(),
        )
        .await
        .unwrap();
    assert_eq!(updated.services.unwrap().active_account, Some(account));
    let active = read(&manager, Memory).await;
    assert_eq!(active.selection, memory.selection);
    assert!(active.changed_at > 42, "更换账号后不能向新记忆库复盘旧对话");
    assert_eq!(active.target().unwrap().revision, updated.revision);
    assert!(manager
        .provider_guard(Memory, &memory.target().unwrap())
        .await
        .is_err());
}

#[tokio::test]
async fn revoked_choices_never_fall_back_or_reactivate_on_regrant_rollback_and_reinstall() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let bytes = bundle("1.0.0");
    let item = install(&manager, &bytes, BOTH).await;
    let original = choose(&manager, Memory, &item).await;
    let disabled = change(&manager, &item, Change::Disable).await.unwrap();
    unavailable(&manager, &original).await;
    assert!(manager
        .select_provider(Memory, original.selection.clone(), Some((&disabled).into()))
        .await
        .is_err());
    let enabled = change(&manager, &disabled, Change::Enable).await.unwrap();
    unavailable(&manager, &original).await;
    let cleared = manager
        .configure(
            enabled.manifest.id.clone(),
            enabled.revision,
            ServiceChange::ClearData,
            request(),
        )
        .await
        .unwrap();
    unavailable(&manager, &original).await;
    let prior = choose(&manager, Memory, &cleared).await;
    let regranted = change(&manager, &cleared, Change::Enable).await.unwrap();
    unavailable(&manager, &prior).await;
    let prior = choose(&manager, Memory, &regranted).await;
    let same = install(&manager, &bytes, BOTH).await;
    assert_eq!(same.digest, item.digest);
    unavailable(&manager, &prior).await;
    let prior = choose(&manager, Memory, &same).await;
    let replacement = install(&manager, &bundle("2.0.0"), BOTH).await;
    unavailable(&manager, &prior).await;
    let newer = choose(&manager, Memory, &replacement).await;
    let rolled_back = change(&manager, &replacement, Change::Rollback)
        .await
        .unwrap();
    assert_eq!(rolled_back.digest, item.digest);
    unavailable(&manager, &newer).await;
    let prior = choose(&manager, Memory, &rolled_back).await;
    assert!(change(&manager, &rolled_back, Change::Remove)
        .await
        .is_none());
    unavailable(&manager, &prior).await;
    let reinstalled = install(&manager, &bytes, BOTH).await;
    unavailable(&manager, &prior).await;
    choose(&manager, Memory, &reinstalled).await;
    assert!(manager
        .provider_guard(Memory, &prior.target().unwrap())
        .await
        .is_err());
}

#[tokio::test]
async fn older_writer_cannot_reactivate_a_choice_by_restoring_the_exact_revision() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, &bundle("1.0.0"), BOTH).await;
    let memory = choose(&manager, Memory, &item).await;
    // 旧客户端仅认识 plugins 表。即便中途没有新版客户端读取，也必须看见撤销。
    let db = Connection::open(crate::data::DataSourceId::PluginRegistry.path(dir.path())).unwrap();
    let update = "UPDATE plugins SET revision=?1 WHERE id=?2";
    db.execute(update, params![request(), item.manifest.id])
        .unwrap();
    db.execute(update, params![item.revision, item.manifest.id])
        .unwrap();
    unavailable(&manager, &memory).await;
    let memory = choose(&manager, Memory, &item).await;
    db.execute_batch("BEGIN; UPDATE plugins SET enabled=0; ROLLBACK;")
        .unwrap();
    assert_eq!(read(&manager, Memory).await, memory);
    db.execute_batch("UPDATE plugins SET enabled=0; UPDATE plugins SET enabled=1;")
        .unwrap();
    unavailable(&manager, &memory).await;
    let memory = choose(&manager, Memory, &item).await;
    db.execute_batch("INSERT OR REPLACE INTO plugins SELECT * FROM plugins;")
        .unwrap();
    unavailable(&manager, &memory).await;
}
