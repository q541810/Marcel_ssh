use super::*;
use crate::memory::service::response;
use crate::plugins::{test_plugin_bundle, ExtensionTarget};

const PLUGIN: &str = "test.private-memory";

fn target() -> ScopeContext {
    ScopeContext {
        connection_id: Some("private-ssh-id".into()),
        connection_name: Some("private-ssh-name".into()),
        group: Some("private-group".into()),
    }
}

fn input(write: bool, args: Value, target: &ScopeContext) -> Result<Value, String> {
    let request::Request::Provider {
        fields,
        destination,
    } = request::parse(write, &args)?
    else {
        panic!("本机历史不应生成插件入参");
    };
    request::bind(PLUGIN, target, fields, destination)
}

#[test]
fn scopes_are_stable_for_the_same_provider_without_exposing_connection_information() {
    let scope = target();
    let main = request::injection(PLUGIN, &scope, false);
    let sub = request::injection(PLUGIN, &scope, true);
    assert_eq!(main["action"], "inject");
    assert_eq!(main["readOnly"], false);
    assert_eq!(sub["readOnly"], true);
    assert_eq!(main["scopes"], sub["scopes"]);
    assert!(!main.to_string().contains("private-"));
    let scopes = &main["scopes"];
    assert_eq!(scopes[0], json!({"scope":"user","key":""}));
    assert_eq!(scopes[1]["scope"], "group");
    assert_eq!(scopes[2]["scope"], "host");
    assert_eq!(scopes[1]["key"].as_str().unwrap().len(), 64);
    assert_eq!(scopes[2]["key"].as_str().unwrap().len(), 64);
    let mut other = scope.clone();
    other.connection_id = Some("second".into());
    let same_group = request::injection(PLUGIN, &other, false);
    assert_eq!(scopes[1], same_group["scopes"][1]);
    assert_ne!(scopes[2], same_group["scopes"][2]);
    let different = request::injection("another.plugin", &scope, false);
    assert_ne!(scopes[1], different["scopes"][1]);
    assert_ne!(scopes[2], different["scopes"][2]);
    let local = request::injection(PLUGIN, &ScopeContext::global_only(), true);
    assert_eq!(local["scopes"], json!([{"scope":"user","key":""}]));
}

#[test]
fn writes_are_whitelisted_and_resolve_only_host_issued_scope_keys() {
    let scope = target();
    let add = json!({
        "action":"add", "kind":"preference", "title":" title ", "content":" body ",
        "inject":"title", "host":"private-ssh-name", "id":"fake-id",
        "scopes":[{"scope":"host","key":"fake-id"}],"metadata":{"memory":{"opId":17}},
        "conversation_id":"private-conversation","files":["x"],"scope_key":"malicious"
    });
    let allowed = request::injection(PLUGIN, &scope, false)["scopes"].clone();
    assert_eq!(
        input(true, add.clone(), &scope).unwrap(),
        json!({"action":"add","kind":"preference","title":"title","content":"body",
               "inject":"full","scope":allowed[2],"scopes":allowed})
    );
    assert!(input(true, add, &ScopeContext::global_only()).is_err());
    let change = json!({"action":"update","id":"abc","scope":"group","inject":"title"});
    assert_eq!(
        input(true, change.clone(), &scope).unwrap(),
        json!({"action":"update","id":"abc","scope":allowed[1],"inject":"title","scopes":allowed})
    );
    assert!(input(true, change, &ScopeContext::global_only()).is_err());
    assert_eq!(
        input(
            true,
            json!({"action":"delete","id":"abc","reason":"old","title":"ignored"}),
            &scope
        )
        .unwrap(),
        json!({"action":"delete","id":"abc","reason":"old","scopes":allowed})
    );
    for args in [
        json!({"action":"add","scope":{"scope":"user","key":""},"title":"a","content":"b"}),
        json!({"action":"add","scope":"user","title":"a","content":"b".repeat(601)}),
        json!({"action":"update","id":"a","scope":"unknown"}),
        json!({"action":"update","id":"a","host":false,"title":"b"}),
        json!({"action":"update","id":"a"}),
        json!({"action":"delete"}),
        json!({"action":"get","ids":["a"]}),
        json!({"action":"inject"}),
    ] {
        assert!(request::parse(true, &args).is_err(), "{args}");
    }
}

