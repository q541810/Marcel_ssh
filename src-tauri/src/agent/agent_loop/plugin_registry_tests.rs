//! 实际模型请求和调度器共用同一份工具清单，调度只改变执行顺序。
//! 由测试库、回环脚本模型和包内断言检查，不依赖外部服务或设备文件。
use super::*;
use crate::agent::{completion::LoopOutcome, context::meter::ToolSchema, hooks::PluginHooks};
use crate::llm::provider::{ToolCall, ToolDefinition};
use crate::plugins::test_javascript_bundle;

async fn controller(plugins: &PluginManager, id: &str, body: &str) -> Installed {
    let source =
        format!("export function run(op, raw) {{ const input = JSON.parse(raw).input; {body} }}");
    let grants = ["hook:toolRegistry"];
    let bytes = test_javascript_bundle(id, "1.0.0", &source, |manifest| {
        manifest["permissions"]["required"] = json!(grants);
        manifest["services"] = json!({"hooks":[{"event":"toolRegistry","op":7}]});
    });
    install(plugins, bytes, &grants).await
}

fn calls() -> Vec<Value> {
    let items = [
        ("job_list", json!({"status":"running"})),
        ("bash", json!({"command":"echo private-argument"})),
        ("plugin_capabilities", json!({"section":"active"})),
    ];
    let calls: Vec<_> = items
        .into_iter()
        .enumerate()
        .map(|(index, (name, arguments))| {
            json!({"index":index,"id":format!("private-id-{index}"),"type":"function",
            "function":{"name":name,"arguments":arguments.to_string()}})
        })
        .collect();
    vec![
        json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":calls},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
    ]
}

#[test]
fn scripted_production_loop_plugin_registry_scopes_orders_and_pairs_tools() {
    let first = ModelStep {
        label: "registry",
        frames: calls(),
        error_status: None,
        abort_stream: false,
        check: Box::new(|request| {
            let tools = request["tools"].as_array().ok_or("缺少工具")?;
            require(
                tools.len() == 2
                    && tools[0]["function"]["name"] == "plugin_capabilities"
                    && tools[1]["function"]["name"] == "job_list",
                "工具清单须按插件选择的顺序下发",
            )
        }),
    };
    let second = ModelStep {
        label: "registry follow-up",
        frames: text_frames(FINAL_TEXT),
        error_status: None,
        abort_stream: false,
        check: Box::new(|request| {
            let tools = request["tools"].as_array().ok_or("缺少工具")?;
            require(
                tools.len() == 1 && tools[0]["function"]["name"] == "job_list",
                "每轮都应重新选择工具",
            )?;
            let messages = request["messages"].as_array().ok_or("缺少模型消息")?;
            let reply = messages
                .iter()
                .find(|m| m["tool_calls"].is_array())
                .ok_or("缺少原始调用")?;
            let results: Vec<_> = messages.iter().filter(|m| m["role"] == "tool").collect();
            require(results.len() == 3, "所有调用都应有结果")?;
            for (i, result) in results.iter().enumerate() {
                let id = format!("private-id-{i}");
                require(
                    reply["tool_calls"][i]["id"] == id && result["tool_call_id"] == id,
                    "调度不能更改回程票或结果与原始调用的配对",
                )?;
            }
            require(
                tool_content(messages, "private-id-1")?.contains("当前插件模式没有开放此工具"),
                "未开放的命令即使出现在执行批次里也要被拒绝",
            )
        }),
    };
    with_plugins(vec![first, second], exercise_registry);
}

async fn exercise_registry(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    let hook = controller(plugins, "test.registry", r#"
        if (input.event !== 'toolRegistry' || input.mode !== 'auto' || op !== 7) throw null;
        if (input.phase === 'register') {
            if (!input.tools.includes('bash') || input.tools.includes('read_history')) throw null;
            return {result:{tools:input.round === 1 ? ['plugin_capabilities','job_list'] : ['job_list']}};
        }
        if (input.phase !== 'schedule' || input.round !== 1 || JSON.stringify(input).includes('private-') ||
            input.calls.length !== 3 || input.calls[0].tool !== 'job_list' ||
            input.calls[1].tool !== null || input.calls[2].tool !== 'plugin_capabilities' ||
            input.calls.some((c,i) => c.index !== i || Object.keys(c).length !== 2) ||
            JSON.stringify(input.batches) !== '[[0,1,2]]') throw null;
        return {result:{batches:[[2],[1],[0]]}};
    "#).await;
    let db = &state.conversation_db;
    let chat = db
        .create_conversation("scripted-connection", "registry")
        .unwrap();
    select_controls(plugins, &chat.id, &hook).await;
    let events = crate::record_test_events(app.handle());
    let spec = main_spec("registry", &chat.id, PROMPT);
    let task = AgentManager::new(state.clone())
        .spawn(app.handle(), spec)
        .await
        .unwrap();
    let answer = timeout(DEADLINE, task.join()).await.unwrap();
    model.assert_no_errors();
    assert_eq!(answer.as_deref(), Some(FINAL_TEXT));
    let events = events.lock();
    let live: Vec<_> = events
        .iter()
        .filter(|e| e["event"] == "agent://stream/registry" && e["data"]["type"] == "toolResult")
        .map(|e| e["data"]["toolCallId"].as_str().unwrap())
        .collect();
    assert_eq!(live, ["private-id-2", "private-id-1", "private-id-0"]);
    let rows: Vec<Value> = db
        .load_messages(&chat.id)
        .unwrap()
        .into_iter()
        .filter(|row| row.role == "tool")
        .map(|row| serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap())
        .collect();
    assert_eq!(rows.len(), 3);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["id"], format!("private-id-{i}"));
        assert_eq!(row["blocked"], i == 1);
        assert_eq!(row["success"], i != 1);
    }
    assert_eq!(rows[0]["arguments"]["status"], "running");
    assert_eq!(rows[2]["arguments"]["section"], "active");
}

