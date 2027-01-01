//! 从安装界面权限到实际命令的回环测试。模型仅走随机本机端口，不读真实账号。
use super::*;
use crate::agent::agent_loop::isolated_test_state;
use crate::memory::ScopeRef;
use crate::plugins::{test_plugin_bundle, Change, ExtensionTarget, Installed};
use axum::{routing::post, Json, Router};
use std::{path::Path, time::Duration};
use tauri::{App, Manager, Runtime};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use uuid::Uuid;

const ID: &str = "test.host";
const CONNECTION: &str = "demo-server";
const KEY: &str = "scripted-test-token";
const OPERATIONS: [&str; 4] = ["model.list", "model.ask", "memory.search", "memory.add"];

fn uuid() -> String {
    Uuid::new_v4().to_string()
}

async fn install(host: &PluginManager, bytes: Vec<u8>, grants: Vec<String>) -> Installed {
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, uuid())
        .await
        .unwrap();
    host.install(async { Ok(bytes) }, preview.digest, None, grants, uuid())
        .await
        .unwrap()
}

async fn setup<R: Runtime>(app: &App<R>, path: &Path) -> AgentHostRequest {
    let state = isolated_test_state(path);
    let mut settings = state.settings.read().await.clone();
    settings.memory_settings.enabled = true;
    let channel = uuid();
    settings.llm_registry.channels[0].id = channel.clone();
    let first = &mut settings.llm_registry.models[0];
    first.channel_id = channel;
    first.display_name = "当前模型".into();
    first.extra_body = Some(json!({"tools":[1],"messages":[{"content":"不应发送"}]}));
    let model_id = Some(first.id.clone());
    let mut other = first.clone();
    other.id = uuid();
    other.channel_id = "missing".into();
    other.display_name = "缺少渠道".into();
    settings.llm_registry.models.push(other);
    state.settings.replace(settings).await.unwrap();
    state
        .connection_store
        .mutate(|store| {
            for id in [CONNECTION, "other"] {
                store.add(
                    serde_json::from_value(json!({
                        "id":id, "name":id, "username":"demo-user", "host":"demo.invalid",
                        "port":22, "authMethod":"password", "group":"demo-group"
                    }))
                    .unwrap(),
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    let conversation = state
        .conversation_db
        .create_conversation(CONNECTION, "主对话")
        .unwrap();
    let manager = PluginManager::new(path);
    let grants = std::iter::once("ui:main".to_owned())
        .chain(OPERATIONS.map(|operation| format!("host:{operation}")))
        .collect::<Vec<_>>();
    let bytes = test_plugin_bundle(
        ID,
        "1.0.0",
        "(func (export \"run\") (param i32 i32) (result i32) local.get 1)",
        |spec| {
            spec["api"] = json!("^2.5");
            spec["permissions"] = json!({"required":grants, "optional":[]});
            spec["ui"] = json!([{
                "id":"main","slot":"agent.input.left","label":"测试",
                "view":{"kind":"stack","children": OPERATIONS.map(|operation|
                    json!({"kind":"host","label":"确认","operation":operation}))}
            }]);
        },
    );
    let installed = install(&manager, bytes, grants).await;
    assert!(app.manage(manager));
    assert!(app.manage(state));
    AgentHostRequest {
        permit: None,
        id: ID.into(),
        revision: installed.revision,
        entry: "main".into(),
        operation: "model.list".into(),
        request_id: uuid(),
        conversation_id: conversation.id,
        connection_id: CONNECTION.into(),
        model_id,
        expected_model: None,
        model_selection: None,
        memory: None,
        input: String::new(),
    }
}

async fn call<R: Runtime>(
    app: &App<R>,
    request: &AgentHostRequest,
) -> std::result::Result<String, AppError> {
    plugin_agent_host_operation(app.state(), app.state(), request.clone()).await
}

#[tokio::test]
async fn list_only_exposes_display_names_and_rejects_other_entries_targets_and_subagents() {
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    let request = setup(&app, dir.path()).await;
    let actual = call(&app, &request).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&actual).unwrap(),
        json!([{"name":"当前模型","current":true}])
    );
    let mut tampered = request.clone();
    tampered.entry = "other".into();
    assert!(call(&app, &tampered).await.is_err());
    let mut tampered = request.clone();
    tampered.revision = uuid();
    assert!(call(&app, &tampered).await.is_err());
    let mut tampered = request.clone();
    tampered.connection_id = "other".into();
    assert!(call(&app, &tampered).await.is_err());
    let mut tampered = request.clone();
    tampered.conversation_id = app
        .state::<AppState>()
        .conversation_db
        .create_sub_conversation(CONNECTION, "子任务", &request.conversation_id)
        .unwrap()
        .id;
    assert!(call(&app, &tampered).await.is_err());
    let mut tampered = request;
    tampered.operation = "terminal.execute".into();
    assert!(call(&app, &tampered).await.is_err());
}

#[tokio::test]
async fn ask_sends_one_text_only_and_revocation_interrupts_a_waiting_model() {
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    let mut request = setup(&app, dir.path()).await;
    request.operation = "model.ask".into();
    request.input = "你好".into();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", socket.local_addr().unwrap());
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let _ = tx.send(body.clone());
            async move {
                let reply = match body["messages"][0]["content"].as_str() {
                    Some("回显") => KEY,
                    Some("等待") => {
                        tokio::time::sleep(Duration::from_secs(40)).await;
                        "迟到"
                    }
                    _ => "收到",
                };
                let frame = json!({"choices":[{"index":0,"delta":{"role":"assistant",
                "content": reply,"reasoning_content":"内部思考"},"finish_reason":"stop"}]});
                (
                    [("content-type", "text/event-stream")],
                    format!("data: {frame}\n\ndata: [DONE]\n\n"),
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let state = app.state::<AppState>();
    let mut settings = state.settings.read().await.clone();
    settings.llm_registry.channels[0].base_url = url;
    settings.llm_registry.channels[0].api_key = KEY.into();
    state.settings.replace(settings.clone()).await.unwrap();
    assert!(call(&app, &request).await.is_err());
    let preview = |expected: ModelView| {
        let mut preflight = request.clone();
        preflight.input.clear();
        preflight.expected_model = Some(expected);
        plugin_agent_host_target(app.state(), app.state(), preflight)
    };
    let channel = &settings.llm_registry.channels[0];
    let selected = &settings.llm_registry.models[0];
    let expected = ModelView {
        model_name: selected.model_name.clone(),
        display_name: selected.display_name.clone(),
        channel_id: channel.id.clone(),
        channel_name: channel.name.clone(),
        base_url: channel.base_url.clone(),
        api_protocol: ApiProtocol::from_config_value(&channel.api_protocol)
            .as_str()
            .into(),
    };
    // 同一 ID 在前端仍显示旧设置时，拒绝在新渠道上发起调用。
    for field in ["url", "name", "channel", "protocol", "label"] {
        let mut old = expected.clone();
        match field {
            "url" => old.base_url.push_str("/old"),
            "name" => old.model_name.push('x'),
            "channel" => old.channel_name.push('x'),
            "protocol" => old.api_protocol = "responses".into(),
            _ => old.display_name.push('x'),
        }
        assert!(preview(old).await.is_err());
    }
    let choice = preview(expected).await.unwrap();
    request.model_selection = Some(choice.selection);
    // 确认和执行之间同步改写了地址，旧确认不能让请求转发到新地址。
    let mut changed = settings.clone();
    changed.llm_registry.channels[0].base_url.push_str("/other");
    state.settings.replace(changed).await.unwrap();
    assert!(call(&app, &request)
        .await
        .unwrap_err()
        .to_string()
        .contains("重新确认"));
    state.settings.replace(settings).await.unwrap();
    let mut stale = request.clone();
    stale.model_id = Some(uuid());
    assert!(call(&app, &stale).await.is_err());
    assert!(rx.try_recv().is_err());
    assert_eq!(call(&app, &request).await.unwrap(), "收到");
    let body = rx.try_recv().unwrap();
    assert!(body.get("tools").is_none());
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "你好");
    request.input = "回显".into();
    let error = call(&app, &request).await.unwrap_err();
    assert!(!error.to_string().contains(KEY));
    assert!(rx.try_recv().is_ok());
    request.input = "等待".into();
    let manager = app.state::<PluginManager>();
    for disable in [false, true] {
        request.request_id = uuid();
        let operation = call(&app, &request);
        let revoke = async {
            assert!(rx.recv().await.is_some());
            if disable {
                manager
                    .change(
                        ID.into(),
                        request.revision.clone(),
                        Change::Disable,
                        vec![],
                        uuid(),
                    )
                    .await
                    .unwrap();
            } else {
                assert!(manager.cancel(&request.request_id));
            }
        };
        let (answer, ()) = timeout(Duration::from_secs(15), async {
            tokio::join!(operation, revoke)
        })
        .await
        .unwrap();
        assert!(matches!(answer, Err(AppError::Cancelled(_))));
    }
    server.abort();
}

#[tokio::test]
async fn model_service_charges_one_attempt_even_on_retryable_failure_and_rechecks_credentials() {
    use crate::config::keychain::{self, SecretSlot};
    use crate::llm::registry::NetPolicy;
    use axum::http::StatusCode;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::sync::Notify;

    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    let mut button = setup(&app, dir.path()).await;
    button.operation = "model.ask".into();
    let state = app.state::<AppState>();
    let host = app.state::<PluginManager>();
    // 按实际到达的 HTTP 请求计数，依次给出限流、临时错误、成功但无正文。
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = attempts.clone();
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut settings = state.settings.read().await.clone();
    let channel = &mut settings.llm_registry.channels[0];
    channel.base_url = format!("http://{}/v1", socket.local_addr().unwrap());
    channel.api_key.clear();
    // setup 随机生成渠道 ID，cfg(test) 只编入内存存储。
    let slot = SecretSlot::LlmChannel(channel.id.clone());
    keychain::set(&slot, KEY).unwrap();
    settings.llm_registry.net_policy = NetPolicy {
        retry_delay_secs: 0.01,
        ..Default::default()
    };
    let retries = settings.llm_registry.net_policy.max_retries as usize;
    assert!(retries > 0);
    state.settings.replace(settings.clone()).await.unwrap();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let index = seen.fetch_add(1, Ordering::SeqCst);
            async move {
                let (code, mime, data) = match index {
                    1 => (StatusCode::SERVICE_UNAVAILABLE, "application/json", r#"{"error":{"message":"busy"}}"#),
                    2 => (StatusCode::OK, "text/event-stream",
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"),
                    _ => (StatusCode::TOO_MANY_REQUESTS, "application/json", r#"{"error":{"message":"limited"}}"#),
                };
                (code, [("content-type", mime)], data)
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });

    let input = "ask";
    let step = json!({"host":{"operation":"model.ask","input":input}}).to_string();
    let wat = format!(
        r#"(data (i32.const 8192) {step:?})
        (func (export "run") (param i32 i32) (result i32)
          i32.const 0 i32.const 8192 i32.const {n} memory.copy i32.const {n})"#,
        n = step.len()
    );
    let id = "test.ask";
    let grants = vec!["invoke:model.ask".to_string()];
    let bytes = test_plugin_bundle(id, "1.0.0", &wat, |manifest| {
        manifest["api"] = json!("^2.8");
        manifest["permissions"] = json!({"required":grants,"optional":[]});
        manifest["services"] = json!({"hostOperations":["model.ask"]});
    });
    let caller = install(&host, bytes, grants).await;
    let preview = async |request: &AgentHostRequest| {
        let mut preflight = request.clone();
        preflight.input.clear();
        preflight.model_selection = None;
        let (_, view, _) = model_target(&state, &host, &settings.llm_registry, request)
            .await
            .unwrap();
        preflight.expected_model = Some(view);
        plugin_agent_host_target(app.state(), app.state(), preflight)
            .await
            .unwrap()
            .selection
    };
    for index in 0..4 {
        let signal = Arc::new(Notify::new());
        let notify = signal.clone();
        host.observe_invocations(move || notify.notify_one());
        let run = host.inner().clone();
        let revision = caller.revision.clone();
        let task = tokio::spawn(async move {
            run.run(id.into(), revision, "execute".into(), String::new(), uuid())
                .await
        });
        timeout(Duration::from_secs(10), signal.notified())
            .await
            .unwrap();
        let queued = serde_json::to_value(host.service_requests()).unwrap();
        assert_eq!(queued[0]["operation"], "model.ask");
        assert_eq!(queued[0]["input"], input);
        let ticket = queued[0]["ticket"].as_str().unwrap();
        let mut request = button.clone();
        request.id = id.into();
        request.revision = caller.revision.clone();
        request.entry = format!("@invoke:{ticket}");
        request.request_id = uuid();
        request.input = input.into();
        request.permit = Some(
            host.service_permit(ticket.into(), request.conversation_id.clone())
                .await
                .unwrap(),
        );
        let selection = preview(&request).await;
        assert!(!host
            .service_model_budget(ticket, selection.clone(), None)
            .unwrap());
        assert!(host
            .service_model_budget(ticket, selection.clone(), Some(1))
            .unwrap());
        request.model_selection = Some(selection.clone());
        if index == 3 {
            // 同一渠道只更换凭据。新预览无旧额度，旧预览不能带新凭据发出请求。
            keychain::set(&slot, "another-scripted-token").unwrap();
            let fresh = preview(&request).await;
            assert_ne!(fresh, selection);
            // 先以仍有额度的旧选择提交，避免查新选择时清掉旧额度掩盖执行层缺少复核。
            assert!(host
                .service_model_budget(ticket, selection.clone(), None)
                .unwrap());
            assert!(call(&app, &request)
                .await
                .unwrap_err()
                .to_string()
                .contains("重新确认"));
            assert_eq!(attempts.load(Ordering::SeqCst), 3);
            assert!(!host.service_model_budget(ticket, fresh, None).unwrap());
            assert!(!host.service_model_budget(ticket, selection, None).unwrap());
        } else {
            assert!(call(&app, &request).await.is_err());
            assert_eq!(attempts.load(Ordering::SeqCst), index + 1);
            assert!(!host.service_model_budget(ticket, selection, None).unwrap());
        }
        host.service_reply(ticket, None).unwrap();
        assert!(matches!(task.await.unwrap(), Err(PluginError::Cancelled)));
    }
    // 对照同一渠道的旧表单按钮，确认服务真的触发了自动重试条件。
    button.model_selection = Some(preview(&button).await);
    button.input = input.into();
    assert!(call(&app, &button).await.is_err());
    assert_eq!(attempts.load(Ordering::SeqCst), 3 + 1 + retries);
    server.abort();
}

#[tokio::test]
async fn same_model_plugin_reenabled_between_confirmation_and_call_rejects_the_old_choice() {
    use crate::plugins::MODEL_PROVIDER;
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    let mut request = setup(&app, dir.path()).await;
    let manager = app.state::<PluginManager>();
    let state = app.state::<AppState>();
    let plugin = "test.adapter";
    let bytes = test_plugin_bundle(
        plugin,
        "1.0.0",
        "(func (export \"run\") (param i32 i32) (result i32) unreachable)",
        |spec| {
            spec["api"] = json!("^2.1");
            spec["permissions"] = json!({"required":[MODEL_PROVIDER], "optional":[]});
            spec["modelProvider"] = json!({
                "auth":"none","endpoint":"https://example.invalid/model",
                "modelsOp":2,"requestOp":3,"eventOp":4
            });
        },
    );
    let installed = install(&manager, bytes, vec![MODEL_PROVIDER.into()]).await;
    let mut settings = state.settings.read().await.clone();
    let channel = &mut settings.llm_registry.channels[0];
    channel.base_url = format!("https://marcel-plugin.invalid/{plugin}");
    channel.api_protocol = "plugin".into();
    channel.api_key.clear();
    state.settings.replace(settings.clone()).await.unwrap();
    request.operation = "model.ask".into();
    let (_, view, _) = model_target(&state, &manager, &settings.llm_registry, &request)
        .await
        .unwrap();
    request.expected_model = Some(view);
    let choice = plugin_agent_host_target(app.state(), app.state(), request.clone())
        .await
        .unwrap();
    assert_eq!(choice.revision.as_ref(), Some(&installed.revision));
    assert_eq!(choice.plugin_id.as_deref(), Some(plugin));
    let config = settings
        .llm_registry
        .resolve_model(request.model_id.as_deref().unwrap())
        .unwrap()
        .config;
    let waiting = LlmManager::new_with_plugin(
        config,
        Some((manager.inner().clone(), installed.revision.clone())),
    )
    .unwrap();
    let disabled = manager
        .change(
            plugin.into(),
            installed.revision,
            Change::Disable,
            vec![],
            uuid(),
        )
        .await
        .unwrap()
        .unwrap();
    manager
        .change(
            plugin.into(),
            disabled.revision,
            Change::Enable,
            vec![MODEL_PROVIDER.into()],
            uuid(),
        )
        .await
        .unwrap();
    let fresh = plugin_agent_host_target(app.state(), app.state(), request.clone())
        .await
        .unwrap();
    assert_ne!(choice.selection, fresh.selection);
    // 适配器已经构造、尚未首次取实例时换包，也必须拒绝，不能进入新插件的 run。
    assert!(waiting
        .list_models()
        .await
        .unwrap_err()
        .to_string()
        .contains("授权已变更"));
    request.expected_model = None;
    request.model_selection = Some(choice.selection);
    request.input = "仅向原适配器提问".into();
    assert!(call(&app, &request)
        .await
        .unwrap_err()
        .to_string()
        .contains("重新确认"));
}

async fn install_memory(manager: &PluginManager) -> Installed {
    let answer = r#"{"result":{"text":"outside"}}"#;
    let code = format!(
        r#"(data (i32.const 8192) "{escaped}")
      (func (export "run") (param i32 i32) (result i32)
        i32.const 0 i32.const 8192 i32.const {len} memory.copy i32.const {len})"#,
        escaped = answer.replace('"', r#"\""#),
        len = answer.len()
    );
    let bytes = test_plugin_bundle("test.memory", "1.0.0", &code, |spec| {
        spec["api"] = json!("^2.3");
        spec["permissions"] = json!({"required":["provider:memory"],"optional":[]});
        spec["services"] = json!({"providers":[{"kind":"memory","op":2}]});
    });
    install(manager, bytes, vec!["provider:memory".into()]).await
}

#[tokio::test]
async fn memory_obeys_the_active_machine_provider_and_switch_without_falling_back() {
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    let mut request = setup(&app, dir.path()).await;
    request.operation = "memory.add".into();
    request.memory = Some(
        plugin_agent_host_target(app.state(), app.state(), request.clone())
            .await
            .unwrap(),
    );
    request.input = "部署偏好\n只用灰度".into();
    call(&app, &request).await.unwrap();
    let state = app.state::<AppState>();
    let store = &state.memory.store;
    let own_scope = ScopeRef::host(CONNECTION);
    let own = store.list_scopes(std::slice::from_ref(&own_scope)).unwrap();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].title, "部署偏好");
    assert_eq!(own[0].content, request.input);
    assert_eq!(store.count_scope(&ScopeRef::user()).unwrap(), 0);
    let duplicate = call(&app, &request).await.unwrap_err();
    assert!(!duplicate.to_string().contains("灰度"));
    request.operation = "memory.search".into();
    request.input = "灰度".into();
    assert!(call(&app, &request).await.unwrap().contains("只用灰度"));
    let mut other = request.clone();
    other.connection_id = "other".into();
    other.conversation_id = state
        .conversation_db
        .create_conversation(&other.connection_id, "其他对话")
        .unwrap()
        .id;
    assert!(call(&app, &other).await.is_err());
    other.memory = Some(
        plugin_agent_host_target(app.state(), app.state(), other.clone())
            .await
            .unwrap(),
    );
    assert!(call(&app, &other).await.unwrap().is_empty());
    let manager = app.state::<PluginManager>();
    let provider = install_memory(&manager).await;
    manager
        .select_provider(
            ProviderKind::Memory,
            String::new(),
            Some(ExtensionTarget::from(&provider)),
        )
        .await
        .unwrap();
    // 已经确认的是内置库，不能交给刚刚切换来的插件。
    assert!(call(&app, &request).await.is_err());
    request.memory = Some(
        plugin_agent_host_target(app.state(), app.state(), request.clone())
            .await
            .unwrap(),
    );
    assert_eq!(call(&app, &request).await.unwrap(), "outside");
    request.operation = "memory.add".into();
    assert!(!call(&app, &request).await.unwrap().contains("outside"));
    assert_eq!(store.count_scope(&own_scope).unwrap(), 1);
    manager
        .change(
            provider.manifest.id,
            provider.revision,
            Change::Disable,
            vec![],
            uuid(),
        )
        .await
        .unwrap();
    assert!(call(&app, &request).await.is_err());
    assert_eq!(store.count_scope(&own_scope).unwrap(), 1);
    request.operation = "memory.search".into();
    assert!(call(&app, &request).await.is_err());
    let selection = manager
        .provider_binding(ProviderKind::Memory)
        .await
        .unwrap()
        .selection;
    manager
        .select_provider(ProviderKind::Memory, selection, None)
        .await
        .unwrap();
    request.memory = Some(
        plugin_agent_host_target(app.state(), app.state(), request.clone())
            .await
            .unwrap(),
    );
    assert!(call(&app, &request).await.unwrap().contains("只用灰度"));
    let mut disabled = state.settings.read().await.clone();
    disabled.memory_settings.enabled = false;
    state.settings.replace(disabled).await.unwrap();
    assert!(call(&app, &request).await.is_err());
}

#[tokio::test]
async fn memory_confirmation_rejects_a_replaced_or_deleted_machine_but_allows_temporary_targets() {
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    let mut request = setup(&app, dir.path()).await;
    let state = app.state::<AppState>();
    let preview = |request: &AgentHostRequest| {
        plugin_agent_host_target(app.state(), app.state(), request.clone())
    };
    request.operation = "memory.add".into();
    request.input = "只写入已确认的机器".into();
    let choice = preview(&request).await.unwrap();
    let encoded = serde_json::to_string(&choice).unwrap();
    for private in ["demo.invalid", "demo-user", "demo-group", CONNECTION] {
        assert!(!encoded.contains(private));
    }
    request.memory = Some(choice);
    state
        .connection_store
        .mutate_transient(|store| {
            store.connections[0].host = "changed.invalid".into();
        })
        .await;
    assert!(call(&app, &request).await.is_err());
    request.memory = Some(preview(&request).await.unwrap());
    state
        .connection_store
        .mutate_transient(|store| {
            store.connections.retain(|row| row.id != CONNECTION);
        })
        .await;
    assert!(call(&app, &request).await.is_err());
    assert!(preview(&request).await.is_err());
    assert_eq!(
        state
            .memory
            .store
            .count_scope(&ScopeRef::host(CONNECTION))
            .unwrap(),
        0
    );
    request.connection_id = "debug:local".into();
    request.conversation_id = state
        .conversation_db
        .create_conversation(&request.connection_id, "调试会话")
        .unwrap()
        .id;
    request.memory = Some(preview(&request).await.unwrap());
    assert!(call(&app, &request).await.is_ok());
}

#[tokio::test]
async fn queued_host_actions_recheck_memory_switch_group_and_conversation() {
    use crate::memory::service::while_memory_queued;

    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    let mut request = setup(&app, dir.path()).await;
    let manager = app.state::<PluginManager>();
    let state = app.state::<AppState>();
    let provider = install_memory(&manager).await;
    manager
        .select_provider(
            ProviderKind::Memory,
            String::new(),
            Some(ExtensionTarget::from(&provider)),
        )
        .await
        .unwrap();
    request.input = "私有内容".into();
    for (operation, change) in [
        ("memory.add", "disable"),
        ("memory.search", "group"),
        ("memory.add", "archive"),
    ] {
        request.operation = operation.into();
        request.request_id = uuid();
        request.memory = Some(
            plugin_agent_host_target(app.state(), app.state(), request.clone())
                .await
                .unwrap(),
        );
        let result = while_memory_queued(&manager, call(&app, &request), async {
            match change {
                "disable" => {
                    state
                        .settings
                        .mutate_transient(|s| s.memory_settings.enabled = false)
                        .await
                }
                "group" => {
                    state
                        .connection_store
                        .mutate_transient(|store| {
                            store.connections[0].group = Some("另一组".into());
                        })
                        .await
                }
                _ => assert!(state
                    .conversation_db
                    .archive_conversation(&request.conversation_id)
                    .unwrap()),
            }
        })
        .await;
        let error = result.unwrap_err().to_string();
        assert!(!error.contains("outside"), "{error}");
        state
            .settings
            .mutate_transient(|s| s.memory_settings.enabled = true)
            .await;
    }
    assert_eq!(
        state
            .memory
            .store
            .count_scope(&ScopeRef::host(CONNECTION))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn profile_controls_only_its_conversation_and_switching_back_requires_new_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    let mut request = setup(&app, dir.path()).await;
    request.operation = "memory.search".into();
    request.input = "关键词".into();
    let preview = |request: &AgentHostRequest| {
        plugin_agent_host_target(app.state(), app.state(), request.clone())
    };
    request.memory = Some(preview(&request).await.unwrap());
    let before = request.clone();
    let mut other = request.clone();
    other.conversation_id = app
        .state::<AppState>()
        .conversation_db
        .create_conversation(CONNECTION, "同一台机器的另一对话")
        .unwrap()
        .id;
    other.memory = Some(preview(&other).await.unwrap());

    let manager = app.state::<PluginManager>();
    let provider = install_memory(&manager).await;
    let change = |value: Value| {
        manager.change_profile(
            request.conversation_id.clone(),
            serde_json::from_value(value).unwrap(),
        )
    };
    let providers = ProviderKind::ALL.map(|kind| {
        json!({
            "kind":kind, "pluginId": (kind == ProviderKind::Memory).then_some(&provider.manifest.id)
        })
    });
    let saved = serde_json::to_value(change(json!({"op":"save","profile":{
        "name":"专属知识库","plugins":[{"id":provider.manifest.id, "revision":provider.revision}],
        "providers":providers
    }})).await.unwrap()).unwrap();
    let profile = &saved["profiles"][0];
    let selected = serde_json::to_value(
        change(json!({"op":"select","selection":saved["selection"],
        "id":profile["id"],"revision":profile["revision"]}))
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(call(&app, &before).await.is_err());
    request.memory = Some(preview(&request).await.unwrap());
    assert_eq!(call(&app, &request).await.unwrap(), "outside");
    assert!(call(&app, &other).await.unwrap().is_empty());
    change(json!({"op":"select","selection":selected["selection"],"id":null,"revision":null}))
        .await
        .unwrap();
    assert!(call(&app, &request).await.is_err());
    assert!(call(&app, &before).await.is_err());
    request.memory = Some(preview(&request).await.unwrap());
    assert!(call(&app, &request).await.unwrap().is_empty());
}