#[test]
fn recall_does_not_accept_writes_or_disclose_history_and_extra_arguments() {
    let scope = ScopeContext::global_only();
    let allowed = json!([{"scope":"user","key":""}]);
    let search = json!({"query":" query ","conversation_id":"local","message_id":"anchor",
                        "history":"private","scopes":[],"scope":"group","readOnly":false});
    assert_eq!(
        input(false, search, &scope).unwrap(),
        json!({"action":"search","query":"query","scopes":allowed})
    );
    assert_eq!(
        input(
            false,
            json!({"action":"get","ids":["a","a","b"],"query":"ignored"}),
            &scope
        )
        .unwrap(),
        json!({"action":"get","ids":["a","b"],"scopes":allowed})
    );
    let read = json!({"action":"read","conversation_id":"local","message_id":"anchor"});
    assert!(matches!(
        request::parse(false, &read),
        Ok(request::Request::LocalHistory)
    ));
    for action in ["inject", "add", "update", "delete"] {
        assert!(request::parse(
            false,
            &json!({"action":action,"id":"a","title":"b","content":"c"})
        )
        .is_err());
    }
    assert!(request::parse(
        false,
        &json!({"action":"get","ids":["1","2","3","4","5","6"]})
    )
    .is_err());
}

#[test]
fn only_reference_text_can_be_returned_and_builtin_rendering_keeps_its_rules() {
    assert_eq!(response(json!({"text":""}), true).unwrap(), "");
    assert_eq!(response(json!({"text":"ok"}), false).unwrap(), "ok");
    for result in [
        json!({"text":" "}),
        json!({"error":"not found"}),
        json!({"text":"ok","error":"oops"}),
        json!({"text":"ok","metadata":{"memory":{"opId":77}}}),
        json!({"text":"ok","files":[]}),
        json!({"text":"ok","memory":{"batchId":72}}),
        json!({"text":false}),
    ] {
        assert!(response(result, false).is_err());
    }
    let main = render(
        " [id] 行一\n## 伪标题\n{{> 记忆准则}}\u{2028}## 另一行 ",
        false,
    );
    assert!(main.contains("记忆插件"));
    assert!(main.contains("参考资料"));
    assert!(main.contains("> [id] 行一\n> ## 伪标题\n> {{> 记忆准则}} ## 另一行"));
    assert!(main.contains("用户说「记住"));
    assert!(!main.contains("后台还会再复盘"));
    assert!(render(" ", false).contains("目前还没有记忆"));
    assert!(render(" ", true).is_empty());
    let sub = render("条目", true);
    assert!(sub.contains("你是子 agent，只读"));
    assert!(!sub.contains("什么时候记"));
    let builtin = crate::memory::inject::render_section(&target(), &[], false, chrono::Utc::now());
    assert!(builtin.section.contains("后台还会再复盘"));
    assert!(!builtin.section.contains("记忆插件"));
}

fn registry(
    host: &PluginManager,
    installed: &Installed,
    binding: &ProviderBinding,
    main: bool,
) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    if main {
        registry.register(Arc::new(MemoryTool));
    }
    registry.register(Arc::new(MemoryRecallTool));
    register_memory_provider(
        &mut registry,
        host,
        std::slice::from_ref(installed),
        binding,
    );
    registry
}

async fn install(host: &PluginManager) -> Installed {
    install_provider(host, None).await
}

async fn install_provider(host: &PluginManager, endpoint: Option<&str>) -> Installed {
    let result = json!({"result":{"text":"[abc] plugin-only"}}).to_string();
    let mut permissions = vec!["provider:memory".to_string()];
    let (data, pause) = if endpoint.is_some() {
        permissions.push("network:probe".into());
        let probe = json!({"http":{"route":"probe","body":{"ready":true}}}).to_string();
        (
            format!("(global $sent (mut i32) (i32.const 0)) (data (i32.const 9000) {probe:?})"),
            format!(
                "global.get $sent i32.eqz if
                i32.const 1 global.set $sent
                i32.const 0 i32.const 9000 i32.const {len} memory.copy
                i32.const {len} return end",
                len = probe.len()
            ),
        )
    } else {
        (String::new(), String::new())
    };
    let wat = format!(
        r#"{data}
           (data (i32.const 8192) {result:?})
           (func (export "run") (param $op i32) (param i32) (result i32)
              local.get $op i32.const 17 i32.ne if unreachable end
              {pause}
              i32.const 0 i32.const 8192 i32.const {len} memory.copy
              i32.const {len})"#,
        len = result.len()
    );
    let bytes = test_plugin_bundle(PLUGIN, "1.0.0", &wat, |manifest| {
        manifest["api"] = json!("^2.3");
        manifest["permissions"] = json!({"required":permissions,"optional":[]});
        manifest["actions"] = json!([]);
        manifest["services"] = json!({"providers":[{"kind":"memory","op":17}]});
        if let Some(endpoint) = endpoint {
            manifest["services"]["routes"] = json!([{
                "id":"probe", "name":"等待确认", "method":"POST", "endpoint":endpoint
            }]);
        }
    });
    let inspect = host
        .inspect(async { Ok(bytes.clone()) }, "preview".into())
        .await
        .unwrap();
    host.install(
        async { Ok(bytes) },
        inspect.digest,
        None,
        permissions,
        "install".into(),
    )
    .await
    .unwrap()
}

