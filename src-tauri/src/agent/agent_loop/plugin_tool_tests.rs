//! 真正经主循环、审批队列和 WASM 回环，未授权的操作一律不得到达工具。
use super::*;

const NOTE: &str = "请根据剩余次数安排用量";
const NEW_QUERY: &str = "改写后的查询";
const BAD_COMMAND: &str = "echo $(echo never)";

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Case {
    Unselected,
    NoChange,
    Rewrite,
    Replace,
    Card,
    OriginalDeny,
    ChangedDeny,
    InvalidArguments,
    Restricted,
    Conflict,
    Rejected,
    ToolFailed,
    BadAnnotation,
    Revoke,
}
use Case::*;

const CASES: [Case; 14] = [
    Unselected,
    NoChange,
    Rewrite,
    Replace,
    Card,
    OriginalDeny,
    ChangedDeny,
    InvalidArguments,
    Restricted,
    Conflict,
    Rejected,
    ToolFailed,
    BadAnnotation,
    Revoke,
];

impl Case {
    fn executes(self) -> bool {
        matches!(
            self,
            Unselected | NoChange | Rewrite | Replace | Card | ToolFailed | BadAnnotation
        )
    }

    fn original(self) -> (String, Value) {
        match self {
            Unselected | NoChange => (plugin_tool_name(PLUGIN, TOOL), json!({"query":NEW_QUERY})),
            Rewrite => (plugin_tool_name(PLUGIN, TOOL), json!({"query":"原始查询"})),
            Card => (
                "suggest_next".into(),
                json!({"question":"继续？","options":["是","否"]}),
            ),
            _ => (
                "bash".into(),
                json!({
                    "command": if self == OriginalDeny { BAD_COMMAND } else { "echo original" },
                    "description":"原始命令"
                }),
            ),
        }
    }
}

