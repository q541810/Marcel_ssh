//! 把插件当作普通安装包，沿主 Agent → 审批 → WASM → 宿主路由 → 模型跑完整轮。
//! 回环服务先交出收到的正文，再由测试放行，避免靠延时猜测是否已开始执行。
#[path = "plugin_control_tests.rs"]
mod control_tests;
#[path = "plugin_engine_tests.rs"]
mod engine_tests;
#[path = "plugin_history_tests.rs"]
mod history_tests;
#[path = "plugin_hook_tests.rs"]
mod hook_tests;
#[path = "plugin_image_tests.rs"]
mod image_tests;
#[path = "plugin_independent_tests.rs"]
mod independent_tests;
#[path = "plugin_memory_tests.rs"]
mod memory_tests;
#[path = "plugin_model_routing_tests.rs"]
mod model_routing_tests;
#[path = "plugin_nested_tests.rs"]
mod nested_tests;
#[path = "plugin_registry_tests.rs"]
mod registry_tests;
#[path = "plugin_replacement_tests.rs"]
mod replacement_tests;
#[path = "plugin_stream_tests.rs"]
mod stream_tests;
#[path = "plugin_team_tests.rs"]
mod team_tests;
#[path = "plugin_tool_chain_tests.rs"]
mod tool_chain_tests;
#[path = "plugin_tool_pipeline_tests.rs"]
mod tool_pipeline_tests;
#[path = "plugin_tool_tests.rs"]
mod tool_tests;
#[path = "plugin_workflow_tests.rs"]
mod workflow_tests;

use super::*;
use crate::agent::tools::plugin::plugin_tool_name;
use crate::plugins::{test_plugin_bundle, Change, Installed, PluginManager};
use tokio::sync::oneshot;
use tokio::time::timeout;

type App = tauri::App<tauri::Wry>;

/// 每个用例独立的插件库、会话库和模型脚本。插件必须经过真实安装和启动入口。
fn with_plugins(
    steps: Vec<ModelStep>,
    test: impl std::ops::AsyncFnOnce(&App, &AppState, &PluginManager, &ScriptedModel),
) {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let model = ScriptedModel::start(steps).await;
        let exec = Arc::new(ScriptedExec::default());
        let state = isolated_state(dir.path(), &model.base_url, exec.clone());
        let plugins = PluginManager::new(dir.path());
        assert!(app.manage(state.clone()));
        assert!(app.manage(plugins.clone()));
        state
            .ssh_manager
            .register_loopback_session(CARD_SESSION)
            .await;
        test(&app, &state, &plugins, &model).await;
        model.assert_consumed();
        assert!(exec.commands.lock().is_empty());
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<PluginManager>());
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

async fn install(plugins: &PluginManager, bytes: Vec<u8>, grants: &[&str]) -> Installed {
    let preview = plugins
        .inspect(async { Ok(bytes.clone()) }, "preview".into())
        .await
        .unwrap();
    plugins
        .install(
            async { Ok(bytes) },
            preview.digest,
            preview.current.map(|item| item.revision),
            grants.iter().map(|&s| s.to_owned()).collect(),
            "install".into(),
        )
        .await
        .unwrap()
}

/// 控制类事件必须走用户显式选择的组合；仅安装并授予权限不应生效。
async fn select_controls(plugins: &PluginManager, conversation_id: &str, plugin: &Installed) {
    select_control_set(plugins, conversation_id, &[plugin]).await;
}

async fn select_control_set(plugins: &PluginManager, conversation_id: &str, items: &[&Installed]) {
    select_composed_set(plugins, conversation_id, items, &[]).await;
}

async fn select_composed_set(
    plugins: &PluginManager,
    conversation_id: &str,
    items: &[&Installed],
    assignments: &[(crate::plugins::ProviderKind, &Installed)],
) {
    let name = uuid::Uuid::new_v4().to_string();
    let targets: Vec<_> = items
        .iter()
        .map(|item| json!({"id": item.manifest.id, "revision": item.revision}))
        .collect();
    let providers: Vec<_> = crate::plugins::ProviderKind::ALL
        .into_iter()
        .map(|kind| {
            let id = assignments
                .iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, item)| &item.manifest.id);
            json!({"kind": kind, "pluginId": id})
        })
        .collect();
    let save = serde_json::from_value(json!({"op": "save", "profile": {
        "id": null, "revision": null, "name": name, "modelId": null,
        "plugins": targets,
        "providers": providers
    }}))
    .unwrap();
    let saved = plugins
        .change_profile(conversation_id.into(), save)
        .await
        .unwrap();
    let state = serde_json::to_value(saved).unwrap();
    let profile = state["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .unwrap();
    let select = serde_json::from_value(json!({
        "op": "select", "id": profile["id"], "revision": profile["revision"],
        "selection": state["selection"]
    }))
    .unwrap();
    plugins
        .change_profile(conversation_id.into(), select)
        .await
        .unwrap();
}

