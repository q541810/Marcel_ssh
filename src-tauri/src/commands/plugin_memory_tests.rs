use super::*;
use crate::memory::model::BatchContext;
use serde_json::json;

fn entry(store: &MemoryStore, scope: ScopeRef, title: &str) -> MemoryItem {
    let add = serde_json::from_value(json!({
        "op":"add", "scope":scope.scope, "scopeKey":scope.key,
        "kind":"fact", "title":title, "content":"只保留用户已确认的正文",
        "inject":"title", "sourceConversationId":"not-for-plugin", "sourceMessageId":"private"
    }))
    .unwrap();
    store
        .apply(&BatchContext::new(Source::User, None), &[add])
        .unwrap()
        .remove(0)
        .after
        .unwrap()
}

#[test]
fn migration_only_copies_confirmed_rows_and_never_uses_history_or_the_original_id() {
    let store = MemoryStore::in_memory();
    let item = entry(&store, ScopeRef::user(), "确认过");
    let mut stale = entry(&store, ScopeRef::user(), "同版本但不同内容");
    stale.content = "同步前的内容".into();
    let deleted = entry(&store, ScopeRef::host("no-longer-valid"), "已删除主机");
    let _unselected = entry(&store, ScopeRef::user(), "未选");
    let (ops, report) = prepare_copy(
        &store,
        &[ScopeRef::user()],
        &[item.clone(), stale, deleted],
        &[],
    )
    .unwrap();
    assert_eq!((ops.len(), report.skipped, report.failed), (1, 0, 2));
    let [WriteOp::Add { memory }] = ops.as_slice() else {
        panic!("只应生成新增操作")
    };
    assert!(memory.source_message_id.is_none() && memory.source_conversation_id.is_none());
    assert_eq!(memory.content, item.content);
    assert_eq!(memory.inject, item.inject);
    assert_eq!(memory.scope, item.scope);
    assert_eq!(memory.scope_key, item.scope_key);
    assert_eq!(store.get(&item.id).unwrap(), Some(item));
    assert_eq!(store.list_all().unwrap().len(), 4);
}

#[test]
fn retries_skip_matching_items_and_never_overwrite_different_entries() {
    let store = MemoryStore::in_memory();
    let user = entry(&store, ScopeRef::user(), "环境");
    let host = entry(&store, ScopeRef::host("web"), "环境");
    let new = entry(&store, ScopeRef::group("test"), "环境");
    let mut conflict = host.clone();
    conflict.content = "对方现在的内容".into();
    let mut duplicate = user.clone();
    duplicate.id = "independent-plugin-id".into();
    let visible = [user.scope_ref(), host.scope_ref(), new.scope_ref()];
    let (ops, report) = prepare_copy(
        &store,
        &visible,
        &[user, host, new.clone(), new.clone()],
        &[duplicate, conflict],
    )
    .unwrap();
    assert_eq!((ops.len(), report.skipped, report.failed), (1, 2, 1));
    assert!(report.error.unwrap().contains("同名冲突"));
    assert!(matches!(&ops[0], WriteOp::Add { memory } if memory.scope == new.scope));
}

#[test]
fn editor_only_permits_the_versioned_source_and_an_explicit_valid_destination() {
    let before = ScopeRef::host("web");
    let after = ScopeRef::group("prod");
    let visible = [before.clone(), after.clone(), ScopeRef::user()];
    let change = serde_json::from_value(json!({
        "op":"update","id":"one","expectedVersion":2,"scope":after
    }))
    .unwrap();
    let allowed = write_scopes(&visible, &change, Some(before.clone())).unwrap();
    assert_eq!(allowed, vec![before.clone(), after]);
    assert!(write_scopes(&visible, &change, None).is_err());
    assert!(write_scopes(&visible[..1], &change, Some(before.clone())).is_err());
    assert!(write_scopes(&visible, &change, Some(ScopeRef::host("unknown"))).is_err());
    let stale = WriteOp::Delete {
        id: "one".into(),
        expected_version: None,
    };
    assert!(write_scopes(&visible, &stale, Some(before)).is_err());
    let forged = serde_json::from_value(json!({
        "op":"add","scope":"user","kind":"lesson","title":"标题","content":"正文",
        "sourceConversationId":"private"
    }))
    .unwrap();
    assert!(write_scopes(&visible, &forged, None).is_err());
}

