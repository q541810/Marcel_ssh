//! 同一设备依次使用内置记忆、插件、总开关和失效的选择。
//! 内置库预置唯一标记，让任何误回退都能在模型请求中被发现。
use super::*;
use crate::memory::model::{BatchContext, Inject, Kind, NewMemory, Scope, Source, WriteOp};
use crate::plugins::{ExtensionTarget, ProviderKind};
use std::sync::atomic::{AtomicBool, Ordering};

const PROVIDER: &str = "scripted.memory";
const KIND: ProviderKind = ProviderKind::Memory;
const SESSION: &str = "memory-agent";
const LOCAL: &str = "只存在于内置库的内容-40615";
const REMOTE: &str = "由已选插件提供的参考内容-8913";
const WRITE: &str = "这条内容只能写给选中的插件";
const CASES: [(&str, Memory); 13] = [
    ("memory-local", Memory::Local),
    ("memory-plugin", Memory::Add),
    ("memory-child", Memory::Child),
    ("memory-unreachable", Memory::NetworkFailure),
    ("memory-while-loading", Memory::SwitchOffDuringLoad),
    ("memory-while-approving", Memory::SwitchOff),
    ("memory-off", Memory::Off),
    ("memory-child-off", Memory::ChildOff),
    ("memory-stale", Memory::Stale),
    ("memory-stale-child", Memory::ChildStale),
    ("memory-stale-notice", Memory::NoticeStale),
    ("memory-stale-off", Memory::Off),
    ("memory-restored", Memory::Local),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Memory {
    Local,
    Add,
    Child,
    NetworkFailure,
    SwitchOffDuringLoad,
    SwitchOff,
    Off,
    ChildOff,
    Stale,
    ChildStale,
    NoticeStale,
}
use Memory::*;

fn add_input() -> Value {
    json!({"action":"add","scope":"host","kind":"fact","title":"写入插件","content":WRITE,"inject":"full"})
}

fn step(label: &'static str, case: Memory, frames: Vec<Value>) -> ModelStep {
    ModelStep {
        label,
        frames,
        error_status: None,
        abort_stream: false,
        check: Box::new(move |request| {
            let messages = request["messages"].as_array().ok_or("missing messages")?;
            let system = messages
                .iter()
                .find(|m| m["role"] == "system")
                .ok_or("missing system prompt")?
                .to_string();
            require(
                system.contains(LOCAL) == (case == Local),
                "内置记忆应仅在明确选择内置时注入",
            )?;
            require(
                system.contains(REMOTE) == matches!(case, Add | Child | SwitchOff),
                "插件记忆只进入已选且可用的请求",
            )?;
            let tools = request["tools"].as_array().ok_or("missing tools")?;
            let has = |name: &str| tools.iter().any(|t| t["function"]["name"] == name);
            if matches!(case, Off | ChildOff) {
                require(
                    !has("memory") && !has("memory_recall"),
                    "总开关关闭时不应有记忆工具",
                )?;
            }
            if case == Child {
                require(!has("memory") && has("memory_recall"), "子任务只能读取记忆")?;
            }
            Ok(())
        }),
    }
}

#[test]
fn scripted_production_loop_plugin_memory() {
    let mut steps = Vec::new();
    for (id, case) in CASES {
        if matches!(case, Add | SwitchOff) {
            steps.push(step(id, case, tool_call_frames(id, "memory", &add_input())));
        }
        steps.push(step(id, case, text_frames(FINAL_TEXT)));
    }
    with_plugins(steps, exercise_memory);
}

fn seed_builtin(state: &AppState) {
    state
        .memory
        .store
        .apply(
            &BatchContext::new(Source::User, None),
            &[WriteOp::Add {
                memory: NewMemory {
                    scope: Scope::User,
                    scope_key: String::new(),
                    kind: Kind::Fact,
                    title: "预置记忆".into(),
                    content: LOCAL.into(),
                    pinned: false,
                    inject: Inject::Full,
                    source_conversation_id: None,
                    source_message_id: None,
                },
            }],
        )
        .unwrap();
}

async fn enabled(state: &AppState, on: bool) {
    state
        .settings
        .mutate_transient(|s| s.memory_settings.enabled = on)
        .await;
}

async fn exercise_memory(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    seed_builtin(state);
    // 在册连接带 test-connection，插件只应收到作用域标识。
    let _ssh = state
        .ssh_manager
        .register_exec_loopback_session(SESSION, None)
        .await;
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", socket.local_addr().unwrap());
    let (tx, mut observed) = mpsc::unbounded_channel();
    let unavailable = Arc::new(AtomicBool::new(false));
    let fail = unavailable.clone();
    let pending = Arc::new(Mutex::new(None::<oneshot::Receiver<()>>));
    let gate = pending.clone();
    let router = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            let blocked = gate.lock().take();
            let _ = tx.send(body["input"].clone());
            let status = if fail.load(Ordering::SeqCst) {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::OK
            };
            async move {
                if let Some(wait) = blocked {
                    let _ = wait.await;
                }
                (status, Json(json!({"ok":true})))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let code = probe_wat(&[(20, json!({"text":REMOTE}))]);
    let grants = ["network:probe", "provider:memory"];
    let bundle = test_plugin_bundle(PROVIDER, "1.0.0", &code, |m| {
        m["api"] = json!("^2.3");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":grants,"optional":[]});
        m["services"] = json!({
            "routes":[{"id":"probe","name":"记忆回环","method":"POST","endpoint":endpoint}],
            "providers":[{"kind":"memory","op":20}]
        });
    });
    let item = install(plugins, bundle, &grants).await;
    let manager = AgentManager::new(state.clone());
    let db = &state.conversation_db;
    let parent = db.create_conversation("test-connection", "parent").unwrap();
    let (listener, mut approvals) = capture_approvals(app);
    let events = crate::record_test_events(app.handle());
    let mut selection = String::new();
    for (id, case) in CASES {
        enabled(state, !matches!(case, Off | ChildOff)).await;
        unavailable.store(case == NetworkFailure, Ordering::SeqCst);
        if case == Add {
            let rows = plugins
                .select_provider(KIND, String::new(), Some(ExtensionTarget::from(&item)))
                .await
                .unwrap();
            selection = rows
                .iter()
                .find(|r| r.kind == KIND)
                .unwrap()
                .selection
                .clone();
        } else if case == Stale {
            plugins
                .change(
                    PROVIDER.into(),
                    item.revision.clone(),
                    Change::Disable,
                    vec![],
                    "memory-disable".into(),
                )
                .await
                .unwrap();
            let rows = plugins.provider_bindings().await.unwrap();
            let binding = rows.iter().find(|r| r.kind == KIND).unwrap();
            assert_eq!(binding.plugin_id.as_deref(), Some(PROVIDER));
            assert!(binding.revision.is_none());
        } else if case == Local && !selection.is_empty() {
            plugins
                .select_provider(KIND, selection.clone(), None)
                .await
                .unwrap();
        }
        let spec = if matches!(case, Child | ChildOff | ChildStale) {
            // 每组子任务各有自己的父任务。选择从父任务的启动快照继承。
            let mut task = parent_task_fixture("scripted-parent", &parent.id);
            task.extensions =
                crate::agent::extensions::TaskExtensions::load(app.handle(), &parent.id, true)
                    .await
                    .unwrap();
            state.agent_tasks.write().insert(task.id.clone(), task);
            let chat = db
                .create_sub_conversation("test-connection", id, &parent.id)
                .unwrap();
            local_spec(id, &chat.id, PROMPT, AgentMode::Agent)
        } else {
            let chat = db.create_conversation("test-connection", id).unwrap();
            let mut spec = main_spec(id, &chat.id, PROMPT);
            spec.mode = AgentMode::Agent;
            spec.session_id = SESSION.into();
            if case == NoticeStale {
                spec.prompt_origin = PromptOrigin::JobNotice;
            }
            spec
        };
        let conversation = spec.conversation_id.clone();
        let release = (case == SwitchOffDuringLoad).then(|| {
            let (release, wait) = oneshot::channel();
            *pending.lock() = Some(wait);
            release
        });
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        let mut pending_input = None;
        if let Some(release) = release {
            // 插件已收到请求，模型尚未拿到资料。关闭记忆后再允许服务返回。
            pending_input = Some(while_running(&mut task, &mut observed, model, "记忆请求").await);
            enabled(state, false).await;
            release.send(()).unwrap();
        }
        if matches!(case, Add | SwitchOff) {
            let approval = while_running(&mut task, &mut approvals, model, "插件记忆审批").await;
            assert_eq!(approval["approval"]["toolName"], "memory");
            assert_eq!(approval["approval"]["metadata"]["pluginId"], PROVIDER);
            if case == SwitchOff {
                // 模型已要求写入，审批未完成时关闭总开关，旧卡片也不能越权提交。
                enabled(state, false).await;
            }
            approve(app, id).await;
        }
        let reply = timeout(DEADLINE, task).await.unwrap();
        model.assert_no_errors();
        assert_eq!(reply.as_deref(), Some(FINAL_TEXT), "{id}");
        let stream = format!("agent://stream/{id}");
        assert!(events_contain(&events.lock(), &stream, "done"));
        let warned = events.lock().iter().any(|e| {
            e["event"] == stream
                && e["data"]["type"] == "pluginMemoryUnavailable"
                && e["data"]["conversationId"] == conversation
        });
        assert_eq!(warned, matches!(case, Stale | NetworkFailure), "{id}");
        let rows = db.load_messages(&conversation).unwrap();
        if matches!(case, Add | SwitchOff) {
            let row = rows.iter().find(|r| r.role == "tool").unwrap();
            let saved: Value =
                serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
            assert_eq!(saved["success"], case == Add, "{id} {}", row.content);
        }
        if case != Local {
            assert!(state
                .memory
                .store
                .snapshot(&conversation)
                .unwrap()
                .is_none());
        }
        if matches!(
            case,
            Add | SwitchOff | Child | NetworkFailure | SwitchOffDuringLoad
        ) {
            let input = pending_input
                .unwrap_or_else(|| observed.try_recv().expect("必须向已选记忆插件请求注入"));
            let scopes = &input["scopes"];
            assert_eq!(
                input,
                json!({"action":"inject","scopes":scopes,"readOnly":case==Child})
            );
            assert_eq!(scopes[0], json!({"scope":"user","key":""}));
            if case == Child {
                assert_eq!(scopes.as_array().unwrap().len(), 1);
            } else {
                assert_eq!(scopes[1]["scope"], "host");
                assert!(!scopes[1]["key"].as_str().unwrap().is_empty());
                assert!(!scopes.to_string().contains("test-connection"));
            }
            if case == Add {
                let mut expected = add_input();
                expected["scope"] = scopes[1].clone();
                expected["scopes"] = scopes.clone();
                assert_eq!(observed.try_recv().unwrap(), expected);
            }
        }
        assert!(observed.is_empty(), "{id} 存在意料之外的记忆插件调用");
        let local = state.memory.store.list_all().unwrap();
        assert_eq!(local.len(), 1, "插件写入不能污染内置库");
        assert_eq!(local[0].content, LOCAL);
    }
    app.unlisten(listener);
    server.abort();
}