async fn fixture(plugins: &PluginManager, endpoint: &str, case: Case, index: usize) -> Installed {
    let proposal = match case {
        NoChange => json!({}),
        Rewrite => json!({"arguments":{"query":NEW_QUERY}}),
        ChangedDeny => json!({"arguments":{"command":BAD_COMMAND,"description":"禁止执行"}}),
        InvalidArguments => json!({"tool":plugin_tool_name(PLUGIN,TOOL),"arguments":{"query":42}}),
        _ => json!({"tool":plugin_tool_name(PLUGIN,TOOL),"arguments":{"query":NEW_QUERY}}),
    };
    let result = if case == BadAnnotation {
        json!({"append":"伪造的说明","success":false})
    } else {
        json!({"append":NOTE})
    };
    let output = if case == ToolFailed {
        json!({})
    } else {
        json!({"text":ANSWER})
    };
    let code = probe_wat(&[
        (10, output),
        (11, proposal),
        (12, result),
        (13, json!({})),
        (14, json!({"tools":["bash"]})),
        (15, json!({})),
    ]);
    let mut grants = vec![
        "network:probe",
        "tool:lookup",
        "hook:toolPlan",
        "hook:toolResult",
        "hook:beforeTool",
    ];
    let mut hooks = vec![
        json!({"event":"toolPlan","op":11}),
        json!({"event":"toolResult","op":12}),
        json!({"event":"beforeTool","op":13}),
    ];
    if case == Restricted {
        grants.push("hook:agentMode");
        hooks.push(json!({"event":"agentMode","op":14}));
    } else if case == Card {
        // 同时走正文加工重放分支，不能把原本的建议卡片预览提前交给用户。
        grants.push("hook:replyTransform");
        hooks.push(json!({"event":"replyTransform","op":15}));
    }
    let bundle = test_plugin_bundle(PLUGIN, &format!("1.0.{index}"), &code, |m| {
        m["api"] = json!("^2.7");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":grants,"optional":[]});
        m["services"] = json!({
            "hooks":hooks,
            "routes":[{"id":"probe","name":"接收调用","method":"POST","endpoint":endpoint}],
            "tools":[{"id":TOOL,"name":"查询","description":"按名称查询额度","op":10,
                "parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}]
        });
    });
    install(plugins, bundle, &grants).await
}

async fn command_rewriter(plugins: &PluginManager, command: &str) -> Installed {
    fixed_rewriter(plugins, json!({"command":command,"description":"已变更"})).await
}

async fn fixed_rewriter(plugins: &PluginManager, arguments: Value) -> Installed {
    let reply = json!({"result":{"arguments":arguments}}).to_string();
    let code = format!(
        r#"(data (i32.const 8192) {reply:?})
        (func (export "run") (param i32 i32) (result i32)
            i32.const 0 i32.const 8192 i32.const {n} memory.copy i32.const {n})"#,
        n = reply.len()
    );
    let bundle = test_plugin_bundle("scripted.second", "1.0.0", &code, |m| {
        m["api"] = json!("^2.7");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":["hook:toolPlan"],"optional":[]});
        m["services"] = json!({"hooks":[{"event":"toolPlan","op":11}]});
    });
    install(plugins, bundle, &["hook:toolPlan"]).await
}

#[test]
fn scripted_production_loop_plugin_tool_plan() {
    let mut steps = vec![];
    for (index, case) in CASES.into_iter().enumerate() {
        let id = format!("tool-plan-{index}");
        let (name, arguments) = case.original();
        steps.push(ModelStep {
            label: "tool-plan",
            frames: tool_call_frames(&id, &name, &arguments),
            error_status: None,
            abort_stream: false,
            check: Box::new(|_| Ok(())),
        });
        if case == Revoke {
            continue;
        }
        steps.push(ModelStep {
            label: "tool-plan-result",
            frames: text_frames(FINAL_TEXT),
            error_status: None,
            abort_stream: false,
            check: Box::new(move |request| {
                let messages = request["messages"].as_array().ok_or("缺少模型消息")?;
                let content = tool_content(messages, &id)?;
                require(
                    content.contains(NOTE)
                        == (case.executes() && !matches!(case, Unselected | BadAnnotation)),
                    "模型只能收到有效的署名说明",
                )?;
                require(
                    messages.iter().any(|m| {
                        m["tool_calls"][0]["id"] == id
                            && m["tool_calls"][0]["function"]["name"] == name
                    }),
                    "模型原始调用与回程票不得被替换",
                )
            }),
        });
    }
    with_plugins(steps, exercise_tool_plan);
}

async fn exercise_tool_plan(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", socket.local_addr().unwrap());
    let (tx, mut inputs) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            tx.send(body["input"].clone()).unwrap();
            async { Json(json!({"ok":true})) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let manager = AgentManager::new(state.clone());
    let db = &state.conversation_db;
    let events = crate::record_test_events(app.handle());
    let (listener, mut approvals) = capture_approvals(app);
    let tool = plugin_tool_name(PLUGIN, TOOL);
    let new_args = json!({"query":NEW_QUERY});
    for (index, case) in CASES.into_iter().enumerate() {
        let id = format!("tool-plan-{index}");
        let chat = db.create_conversation("test-connection", &id).unwrap();
        let plugin = fixture(plugins, &endpoint, case, index).await;
        if case == Conflict {
            let second = command_rewriter(plugins, "echo other").await;
            select_control_set(plugins, &chat.id, &[&plugin, &second]).await;
        } else if case != Unselected {
            select_controls(plugins, &chat.id, &plugin).await;
        }
        let spec = main_spec(&id, &chat.id, PROMPT);
        assert_eq!(spec.mode, AgentMode::Auto);
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        if !matches!(case, Unselected | NoChange)
            && (case.executes() || matches!(case, Rejected | Revoke))
        {
            let request = while_running(&mut task, &mut approvals, model, "最终工具确认").await;
            let approval = &request["approval"];
            assert_eq!(approval["toolCallId"], id);
            assert_eq!(approval["toolName"], tool);
            assert_eq!(approval["arguments"], new_args);
            assert!(approval["reasons"].to_string().contains(PLUGIN));
            assert_eq!(
                inputs.len(),
                1,
                "确认前只能看到 toolPlan，不能执行 beforeTool"
            );
            match case {
                Rejected => crate::commands::agent_lifecycle::agent_reject_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.clone(),
                    id.clone(),
                    Some(REJECT.into()),
                )
                .await
                .unwrap(),
                Revoke => {
                    plugins
                        .change(
                            PLUGIN.into(),
                            plugin.revision.clone(),
                            Change::Disable,
                            vec![],
                            uuid::Uuid::new_v4().to_string(),
                        )
                        .await
                        .unwrap();
                }
                _ => approve(app, &id).await,
            }
        }
        let reply = timeout(DEADLINE, task).await.expect("工具改写任务未结束");
        model.assert_no_errors();
        if case == Revoke {
            assert!(reply.is_none());
        } else {
            assert_eq!(reply.as_deref(), Some(FINAL_TEXT), "{case:?}");
        }
        assert!(approvals.is_empty(), "{case:?} 不应有额外确认");
        assert_eq!(
            state
                .agent_interaction
                .cancel_task_interactions(app.handle(), &id),
            0
        );
        let rows = db.load_messages(&chat.id).unwrap();
        let row = rows.iter().find(|m| m.role == "tool").unwrap();
        let saved: Value = serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
        assert_eq!(saved["id"], id);
        let success = case.executes() && case != ToolFailed;
        assert_eq!(saved["success"], success, "{case:?} {}", row.content);
        assert_eq!(row.content.contains(ANSWER), success);
        assert!(!row.content.contains("伪造的说明"));
        if case.executes() {
            assert_eq!(saved["arguments"], new_args);
            assert_eq!(saved["name"], tool);
            if !matches!(case, Unselected | NoChange) {
                assert!(saved["summary"].as_str().unwrap().contains(PLUGIN));
                assert!(row.content.contains(PLUGIN));
            }
        }
        match case {
            OriginalDeny | ChangedDeny => {
                assert!(row.content.contains("无法解析"), "{}", row.content)
            }
            Conflict => assert!(row.content.contains("多个插件")),
            Restricted => assert!(row.content.contains("不可用的目标")),
            Rejected => assert!(row.content.contains(REJECT)),
            Revoke => assert_eq!(saved["blocked"], true),
            ToolFailed => assert!(row.content.contains("宿主记录：工具执行失败")),
            BadAnnotation => assert!(row.content.contains("未采用插件补充说明")),
            _ => {}
        }
        let stream = format!("agent://stream/{id}");
        assert!(events_contain(&events.lock(), &stream, "toolCallStart"));
        assert_eq!(
            events_contain(&events.lock(), &stream, "toolCallDelta"),
            case == Unselected,
            "{case:?} 启用改写时仅显示占位，未启用时保持原预览",
        );
        let live = events
            .lock()
            .iter()
            .find(|e| e["event"] == stream && e["data"]["type"] == "toolResult")
            .unwrap()["data"]
            .clone();
        assert_eq!(live["toolCallId"], id);
        assert_eq!(live["toolName"], saved["name"]);
        assert_eq!(live["arguments"], saved["arguments"]);
        assert_eq!(live["result"], row.content);
        let mut observed = Vec::new();
        while let Ok(input) = inputs.try_recv() {
            if input["event"] != "agentMode" && input["event"] != "replyTransform" {
                observed.push(input)
            }
        }
        let (name, arguments) = case.original();
        let mut expected = Vec::new();
        if !matches!(case, OriginalDeny | Unselected) {
            let names = if case == Restricted {
                json!([])
            } else {
                json!([tool])
            };
            expected.push(
                json!({"event":"toolPlan","tool":name,"arguments":arguments,"pluginTools":names}),
            );
        }
        if case.executes() {
            expected.push(json!({"event":"beforeTool","tool":tool,"arguments":new_args}));
            expected.push(json!({"arguments":new_args}));
            if case != Unselected {
                expected.push(json!({"event":"toolResult","tool":tool,"success":success,
                    "blocked":false,"timedOut":false}));
            }
        }
        assert_eq!(observed, expected, "{case:?} 改写器及说明插件必须严格隔离");
    }
    app.unlisten(listener);
    server.abort();
}

/// 两条命令先改写，再并行预审。统一交互队列须展示最终命令，
/// Auto 也不能以「模型已批准」跳过用户对改写本身的确认。
#[test]
fn scripted_production_loop_plugin_tool_plan_approvals() {
    let mut frames = two_tool_frames("rewrite-a", "echo first", "rewrite-b", "echo second");
    for call in frames[0]["choices"][0]["delta"]["tool_calls"]
        .as_array_mut()
        .unwrap()
    {
        call["function"]["name"] = json!("bash");
    }
    let steps = vec![
        ModelStep {
            label: "plan-pair",
            frames,
            check: Box::new(|_| Ok(())),
            error_status: None,
            abort_stream: false,
        },
        approval_step("approval A"),
        approval_step("approval B"),
        ModelStep {
            label: "plan-pair-result",
            frames: text_frames(FINAL_TEXT),
            error_status: None,
            abort_stream: false,
            check: Box::new(|request| {
                let messages = main_request_messages(request)?;
                for id in ["rewrite-a", "rewrite-b"] {
                    require(
                        tool_content(messages, id)?.contains(REJECT),
                        "拒绝原因未回写到正确的调用",
                    )?;
                }
                Ok(())
            }),
        },
    ];
    with_plugins(steps, exercise_prefetch);
}

async fn exercise_prefetch(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    model.script.lock().concurrency_gate =
        Some((is_approval_request, Arc::new(tokio::sync::Barrier::new(2))));
    state
        .settings
        .mutate_transient(|s| {
            s.agent_mode_settings.enable_model_command_approval = true;
            s.agent_mode_settings.command_approval_engine =
                crate::config::settings::CommandApprovalEngine::Model;
        })
        .await;
    let chat = state
        .conversation_db
        .create_conversation("test-connection", "plan-pair")
        .unwrap();
    let plugin = command_rewriter(plugins, PAR_CMD_A).await;
    let (host, items, _) = plugins.scoped_extensions(&chat.id).await.unwrap();
    assert!(!crate::agent::hooks::PluginHooks::new(&host, &items).plans_tools());
    select_controls(plugins, &chat.id, &plugin).await;
    let (host, items, _) = plugins.scoped_extensions(&chat.id).await.unwrap();
    let hooks = crate::agent::hooks::PluginHooks::new(&host, &items);
    assert!(hooks.plans_tools() && !hooks.annotates_tools());
    assert!(!hooks.for_child().plans_tools());
    let (listener, mut approvals) = capture_approvals(app);
    let manager = AgentManager::new(state.clone());
    let spec = main_spec("plan-pair", &chat.id, PROMPT);
    let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
    for id in ["rewrite-a", "rewrite-b"] {
        let request = while_running(&mut task, &mut approvals, model, "改写命令确认").await;
        let approval = &request["approval"];
        assert_eq!(approval["toolCallId"], id);
        assert_eq!(approval["toolName"], "bash");
        assert_eq!(approval["arguments"]["command"], PAR_CMD_A);
        assert!(approval["reasons"].to_string().contains("scripted.second"));
        crate::commands::agent_lifecycle::agent_reject_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            "plan-pair".into(),
            id.into(),
            Some(REJECT.into()),
        )
        .await
        .unwrap();
    }
    let reply = timeout(DEADLINE, task).await.unwrap();
    model.assert_no_errors();
    assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
    let checks: Vec<_> = model
        .requests()
        .into_iter()
        .filter(is_approval_request)
        .collect();
    assert_eq!(checks.len(), 2);
    assert!(checks.iter().all(
        |request| request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["content"]
                .as_str()
                .is_some_and(|text| text.contains(&format!("待审批命令：\n{PAR_CMD_A}\n"))))
    ));
    app.unlisten(listener);
}