fn capture_approvals(app: &App) -> (tauri::EventId, mpsc::UnboundedReceiver<Value>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let listener = app.listen(AGENT_INTERACTION_EVENT, move |e| {
        let _ = tx.send(serde_json::from_str(e.payload()).unwrap());
    });
    (listener, rx)
}

/// 若模型请求已经失败，立即给出失败原因，不等后续不可能发生的审批或路由超时。
async fn while_running<T>(
    task: &mut (impl std::future::Future<Output = Option<String>> + Unpin),
    rx: &mut mpsc::UnboundedReceiver<T>,
    model: &ScriptedModel,
    expected: &str,
) -> T {
    tokio::select! {
        incoming = timeout(DEADLINE, rx.recv()) => incoming.expect(expected).unwrap(),
        reply = task => {
            model.assert_no_errors();
            panic!("等待{expected}时任务提前结束：{reply:?}")
        }
    }
}

async fn approve(app: &App, id: &str) {
    crate::commands::agent_lifecycle::agent_approve_operation(
        app.handle().clone(),
        app.state::<AppState>(),
        id.into(),
        id.into(),
    )
    .await
    .unwrap();
}

const PLUGIN: &str = "scripted.lookup";
const TOOL: &str = "lookup";
const ANSWER: &str = "本机插件查询结果：还有七次。";
const REJECT: &str = "本次不允许查询额度";
const HIDDEN: [&str; 5] = [
    "plugin-ungranted",
    "plugin-plan",
    "plugin-notice",
    "plugin-sub",
    "plugin-local-sub",
];

#[derive(Clone, Copy, PartialEq)]
enum Decision {
    Deny,
    ReenableBeforeApproval,
    Allow,
    StopDuringRequest,
}

const CALLS: [(&str, Decision); 4] = [
    ("plugin-denied", Decision::Deny),
    ("plugin-old-revision", Decision::ReenableBeforeApproval),
    ("plugin-approved", Decision::Allow),
    ("plugin-stopped", Decision::StopDuringRequest),
];

fn probe_wat(replies: &[(u32, Value)]) -> String {
    use std::fmt::Write;
    // 第一步将收到的完整 JSON 作为 POST 的 body。回包后必须在同一实例继续，
    // 根据操作编号返回该入口的固定应答。
    let prefix = r#"{"http":{"route":"probe","body":"#;
    let mut data = String::new();
    let mut code = String::new();
    let mut offset = 8704;
    for (op, result) in replies {
        let payload = json!({"result":result}).to_string();
        let size = payload.len();
        writeln!(data, "(data (i32.const {offset}) {payload:?})").unwrap();
        writeln!(
            code,
            "local.get $op i32.const {op} i32.eq if
            i32.const 0 i32.const {offset} i32.const {size} memory.copy
            i32.const {size} return end"
        )
        .unwrap();
        offset += size;
    }
    format!(
        r#"(data (i32.const 8192) {prefix:?})
        (data (i32.const 8448) "}}}}")
        {data}
        (global $sent (mut i32) (i32.const 0))
        (func (export "run") (param $op i32) (param $len i32) (result i32)
            global.get $sent i32.eqz if
                i32.const 1 global.set $sent
                i32.const {n} i32.const 0 local.get $len memory.copy
                i32.const 0 i32.const 8192 i32.const {n} memory.copy
                local.get $len i32.const {n} i32.add i32.const 8448 i32.const 2 memory.copy
                local.get $len i32.const {overhead} i32.add return
            end
            {code}
            unreachable)"#,
        n = prefix.len(),
        overhead = prefix.len() + 2,
    )
}

async fn install_lookup(plugins: &PluginManager, endpoint: &str) -> Installed {
    let code = probe_wat(&[(
        10,
        json!({"text":ANSWER,"card":{
            "type":"quota","title":"本地展示","text":"仅供用户查阅","fields":{"count":42}
        }}),
    )]);
    let bytes = test_plugin_bundle(PLUGIN, "1.0.0", &code, |manifest| {
        manifest["api"] = json!("^2.8");
        manifest["actions"] = json!([]);
        manifest["permissions"] = json!({
            "required": ["network:probe"], "optional": ["tool:lookup", "network:unused", "ui:quota"]
        });
        manifest["ui"] = json!([{
            "id":"quota","slot":"agent.card","key":"quota","mode":"replace","label":"额度",
            "inline":{"kind":"source","path":"/fields/count","format":"badge"}
        }]);
        manifest["services"] = json!({
            "routes":[
                {"id":"probe","name":"测试回环","method":"POST","endpoint":endpoint},
                {"id":"unused","name":"未授权路由","method":"GET","endpoint":format!("{endpoint}/unused")}
            ],
            "tools":[{
                "id":TOOL, "name":"查额度", "description":"按名称查询额度", "op":10,
                "parameters":{"type":"object","properties":{"query":{"type":"string"}},
                    "required":["query"]}
            }]
        });
    });
    install(plugins, bytes, &["network:probe"]).await
}