#[tokio::test]
async fn cancelling_one_request_leaves_other_requests_and_same_id_retry_usable() {
    let registry = CancellationRegistry::new();
    let (send, start) = tokio::sync::oneshot::channel();
    let (result, ()) = tokio::join!(
        request(&registry, "one", async {
            send.send(()).unwrap();
            std::future::pending::<Result<(), AppError>>().await
        }),
        async {
            start.await.unwrap();
            assert!(request(&registry, "one", async { Ok(()) }).await.is_err());
            request(&registry, "two", async { Ok(()) }).await.unwrap();
            assert!(registry.cancel(&request_key("one")));
        }
    );
    assert!(matches!(result, Err(AppError::Cancelled(_))));
    request(&registry, "one", async { Ok(()) }).await.unwrap();
    assert!(!registry.cancel(&request_key("one")));
}

#[cfg(target_os = "windows")]
async fn stale_targets_cannot_receive_changes(state: &AppState, library: &PluginMemory) {
    use crate::config::connections::ConnectionStore;
    let machine = |id: &str, group: &str| {
        serde_json::from_value(json!({
            "id":id, "name":id, "host":"example.invalid", "port":22, "username":"test",
            "authMethod":"password", "group":group
        }))
        .unwrap()
    };
    let mut connections = ConnectionStore {
        connections: vec![
            machine("web", "prod"),
            machine("db", "prod"),
            machine("dev", "test"),
        ],
    };
    state
        .connection_store
        .replace(connections.clone())
        .await
        .unwrap();
    let all = management_scopes(connections.get_all());
    let destination = ScopeRef::group("prod");
    let movement =
        OperationScopes::capture(state, |_| Ok(vec![ScopeRef::user(), destination.clone()]))
            .await
            .unwrap();
    let copy = OperationScopes::capture(state, |_| Ok(vec![ScopeRef::host("web")]))
        .await
        .unwrap();

    // 来源读取完成后，机器被移到另一个现有组。全部范围的集合没有任何变化。
    library.list(&movement.scopes[..1]).await.unwrap();
    connections.connections[0].group = Some("test".into());
    assert_eq!(management_scopes(connections.get_all()), all);
    state
        .connection_store
        .replace(connections.clone())
        .await
        .unwrap();
    let update = serde_json::from_value(json!({
        "op":"update","id":"one","expectedVersion":1,"scope":destination
    }))
    .unwrap();
    let error = movement.apply(state, library, &[update]).await.unwrap_err();
    assert!(error.to_string().contains("连接或分组已变更"), "{error}");
    let add = serde_json::from_value(json!({
        "op":"add", "scope":"host", "scopeKey":"web", "kind":"fact",
        "title":"准备复制", "content":"只能给原来选定的目标"
    }))
    .unwrap();
    let copy_ops = [add];
    let error = copy.apply(state, library, &copy_ops).await.unwrap_err();
    assert!(error.to_string().contains("连接或分组已变更"), "{error}");

    // 重新确认后，等待期间连接又被删除，不能把记录挪到其他机器或全局。
    let fresh = OperationScopes::capture(state, |_| Ok(copy.scopes))
        .await
        .unwrap();
    connections.connections.remove(0);
    state.connection_store.replace(connections).await.unwrap();
    let error = fresh.apply(state, library, &copy_ops).await.unwrap_err();
    assert!(error.to_string().contains("连接或分组已变更"), "{error}");
}