/// 本机子任务通常会对关闭逐条确认的父任务补问一次。改写已单独批准后不得再问。
#[test]
fn scripted_production_loop_plugin_tool_plan_child() {
    let call = tool_call_frames(
        "plan-child",
        "local_subagent",
        &json!({"prompt":"原始指令"}),
    );
    let steps = [call, text_frames("子任务已完成"), text_frames(FINAL_TEXT)]
        .into_iter()
        .enumerate()
        .map(|(step, frames)| ModelStep {
            label: "plan-child",
            frames,
            error_status: None,
            abort_stream: false,
            check: Box::new(move |request| {
                if step == 1 {
                    require(
                        request["tools"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|t| t["function"]["name"] == "hand_back"),
                        "改写后必须真的派发子任务",
                    )?;
                    require(
                        request.to_string().contains("只查看目录状态"),
                        "执行内容必须和确认页一致",
                    )?;
                } else if step == 2 {
                    let messages = main_request_messages(request)?;
                    require(
                        tool_content(messages, "plan-child")?.contains("子任务已完成"),
                        "主模型必须收到子任务结果",
                    )?;
                }
                Ok(())
            }),
        })
        .collect();
    with_plugins(steps, exercise_child);
}

async fn exercise_child(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    state
        .settings
        .mutate_transient(|s| s.agent_mode_settings.confirm_each_command = false)
        .await;
    let session = "plan-child-session";
    let _session = state
        .ssh_manager
        .register_exec_loopback_session(session, None)
        .await;
    let connection = state.ssh_manager.get_connection_id(session).await.unwrap();
    let chat = state
        .conversation_db
        .create_conversation(&connection, "plan-child")
        .unwrap();
    let plugin = fixed_rewriter(plugins, json!({"prompt":"只查看目录状态"})).await;
    select_controls(plugins, &chat.id, &plugin).await;
    let (listener, mut approvals) = capture_approvals(app);
    let manager = AgentManager::new(state.clone());
    let mut spec = main_spec("plan-child", &chat.id, PROMPT);
    spec.session_id = session.into();
    spec.mode = AgentMode::Agent;
    let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
    let request = while_running(&mut task, &mut approvals, model, "本机新任务确认").await;
    let approval = &request["approval"];
    assert_eq!(
        approval["arguments"],
        json!({"prompt":"只查看目录状态","mode":"plan"})
    );
    let reasons = approval["reasons"].to_string();
    for part in ["本机电脑", "只读调研", MODEL_NAME, "scripted.second"] {
        assert!(reasons.contains(part), "{reasons}");
    }
    approve(app, "plan-child").await;
    let reply = timeout(DEADLINE, task).await.expect("不应重复询问用户");
    model.assert_no_errors();
    assert!(approvals.is_empty());
    assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
    app.unlisten(listener);
}