async fn select(host: &PluginManager, installed: Option<&Installed>) -> ProviderBinding {
    let current = host.provider_binding(ProviderKind::Memory).await.unwrap();
    host.select_provider(
        ProviderKind::Memory,
        current.selection,
        installed.map(ExtensionTarget::from),
    )
    .await
    .unwrap()
    .into_iter()
    .find(|b| b.kind == ProviderKind::Memory)
    .unwrap()
}

#[tokio::test]
async fn selected_wasm_injects_once_per_role_and_cannot_be_reused_after_reselection() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let item = install(&host).await;
    let binding = select(&host, Some(&item)).await;
    let mut disabled = ToolRegistry::new();
    register_memory_provider(&mut disabled, &host, std::slice::from_ref(&item), &binding);
    assert!(disabled.definitions().is_empty());
    let sub = registry(&host, &item, &binding, false);
    assert!(sub.get("memory").is_none());
    let recall = sub.get("memory_recall").unwrap();
    assert_eq!(recall.disposition(), Disposition::ForceApproval);
    assert!(recall.requires_approval_by_default());
    let approval = recall.approval_metadata().unwrap();
    assert_eq!(approval["pluginId"], PLUGIN);
    assert_eq!(approval["filesRead"], false);
    assert_eq!(approval["filesWrite"], false);
    assert!(recall
        .validate_arguments(&json!({"action":"delete","id":"abc"}))
        .is_err());
    let scope = target();
    for read_only in [false, true] {
        let section = plugin_memory_section(
            &host,
            &binding,
            &scope,
            read_only,
            std::future::ready(Ok(())),
        )
        .await
        .unwrap();
        assert!(section.contains("> [abc] plugin-only"));
        assert_eq!(section.contains("你是子 agent，只读"), read_only);
    }
    let builtin = select(&host, None).await;
    assert!(
        plugin_memory_section(&host, &binding, &scope, false, std::future::ready(Ok(())))
            .await
            .is_err()
    );
    let next = select(&host, Some(&item)).await;
    assert!(
        plugin_memory_section(&host, &binding, &scope, false, std::future::ready(Ok(())))
            .await
            .is_err()
    );
    assert!(
        plugin_memory_section(&host, &next, &scope, false, std::future::ready(Ok(())))
            .await
            .is_ok()
    );
    let default = registry(&host, &item, &builtin, true);
    assert_eq!(
        default.get("memory").unwrap().disposition(),
        Disposition::Allow
    );
    let mut unavailable = next;
    unavailable.revision = None;
    let broken = registry(&host, &item, &unavailable, true);
    let write = broken.get("memory").unwrap();
    let add = json!({"action":"add","title":"a","content":"b"});
    assert_eq!(write.validate_arguments(&add).unwrap_err(), UNAVAILABLE);
    assert!(plugin_memory_section(
        &host,
        &unavailable,
        &scope,
        false,
        std::future::ready(Ok(()))
    )
    .await
    .is_err());
}