async fn change(plugins: &PluginManager, item: &Installed, action: Change) -> Installed {
    let grants = match action {
        Change::Enable => vec![
            "network:probe".into(),
            "tool:lookup".into(),
            "ui:quota".into(),
        ],
        Change::Disable => vec![],
        _ => unreachable!(),
    };
    let updated = plugins
        .change(
            PLUGIN.into(),
            item.revision.clone(),
            action,
            grants,
            uuid::Uuid::new_v4().to_string(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_ne!(updated.revision, item.revision);
    updated
}

fn script(name: &str) -> Vec<ModelStep> {
    let step = |label, visible: bool, frames| {
        let name = name.to_owned();
        ModelStep {
            label,
            frames,
            error_status: None,
            abort_stream: false,
            check: Box::new(move |request| {
                let tools = request["tools"].as_array().ok_or("missing tools")?;
                let mut matches = tools
                    .iter()
                    .map(|t| &t["function"])
                    .filter(|t| t["name"] == name);
                let tool = matches.next();
                require(tool.is_some() == visible, "插件工具可见性错误")?;
                require(matches.next().is_none(), "同一插件工具注册了两次")?;
                if let Some(tool) = tool {
                    main_request_messages(request)?;
                    require(
                        tool["parameters"]["properties"]["query"]["type"] == "string",
                        "模型没有收到插件声明的参数",
                    )?;
                }
                Ok(())
            }),
        }
    };
    let mut steps: Vec<_> = HIDDEN
        .into_iter()
        .map(|label| step(label, false, text_frames(FINAL_TEXT)))
        .collect();
    for (id, decision) in CALLS {
        steps.push(step(
            id,
            true,
            tool_call_frames(id, name, &json!({"query":id})),
        ));
        if decision != Decision::StopDuringRequest {
            steps.push(step(id, true, text_frames(FINAL_TEXT)));
        }
    }
    steps
}

#[test]
fn scripted_production_loop_plugin_tools() {
    with_plugins(script(&plugin_tool_name(PLUGIN, TOOL)), exercise);
}

async fn exercise(app: &App, state: &AppState, plugins: &PluginManager, model: &ScriptedModel) {
    let name = plugin_tool_name(PLUGIN, TOOL);
    let db = &state.conversation_db;
    let manager = AgentManager::new(state.clone());

    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", socket.local_addr().unwrap());
    let (tx, mut requests) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            let (release, wait) = oneshot::channel::<()>();
            tx.send((body, release)).unwrap();
            async move {
                let _ = wait.await;
                Json(json!({"ok":true}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let mut item = install_lookup(plugins, &endpoint).await;
    let parent = db
        .create_conversation("scripted-connection", "parent")
        .unwrap();
    let mut task = parent_task_fixture("scripted-parent", &parent.id);
    task.extensions =
        crate::agent::extensions::TaskExtensions::load(app.handle(), &parent.id, true)
            .await
            .unwrap();
    state.agent_tasks.write().insert(task.id.clone(), task);
    for id in HIDDEN {
        let spec = match id {
            "plugin-sub" | "plugin-local-sub" => {
                let child = db
                    .create_sub_conversation("scripted-connection", id, &parent.id)
                    .unwrap();
                let mut spec = local_spec(id, &child.id, PROMPT, AgentMode::Agent);
                if id == "plugin-sub" {
                    spec.role = AgentRole::Sub {
                        parent_task_id: "scripted-parent".into(),
                    };
                    spec.session_id = CARD_SESSION.into();
                }
                spec
            }
            _ => {
                let chat = db.create_conversation("scripted-connection", id).unwrap();
                let mut spec = main_spec(id, &chat.id, PROMPT);
                if id == "plugin-notice" {
                    spec.prompt_origin = PromptOrigin::JobNotice;
                }
                spec.mode = if id == "plugin-plan" {
                    AgentMode::Plan
                } else {
                    AgentMode::Agent
                };
                spec
            }
        };
        let handle = manager.spawn(app.handle(), spec).await.unwrap();
        let result = timeout(DEADLINE, handle.join()).await.unwrap();
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(FINAL_TEXT), "{id}");
        if id == "plugin-ungranted" {
            item = change(plugins, &item, Change::Enable).await;
        }
    }

    let events = crate::record_test_events(app.handle());
    let (listener, mut approvals) = capture_approvals(app);
    for (id, decision) in CALLS {
        let chat = db.create_conversation("scripted-connection", id).unwrap();
        let mut spec = main_spec(id, &chat.id, PROMPT);
        spec.mode = AgentMode::Agent;
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        let approval = while_running(&mut task, &mut approvals, model, "插件审批").await;
        assert_eq!(approval["taskId"], id);
        assert_eq!(approval["kind"], "approval");
        assert_eq!(approval["approval"]["toolCallId"], id);
        assert_eq!(approval["approval"]["toolName"], name);
        assert_eq!(approval["approval"]["arguments"]["query"], id);
        let meta = &approval["approval"]["metadata"];
        assert_eq!(meta["kind"], "pluginApproval");
        assert_eq!(meta["pluginId"], PLUGIN);
        assert_eq!(meta["pluginVersion"], "1.0.0");
        assert_eq!(meta["toolId"], TOOL);
        assert_eq!(meta["toolName"], "查额度");
        assert_eq!(
            meta["routes"],
            json!([{"method":"POST","endpoint":endpoint,"useAccount":false}]),
            "审批应展示当前已授权的目的地"
        );
        assert!(requests.is_empty(), "批准前不应有路由调用");

        if decision == Decision::Deny {
            crate::commands::agent_lifecycle::agent_reject_operation(
                app.handle().clone(),
                app.state::<AppState>(),
                id.into(),
                id.into(),
                Some(REJECT.into()),
            )
            .await
            .unwrap();
        } else {
            if decision == Decision::ReenableBeforeApproval {
                let disabled = change(plugins, &item, Change::Disable).await;
                item = change(plugins, &disabled, Change::Enable).await;
            }
            approve(app, id).await;
        }

        let stream = format!("agent://stream/{id}");
        if matches!(decision, Decision::Allow | Decision::StopDuringRequest) {
            let (body, release) =
                while_running(&mut task, &mut requests, model, "插件路由请求").await;
            assert_eq!(body["input"]["arguments"], json!({"query":id}));
            if decision == Decision::StopDuringRequest {
                // 在服务尚未返回时就必须退出，迟到的回复不能继续送回模型。
                stop_task_cascade(app.handle(), state, id).await;
                assert!(timeout(DEADLINE, task).await.unwrap().is_none());
                let _ = release.send(());
                assert_eq!(state.agent_tasks.read()[id].status, AgentStatus::Cancelled);
                assert!(events_contain(&events.lock(), &stream, "cancelled"));
                assert!(!events_contain(&events.lock(), &stream, "done"));
                assert_eq!(
                    db.load_messages(&chat.id).unwrap()[0].turn_state.as_deref(),
                    Some("cancelled")
                );
                continue;
            }
            release.send(()).unwrap();
        }

        let result = timeout(DEADLINE, task).await.unwrap();
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(FINAL_TEXT), "{id}");
        assert!(events_contain(&events.lock(), &stream, "done"));
        assert!(requests.is_empty(), "重复调用、拒绝或过期审批不应触发路由");
        let rows = db.load_messages(&chat.id).unwrap();
        let row = rows.iter().find(|m| m.role == "tool").unwrap();
        let saved: Value = serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
        let history = model.requests();
        let feedback =
            tool_content(main_request_messages(history.last().unwrap()).unwrap(), id).unwrap();
        let success = decision == Decision::Allow;
        assert_eq!(saved["success"], success, "{id} {}", row.content);
        assert_eq!(row.content.contains(ANSWER), success);
        assert_eq!(feedback.contains(ANSWER), success);
        let card = &saved["metadata"]["card"];
        assert_eq!(card.is_object(), success);
        assert!(!row.content.contains("仅供用户查阅"));
        assert!(!history.last().unwrap().to_string().contains("仅供用户查阅"));
        if success {
            assert_eq!(card["pluginId"], PLUGIN);
            assert_eq!(card["toolName"], name);
            assert_eq!(card["fields"]["count"], 42);
            assert_eq!(card["text"], "仅供用户查阅");
            assert!(!card.to_string().contains(&item.revision));
            let fork = db.fork_conversation(&chat.id, None, "副本", false).unwrap();
            let copied = db.load_messages(&fork.conversation.id).unwrap();
            let copy = copied.iter().find(|m| m.role == "tool").unwrap();
            assert_eq!(copy.tool_calls_json, row.tool_calls_json);
        }
        assert!(
            events.lock().iter().any(|event| {
                let data = &event["data"];
                event["event"] == stream
                    && data["type"] == "toolResult"
                    && data["toolCallId"] == id
                    && data["success"] == success
                    && data["result"] == row.content
                    && data["metadata"]["card"] == *card
            }),
            "前端应收到与落库一致的插件工具结果"
        );
        if decision == Decision::Deny {
            assert_eq!(saved["blocked"], true);
            assert!(row.content.contains(REJECT) && feedback.contains(REJECT));
        }
    }
    app.unlisten(listener);
    server.abort();
}