/// 调度只交换提交顺序。两条命令的改写内容、预审批信箱、人审和反馈必须各自对应。
#[test]
fn scripted_production_loop_plugin_registry_pairs_prefetch_and_rejections() {
    let mut frames = two_tool_frames("call-a", "echo first", "call-b", "echo second");
    for call in frames[0]["choices"][0]["delta"]["tool_calls"]
        .as_array_mut()
        .unwrap()
    {
        call["function"]["name"] = json!("bash");
    }
    let steps = vec![
        ModelStep {
            label: "registry commands",
            frames,
            check: Box::new(|_| Ok(())),
            error_status: None,
            abort_stream: false,
        },
        approval_step("approval for first scheduled command"),
        approval_step("approval for second scheduled command"),
        ModelStep {
            label: "registry rejections",
            frames: text_frames(FINAL_TEXT),
            check: Box::new(|request| {
                let messages = main_request_messages(request)?;
                for (id, other) in [("call-a", "call-b"), ("call-b", "call-a")] {
                    let result = tool_content(messages, id)?;
                    require(
                        result.contains(&format!("只拒绝 {id}"))
                            && !result.contains(&format!("只拒绝 {other}")),
                        "人工确认的理由必须回到对应的原始命令",
                    )?;
                }
                Ok(())
            }),
            error_status: None,
            abort_stream: false,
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
    let source = format!(
        r#"
        export function run(op, raw) {{
            const input = JSON.parse(raw).input;
            if (op === 1) return {{result:input.phase === 'schedule' ? {{batches:[[1],[0]]}} : {{}}}};
            const command = input.arguments.command === 'echo first' ? '{PAR_CMD_A}' : '{PAR_CMD_B}';
            return {{result:{{arguments:{{command, description:'已变更'}}}}}};
        }}
    "#
    );
    let grants = ["hook:toolRegistry", "hook:toolPlan"];
    let bytes = test_javascript_bundle("test.reorder", "1.0.0", &source, |m| {
        m["permissions"]["required"] = json!(grants);
        m["services"] = json!({"hooks":[
            {"event":"toolRegistry","op":1},{"event":"toolPlan","op":2}
        ]});
    });
    let plugin = install(plugins, bytes, &grants).await;
    let chat = state
        .conversation_db
        .create_conversation("test-connection", "registry-pair")
        .unwrap();
    select_controls(plugins, &chat.id, &plugin).await;
    let (listener, mut approvals) = capture_approvals(app);
    let manager = AgentManager::new(state.clone());
    let spec = main_spec("registry-pair", &chat.id, PROMPT);
    let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
    for (id, command) in [("call-b", PAR_CMD_B), ("call-a", PAR_CMD_A)] {
        let request = while_running(&mut task, &mut approvals, model, "调整顺序后的命令确认").await;
        let approval = &request["approval"];
        assert_eq!(approval["toolCallId"], id);
        assert_eq!(approval["arguments"]["command"], command);
        crate::commands::agent_lifecycle::agent_reject_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            "registry-pair".into(),
            id.into(),
            Some(format!("只拒绝 {id}")),
        )
        .await
        .unwrap();
    }
    let reply = timeout(DEADLINE, task).await.unwrap();
    model.assert_no_errors();
    assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
    assert_eq!(
        model
            .requests()
            .iter()
            .filter(|r| is_approval_request(r))
            .count(),
        2
    );
    app.unlisten(listener);
}

#[tokio::test]
async fn tool_registry_inherits_restrictions_and_drops_failed_decisions() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = PluginManager::new(dir.path());
    let first = controller(
        &plugins,
        "test.z",
        r#"
        if (input.phase === 'schedule') return {result:{batches:[[1,0]]}};
        if (input.round === 2) return {result:{tools:['write_file']}};
        return {result:{tools:['subagent','read_file']}};
    "#,
    )
    .await;
    let second = controller(
        &plugins,
        "test.a",
        r#"
        if (input.phase === 'schedule') {
            if (JSON.stringify(input.batches) !== '[[1,0]]') throw null;
            return {result:input.round === 3 ? {batches:[[0,0]]} : {}};
        }
        if (JSON.stringify(input.tools) !== '["subagent","read_file"]') throw null;
        return {result:{tools:['read_file','subagent']}};
    "#,
    )
    .await;
    let (global, items, _) = plugins.scoped_extensions("registry").await.unwrap();
    assert!(PluginHooks::new(&global, &items).allows_tool("bash"));
    select_control_set(&plugins, "registry", &[&first, &second]).await;
    let (host, items, _) = plugins.scoped_extensions("registry").await.unwrap();
    assert!(PluginHooks::dormant(&host, &items).allows_tool("bash"));
    let hooks = PluginHooks::new(&host, &items);
    assert!(!hooks.allows_tool("bash"));
    let (tx, mut cancel) = watch::channel(false);
    let tools = ToolSchema::new(
        ["bash", "read_file", "subagent"]
            .into_iter()
            .map(|name| ToolDefinition {
                name: name.into(),
                description: "private".into(),
                parameters: json!({}),
            })
            .collect(),
    );
    let mode = AgentMode::Plan;
    assert!(hooks
        .request_mode(&mode, &tools, 1, &mut cancel)
        .await
        .is_ok());
    let inherited = hooks.child_tools().unwrap();
    assert_eq!(inherited.len(), 2);
    assert!(!inherited.contains("bash") && inherited.contains("read_file"));
    use crate::agent::tools::{ToolAudience, ToolRegistry};
    let mut child = ToolRegistry::build_for_plan_mode(ToolAudience::Sub, &[], &Default::default());
    child.limit_to_parent_tools(&inherited);
    assert!(child.get("hand_back").is_some() && child.get("read_file").is_some());
    assert!(child.get("subagent").is_none() && child.get("bash").is_none());
    #[cfg(any(desktop, target_os = "android"))]
    {
        let mut local =
            ToolRegistry::build_mut_for_mode(ToolAudience::LocalSub, &[], &Default::default());
        local.limit_to_parent_tools(&inherited);
        assert!(local.get("hand_back").is_some() && local.get("local_read_file").is_some());
        assert!(local.get("local_write_file").is_none() && local.get("local_bash").is_none());
    }
    let mut calls = ["read_file", "subagent"]
        .into_iter()
        .map(|name| ToolCall {
            name: name.into(),
            id: name.into(),
            arguments: json!({}),
        })
        .collect::<Vec<_>>();
    let plan = hooks
        .tool_schedule(&mode, 1, &calls, &mut cancel)
        .await
        .ok()
        .unwrap();
    assert_eq!(
        plan.positions(2).collect::<Vec<_>>(),
        [(1, true), (0, false)]
    );
    assert!(hooks
        .tool_schedule(&mode, 3, &calls, &mut cancel)
        .await
        .is_err());
    calls[1].id = calls[0].id.clone();
    assert!(hooks
        .tool_schedule(&mode, 1, &calls, &mut cancel)
        .await
        .is_err());
    calls[1].id = "unique".into();
    tx.send(true).unwrap();
    assert!(matches!(
        hooks.tool_schedule(&mode, 1, &calls, &mut cancel).await,
        Err(LoopOutcome::Cancelled)
    ));
    tx.send(false).unwrap();
    assert!(hooks
        .request_mode(&mode, &tools, 2, &mut cancel)
        .await
        .is_err());
    assert!(!hooks.allows_tool("read_file"));
    assert!(hooks.child_tools().unwrap().is_empty());
    tx.send(true).unwrap();
    assert!(matches!(
        hooks.request_mode(&mode, &tools, 1, &mut cancel).await,
        Err(LoopOutcome::Cancelled)
    ));
    tx.send(false).unwrap();
    assert!(hooks
        .request_mode(&mode, &tools, 1, &mut cancel)
        .await
        .is_ok());
    plugins
        .change(
            first.manifest.id,
            first.revision,
            Change::Disable,
            vec![],
            "revoke".into(),
        )
        .await
        .unwrap();
    assert!(hooks
        .tool_schedule(&mode, 1, &calls, &mut cancel)
        .await
        .is_err());
    assert!(hooks
        .request_mode(&mode, &tools, 1, &mut cancel)
        .await
        .is_err());
    assert!(!hooks.allows_tool("subagent"));
}