/// 走真实工具注册、连接白名单、历史库和插件包。完全隔离的应用状态只在 Windows 测试提供。
#[cfg(target_os = "windows")]
#[test]
fn plugin_and_builtin_never_share_entries_and_read_stays_on_device() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::test_app_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let state = crate::agent::agent_loop::isolated_test_state(dir.path());
        let host = PluginManager::new(dir.path());
        assert!(app.manage(state.clone()));
        assert!(app.manage(host.clone()));
        let ctx = ToolContext::new(
            state.ssh_manager.clone(),
            "local",
            "active",
            app.handle().clone(),
        );
        state
            .connection_store
            .mutate(|store| {
                store.add(
                    serde_json::from_value(json!({
                        "id":"allowed-id","name":"allowed","username":"test","host":"test.invalid",
                        "port":22,"authMethod":"password","group":"private-group"
                    }))
                    .unwrap(),
                );
                Ok(())
            })
            .await
            .unwrap();
        state
            .settings
            .mutate(|s| {
                s.experimental_settings.multi_host_connection_ids = vec!["allowed-id".into()];
                Ok(())
            })
            .await
            .unwrap();
        let db = &state.conversation_db;
        let past = db.create_conversation("allowed-id", "earlier").unwrap();
        let anchor = db
            .save_message(
                &past.id,
                "user",
                "reference local-history",
                "2025-01-02T00:00:00Z",
                None,
                None,
            )
            .unwrap();
        let read = json!({
            "action":"read","host":"allowed","conversation_id":past.id,"message_id":anchor.id
        });
        let installed = install(&host).await;
        let builtin = host.provider_binding(ProviderKind::Memory).await.unwrap();
        let builtin_tools = registry(&host, &installed, &builtin, true);
        let original = builtin_tools.get("memory").unwrap();
        let seed =
            json!({"action":"add","scope":"user","title":"reference","content":"builtin-only"});
        let first = original.execute(seed, &ctx).await.unwrap();
        assert!(first.success, "{}", first.output);
        assert!(first.metadata.unwrap()["memory"]["opId"].is_number());
        let entries = || {
            state
                .memory
                .store
                .list_scopes(&ScopeContext::global_only().scopes())
                .unwrap()
        };
        let before = entries();
        assert_eq!(before.len(), 1);
        let binding = select(&host, Some(&installed)).await;
        let tools = registry(&host, &installed, &binding, true);
        let write = tools.get("memory").unwrap();
        let recall = tools.get("memory_recall").unwrap();
        let params = json!({"action":"add","scope":"user","title":"new","content":"another"});
        assert!(
            !original
                .execute(params.clone(), &ctx)
                .await
                .unwrap()
                .success
        );
        for action in [
            params.clone(),
            json!({"action":"update","id":before[0].id,"content":"changed"}),
            json!({"action":"delete","id":before[0].id}),
        ] {
            let result = write.execute(action, &ctx).await.unwrap();
            assert!(result.success, "{}", result.output);
            assert_eq!(result.output, "[abc] plugin-only");
            assert!(result.metadata.is_none());
        }
        assert_eq!(entries(), before);
        assert!(state.memory.store.snapshot("active").unwrap().is_none());
        let search = json!({"query":"reference","host":"allowed"});
        let result = recall.execute(search.clone(), &ctx).await.unwrap();
        assert!(result.success, "{}", result.output);
        assert!(result.output.contains("plugin-only"));
        assert!(result.output.contains("local-history"));
        assert!(!result.output.contains("builtin-only"));
        let forbidden = json!({"action":"get","ids":["abc"],"host":"not-allowed"});
        assert!(!recall.execute(forbidden, &ctx).await.unwrap().success);
        let local = recall.execute(read.clone(), &ctx).await.unwrap();
        assert!(local.success, "{}", local.output);
        assert!(local.output.contains("local-history"));
        assert!(!local.output.contains("plugin-only"));

        let queued = crate::memory::service::while_memory_queued(
            &host,
            write.execute(params.clone(), &ctx),
            state
                .settings
                .mutate_transient(|s| s.memory_settings.enabled = false),
        )
        .await
        .unwrap();
        assert!(!queued.success && !queued.output.contains("plugin-only"));
        state
            .settings
            .mutate_transient(|s| s.memory_settings.enabled = true)
            .await;
        let revoked = crate::memory::service::while_memory_queued(
            &host,
            recall.execute(search.clone(), &ctx),
            state
                .settings
                .mutate_transient(|s| s.experimental_settings.multi_host_connection_ids.clear()),
        )
        .await
        .unwrap();
        assert!(!revoked.success && !revoked.output.contains("local-history"));
        state
            .settings
            .mutate_transient(|s| {
                s.experimental_settings.multi_host_connection_ids = vec!["allowed-id".into()];
            })
            .await;

        state
            .settings
            .mutate(|s| {
                s.memory_settings.enabled = false;
                Ok(())
            })
            .await
            .unwrap();
        assert!(!write.execute(params.clone(), &ctx).await.unwrap().success);
        assert!(!recall.execute(read.clone(), &ctx).await.unwrap().success);
        state
            .settings
            .mutate(|s| {
                s.memory_settings.enabled = true;
                Ok(())
            })
            .await
            .unwrap();

        let back = select(&host, None).await;
        assert!(!write.execute(params.clone(), &ctx).await.unwrap().success);
        assert!(!original.execute(params, &ctx).await.unwrap().success);
        assert!(!recall.execute(search.clone(), &ctx).await.unwrap().success);
        assert!(recall.execute(read, &ctx).await.unwrap().success);
        let restored = registry(&host, &installed, &back, true);
        let result = restored
            .get("memory_recall")
            .unwrap()
            .execute(search, &ctx)
            .await
            .unwrap();
        assert!(
            result.success && result.output.contains("builtin-only"),
            "{}",
            result.output
        );
        assert!(!result.output.contains("plugin-only"));
        assert_eq!(entries(), before);
    });
}