/// 同时覆盖 Tauri 的 camelCase 参数、真实本机绑定和 WASM 交换。
#[cfg(target_os = "windows")]
#[test]
fn memory_editor_and_copy_use_the_selected_plugin_through_ipc() {
    use crate::agent::agent_loop::isolated_test_state;
    use crate::plugins::test_plugin_bundle;
    use serde_json::Value;
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

    let dir = tempfile::tempdir().unwrap();
    let state = tauri::async_runtime::block_on(async { isolated_test_state(dir.path()) });
    let local = entry(&state.memory.store, ScopeRef::user(), "内置库原件");
    let manager = PluginManager::new(dir.path());
    let list = json!({"result":{"items":[{
        "id":"one","scope":{"scope":"user","key":""},"kind":"fact","version":1,
        "title":"plugin","content":"text","inject":"full","pinned":false
    }],"more":false}})
    .to_string();
    let apply = json!({"result":{"ids":["new-id"]}}).to_string();
    // 测试插件只接受 list 和 apply。查找 action 中的 list，避免依赖字段顺序。
    let program = format!(
        r#"
        (data (i32.const 8192) {list:?})
        (data (i32.const 9216) {apply:?})
        (func (export "run") (param i32 i32) (result i32) (local $p i32)
            (loop $scan
                (if (i32.eq (i32.load align=1 (local.get $p)) (i32.const 0x7473696c))
                    (then
                        i32.const 0 i32.const 8192 i32.const {l} memory.copy
                        i32.const {l} return))
                (local.set $p (i32.add (local.get $p) (i32.const 1)))
                (br_if $scan (i32.lt_u (local.get $p) (local.get 1))))
            i32.const 0 i32.const 9216 i32.const {a} memory.copy
            i32.const {a})
    "#,
        l = list.len(),
        a = apply.len()
    );
    let bytes = test_plugin_bundle("demo.memory-edit", "1.0.0", &program, |manifest| {
        manifest["api"] = json!("^2.5");
        manifest["permissions"]["optional"] = json!(["provider:memory", "memory.manage"]);
        manifest["services"] = json!({"providers":[{"kind":"memory","op":2}]});
    });
    let binding = tauri::async_runtime::block_on(async {
        assert!(!manager.has_memory_provider().await.unwrap());
        let preview = manager
            .inspect(async { Ok(bytes.clone()) }, "inspect".into())
            .await
            .unwrap();
        let installed = manager
            .install(
                async { Ok(bytes) },
                preview.digest,
                None,
                vec!["provider:memory".into(), "memory.manage".into()],
                "install".into(),
            )
            .await
            .unwrap();
        manager
            .select_provider(
                ProviderKind::Memory,
                String::new(),
                Some((&installed).into()),
            )
            .await
            .unwrap();
        manager
            .provider_binding(ProviderKind::Memory)
            .await
            .unwrap()
    });
    let app = mock_builder()
        .manage(manager.clone())
        .manage(state.clone())
        .invoke_handler(tauri::generate_handler![
            memory_plugin_overview,
            memory_plugin_apply,
            memory_plugin_copy,
            memory_plugin_cancel,
            crate::commands::memory::memory_count_for_connection
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    let call = |cmd: &str, args: Value| {
        get_ipc_response(
            &view,
            tauri::webview::InvokeRequest {
                cmd: cmd.into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(args),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.to_string(),
            },
        )
        .map(|body| body.deserialize::<Value>().unwrap())
    };
    let mut args =
        json!({"selection":binding.selection, "revision":binding.revision, "requestId":"test"});
    let count = "memory_count_for_connection";
    assert_eq!(call(count, json!({"connectionId":"web"})).unwrap(), 0);
    let checked = json!({"connectionId":"web","includePluginStatus":true});
    assert_eq!(
        call(count, checked.clone()).unwrap(),
        json!({"count":0,"pluginAvailable":true})
    );
    let shown = call("memory_plugin_overview", args.clone()).unwrap();
    assert_eq!(shown["items"][0]["title"], "plugin");
    assert_eq!(
        shown["summaries"],
        json!([{"scope":"user","key":"","count":1,"newCount":0}])
    );
    args["op"] = json!({"op":"add","scope":"user","kind":"fact","title":"新建","content":"文字"});
    call("memory_plugin_apply", args.clone()).unwrap();
    args["items"] = json!([local]);
    let report = call("memory_plugin_copy", args.clone()).unwrap();
    assert_eq!(report, json!({"copied":1,"skipped":0,"failed":0}));
    args["items"][0]["content"] = json!("同版本的另一段正文");
    let stale = call("memory_plugin_copy", args.clone()).unwrap();
    assert_eq!(stale["copied"], 0);
    assert_eq!(stale["failed"], 1);
    tauri::async_runtime::block_on(async {
        let library = selected(
            &manager,
            &binding.selection,
            binding.revision.as_deref().unwrap(),
        )
        .await
        .unwrap();
        stale_targets_cannot_receive_changes(&state, &library).await;
    });
    tauri::async_runtime::block_on(manager.select_provider(
        ProviderKind::Memory,
        binding.selection,
        None,
    ))
    .unwrap();
    for action in [
        "memory_plugin_overview",
        "memory_plugin_apply",
        "memory_plugin_copy",
    ] {
        assert_eq!(
            call(action, args.clone()).unwrap_err()["kind"],
            "PluginConflict"
        );
    }
    assert_eq!(state.memory.store.list_all().unwrap(), vec![local]);
    tauri::async_runtime::block_on(manager.change(
        binding.plugin_id.unwrap(),
        binding.revision.unwrap(),
        crate::plugins::Change::Disable,
        Vec::new(),
        "disable".into(),
    ))
    .unwrap();
    assert_eq!(
        call(count, checked).unwrap(),
        json!({"count":0,"pluginAvailable":true})
    );
}