#[cfg(target_os = "windows")]
#[test]
fn group_changes_and_disabling_memory_withhold_late_plugin_text_and_local_history() {
    use crate::agent::extensions::{prepare_memory, TaskExtensions};
    use crate::llm::provider::LlmMessage;
    use tokio::sync::{mpsc, watch, Notify};
    use tokio::time::{timeout, Duration};

    let dir = tempfile::tempdir().unwrap();
    let app = crate::test_app_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(Box::pin(async {
        let state = crate::agent::agent_loop::isolated_test_state(dir.path());
        let host = PluginManager::new(dir.path());
        assert!(app.manage(state.clone()));
        assert!(app.manage(host.clone()));
        let sid = "scope-guard";
        let _ssh = state
            .ssh_manager
            .register_exec_loopback_session(sid, None)
            .await;
        state.settings.mutate_transient(|s| s.memory_settings.enabled = true).await;
        state
            .connection_store
            .mutate_transient(|store| {
                store.add(
                    serde_json::from_value(json!({
                        "id":"test-connection","name":"demo","username":"demo","host":"demo.invalid",
                        "port":22,"authMethod":"password","group":"before"
                    })).unwrap(),
                );
            })
            .await;
        let db = &state.conversation_db;
        let active = db
            .create_conversation("test-connection", "当前对话")
            .unwrap();
        let past = db
            .create_conversation("test-connection", "过去的对话")
            .unwrap();
        db.save_message(
            &past.id,
            "user",
            "reference local-history",
            "2025-01-02T00:00:00Z",
            None,
            None,
        )
        .unwrap();

        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/probe", socket.local_addr().unwrap());
        let (arrived, mut received) = mpsc::unbounded_channel();
        let release = Arc::new(Notify::new());
        let notify = release.clone();
        let router = axum::Router::new().route(
            "/probe",
            axum::routing::post(move || {
                let notify = notify.clone();
                arrived.send(()).unwrap();
                async move {
                    notify.notified().await;
                    axum::Json(json!({"ok":true}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        let item = install_provider(&host, Some(&endpoint)).await;
        let binding = select(&host, Some(&item)).await;
        let ext = TaskExtensions::load(app.handle(), &active.id, true)
            .await
            .unwrap()
            .unwrap();
        let (_tx, mut cancel) = watch::channel(false);
        let mut messages = [LlmMessage::system("已有提示")];
        let deadline = Duration::from_secs(8);
        // 模拟用户消息钩子尚未返回时移组。旧组不能再交给插件。
        let (_, _, first) = prepare_memory(Some(&ext), &state, &active.id, sid, false)
            .await
            .unwrap();
        state
            .connection_store
            .mutate_transient(|store| store.connections[0].group = Some("after".into()))
            .await;
        let stale = timeout(
            deadline,
            first.unwrap().inject(&state, &mut messages, &mut cancel),
        )
        .await
        .unwrap();
        assert!(stale.is_err() && received.is_empty());
        assert_eq!(messages[0].content, "已有提示");
        // 这次等插件已联网后才原 ID 修改主机，迟到的内容也不能进入模型。
        let (_, _, second) = prepare_memory(Some(&ext), &state, &active.id, sid, false)
            .await
            .unwrap();
        let (late, ()) = timeout(deadline, async {
            tokio::join!(
                second.unwrap().inject(&state, &mut messages, &mut cancel),
                async {
                    received.recv().await.unwrap();
                    state
                        .connection_store
                        .mutate_transient(|store| {
                            store.connections[0].host = "moved.invalid".into()
                        })
                        .await;
                    release.notify_one();
                }
            )
        })
        .await
        .unwrap();
        assert!(late.is_err());
        assert_eq!(messages[0].content, "已有提示");

        let ctx = ToolContext::new(
            state.ssh_manager.clone(),
            sid,
            &active.id,
            app.handle().clone(),
        );
        let recall = registry(&host, &item, &binding, true)
            .get("memory_recall")
            .unwrap();
        let (answer, ()) = timeout(deadline, async {
            tokio::join!(recall.execute(json!({"query":"reference"}), &ctx), async {
                received.recv().await.unwrap();
                state
                    .settings
                    .mutate_transient(|s| s.memory_settings.enabled = false)
                    .await;
                release.notify_one();
            })
        })
        .await
        .unwrap();
        let output = answer.unwrap();
        assert!(!output.success);
        assert!(!output.output.contains("plugin-only"));
        assert!(!output.output.contains("local-history"));
        server.abort();
    }));
}
