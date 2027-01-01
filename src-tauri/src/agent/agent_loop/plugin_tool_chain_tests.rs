//! 临时插件库、脚本模型和真实审批队列。文件搜索仅用合成的 grep 行，不连接设备。
use super::*;
use crate::agent::hooks::PluginHooks;
use crate::agent::tools::{ToolContext, ToolRegistry};
use crate::llm::provider::ToolCall;
use crate::plugins::test_javascript_bundle;

async fn processor(
    plugins: &PluginManager,
    id: &str,
    tool: &str,
    legacy: bool,
    body: &str,
) -> Installed {
    let mut grants = vec!["hook:toolChain"];
    if legacy {
        grants.extend(["hook:toolPlan", "hook:toolOutput"]);
    }
    let source =
        format!("export function run(op, raw) {{ const input = JSON.parse(raw).input; {body} }}");
    let bundle = test_javascript_bundle(id, "1.0.0", &source, |m| {
        m["api"] = json!("^2.11");
        m["permissions"]["required"] = json!(grants);
        m["services"] = json!({
            "hooks":[{"event":"toolChain","op":7}],
            "chainTools":[tool],
        });
        if legacy {
            m["services"]["hooks"].as_array_mut().unwrap().extend([
                json!({"event":"toolPlan","op":8}),
                json!({"event":"toolOutput","op":9}),
            ]);
            m["services"]["outputTools"] = json!([tool]);
        }
    });
    install(plugins, bundle, &grants).await
}

async fn confirm_search(
    app: &App,
    approvals: &mut mpsc::UnboundedReceiver<Value>,
    task: &str,
    phase: &str,
    allow: bool,
) {
    let event = timeout(DEADLINE, approvals.recv()).await.unwrap().unwrap();
    let approval = &event["approval"];
    let metadata = &approval["metadata"];
    assert_eq!(approval["toolName"], "plugin__workflow");
    assert_eq!(metadata["kind"], "workflowApproval");
    assert_eq!(metadata["action"], "toolChain");
    assert_eq!(metadata["pluginId"], "z.search");
    assert_eq!(metadata["auto"], true);
    assert_eq!(metadata["recipients"][0]["pluginId"], "z.search");
    assert_eq!(metadata["recipients"][1]["pluginId"], "a.sort");
    assert_eq!(metadata["recipients"][1]["toolId"], "toolChain");
    let args = &approval["arguments"];
    assert_eq!(args["plugins"], json!(["z.search", "a.sort"]));
    assert_eq!(args["phase"], phase);
    assert_eq!(args["name"], "search_files");
    assert!(!args.to_string().contains("private"));
    if phase == "before" {
        let shared: Value = serde_json::from_str(args["argumentsJson"].as_str().unwrap()).unwrap();
        assert_eq!(shared, json!({"pattern":"hello"}));
        assert!(args.get("text").is_none());
    } else {
        let shared: Value = serde_json::from_str(args["text"].as_str().unwrap()).unwrap();
        assert_eq!(shared["matches"], 3);
        assert_eq!(
            shared["rows"][0],
            json!({"index":0,"file":0,"line":12,"extension":"rs"})
        );
        assert_eq!(shared["rows"][1]["file"], 1);
        assert_eq!(shared["rows"][2]["file"], 0);
        assert!(args.get("argumentsJson").is_none());
    }
    let call = approval["toolCallId"].as_str().unwrap().to_string();
    if allow {
        crate::commands::agent_lifecycle::agent_approve_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            task.into(),
            call,
        )
        .await
        .unwrap();
    } else {
        crate::commands::agent_lifecycle::agent_reject_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            task.into(),
            call,
            None,
        )
        .await
        .unwrap();
    }
}

#[test]
fn plugin_tool_chain_search_approves_only_public_rows_and_orders_model_copy() {
    with_plugins(vec![], async |app, state, plugins, _| {
        let first = processor(
            plugins,
            "z.search",
            "search_files",
            false,
            r#"
            if (JSON.stringify(input).includes('private')) throw null;
            if (input.phase === 'before' && input.arguments.pattern === 'hello')
                return {result:{arguments:{pattern:'first'}}};
            if (input.phase === 'after' && JSON.parse(input.text).rows.length === 3)
                return {result:{text:JSON.stringify({order:[0,2]})}};
            throw null;
        "#,
        )
        .await;
        let last = processor(
            plugins,
            "a.sort",
            "search_files",
            false,
            r#"
            if (JSON.stringify(input).includes('private')) throw null;
            if (input.phase === 'before' && input.arguments.pattern === 'first')
                return {result:{arguments:{pattern:'second',max_matches:3}}};
            if (input.phase === 'after') {
                const rows = JSON.parse(input.text).rows;
                if (rows.length === 2 && rows[0].index === 0 && rows[1].index === 2)
                    return {result:{text:JSON.stringify({order:[2,0]})}};
            }
            throw null;
        "#,
        )
        .await;
        let id = "search-process";
        let chat = state
            .conversation_db
            .create_conversation("test-connection", id)
            .unwrap();
        let mut task = parent_task_fixture(id, &chat.id);
        task.mode = AgentMode::Auto;
        task.session_id = CARD_SESSION.into();
        state.agent_tasks.write().insert(id.into(), task);
        select_control_set(plugins, &chat.id, &[&first, &last]).await;
        let (host, items, _) = plugins.scoped_extensions(&chat.id).await.unwrap();
        let hooks = PluginHooks::new(&host, &items);
        let registry = ToolRegistry::with_builtins();
        let search = registry.get("search_files").unwrap();
        let ctx = ToolContext::new(
            state.ssh_manager.clone(),
            CARD_SESSION,
            &chat.id,
            app.handle().clone(),
        )
        .with_task_id(id);
        let original = ToolCall {
            id: "private-call".into(),
            name: "search_files".into(),
            arguments: json!({"pattern":"hello","directory":"/private-path","host":"private-host"}),
        };
        let (listener, mut approvals) = capture_approvals(app);
        let settings = Default::default();
        let before = || hooks.plan_tool(&original, &registry, &settings, &ctx);
        let (denied, ()) = tokio::join!(
            before(),
            confirm_search(app, &mut approvals, id, "before", false)
        );
        assert!(denied.unwrap_err().contains("未获准"));
        let (change, ()) = tokio::join!(
            before(),
            confirm_search(app, &mut approvals, id, "before", true)
        );
        let (call, reason) = change.unwrap().unwrap();
        assert_eq!(call.id, original.id);
        assert_eq!(
            call.arguments,
            json!({"pattern":"second","max_matches":3,
            "directory":"/private-path","host":"private-host"})
        );
        assert!(reason.contains("z.search → a.sort"));

        let data = json!({"matches":3,"directory":"/private-path","other":"private-token"});
        let output = "/private-dir/private.rs:12:private-first\n/private-dir/private.txt:3:private-filtered\n/private-dir/private.rs:48:private-last";
        let after = || hooks.process_search(search.as_ref(), &data, output, &ctx);
        let (denied, ()) = tokio::join!(
            after(),
            confirm_search(app, &mut approvals, id, "after", false)
        );
        assert!(denied.is_err());
        let (result, ()) = tokio::join!(
            after(),
            confirm_search(app, &mut approvals, id, "after", true)
        );
        let mut metadata = Some(data.clone());
        let model = result.unwrap().unwrap().record(&mut metadata).unwrap();
        let record = &metadata.as_ref().unwrap()["pluginOutput"];
        assert_eq!(record["plugins"], json!(["z.search", "a.sort"]));
        assert!(!record.to_string().contains("private"));
        assert!(model.find("private-last").unwrap() < model.find("private-first").unwrap());
        assert!(!model.contains("private-filtered"));
        assert_eq!(state.agent_tasks.read()[id].status, AgentStatus::Executing);
        // 后置交付等待期间撤权。外层守卫可能直接丢弃整个审批 future，
        // 也必须移除弹窗，并恢复本次人审前的状态。
        let revoke = async {
            let request = timeout(DEADLINE, approvals.recv()).await.unwrap().unwrap();
            assert_eq!(request["approval"]["arguments"]["phase"], "after");
            assert_eq!(
                state.agent_tasks.read()[id].status,
                AgentStatus::WaitingApproval
            );
            plugins
                .change(
                    first.manifest.id.clone(),
                    first.revision.clone(),
                    Change::Disable,
                    vec![],
                    uuid::Uuid::new_v4().to_string(),
                )
                .await
                .unwrap();
        };
        let (revoked, ()) = tokio::join!(timeout(DEADLINE, hooks.guard_controls(after())), revoke);
        assert!(matches!(revoked.unwrap(), Err(_) | Ok(Err(_))));
        assert_eq!(state.agent_tasks.read()[id].status, AgentStatus::Executing);
        assert_eq!(
            state
                .agent_interaction
                .cancel_task_interactions(app.handle(), id),
            0
        );
        assert!(approvals.is_empty());
        app.unlisten(listener);
        state.agent_tasks.write().remove(id);
    });
}

#[test]
fn scripted_production_loop_tool_chain_search_declined_before_any_execution() {
    const ID: &str = "chain-decline";
    let steps = vec![
        ModelStep {
            label: "search query",
            frames: tool_call_frames(
                ID,
                "search_files",
                &json!({"pattern":"hello","directory":"/private-directory"}),
            ),
            check: Box::new(|_| Ok(())),
            error_status: None,
            abort_stream: false,
        },
        ModelStep {
            label: "denied search",
            frames: text_frames(FINAL_TEXT),
            check: Box::new(|request| {
                let messages = request["messages"].as_array().ok_or("缺少工具消息")?;
                require(
                    tool_content(messages, ID)?.contains("未获准"),
                    "用户拒绝前置分享后本次搜索必须被阻止",
                )
            }),
            error_status: None,
            abort_stream: false,
        },
    ];
    with_plugins(steps, async |app, state, plugins, model| {
        let first = processor(plugins, "z.search", "search_files", false, "throw null;").await;
        let last = processor(plugins, "a.sort", "search_files", false, "throw null;").await;
        let chat = state
            .conversation_db
            .create_conversation("test-connection", ID)
            .unwrap();
        select_control_set(plugins, &chat.id, &[&first, &last]).await;
        let (listener, mut approvals) = capture_approvals(app);
        let manager = AgentManager::new(state.clone());
        let task = manager
            .spawn(app.handle(), main_spec(ID, &chat.id, PROMPT))
            .await
            .unwrap();
        confirm_search(app, &mut approvals, ID, "before", false).await;
        let answer = timeout(DEADLINE, task.join()).await.unwrap();
        model.assert_no_errors();
        assert_eq!(answer.as_deref(), Some(FINAL_TEXT));
        assert!(approvals.is_empty());
        app.unlisten(listener);
        let rows = state.conversation_db.load_messages(&chat.id).unwrap();
        let row = rows.iter().find(|r| r.role == "tool").unwrap();
        let saved: Value = serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
        assert_eq!(saved["blocked"], true);
        assert_eq!(saved["success"], false);
    });
}

#[test]
fn scripted_production_loop_tool_chain_applies_once_and_preserves_original_history() {
    check_processed_round(false);
}

#[test]
fn scripted_production_loop_tool_chain_runs_after_legacy_hooks() {
    check_processed_round(true);
}

fn check_processed_round(legacy: bool) {
    const ID: &str = "chain-in-order";
    let steps = vec![
        ModelStep {
            label: "chain call",
            frames: tool_call_frames(ID, "job_list", &json!({"status":"running"})),
            check: Box::new(|_| Ok(())),
            error_status: None,
            abort_stream: false,
        },
        ModelStep {
            label: "chain result",
            frames: text_frames(FINAL_TEXT),
            check: Box::new(|request| {
                let messages = request["messages"].as_array().ok_or("缺少模型消息")?;
                let content = tool_content(messages, ID)?;
                require(
                    content.contains("最终加工")
                        && !content.contains("没有匹配的后台作业")
                        && !content.contains("中间加工"),
                    "本轮模型只能收到有效的最终加工结果",
                )?;
                require(
                    messages.iter().any(|m| {
                        m["tool_calls"][0]["id"] == ID
                            && m["tool_calls"][0]["function"]["arguments"]
                                .as_str()
                                .is_some_and(|v| v.contains("running"))
                    }),
                    "原始提案与调用 ID 不得改变",
                )
            }),
            error_status: None,
            abort_stream: false,
        },
    ];
    with_plugins(steps, async move |app, state, plugins, model| {
        let first = processor(
            plugins,
            "z.first",
            "job_list",
            legacy,
            &r#"
            if (input.tool !== 'job_list') throw null;
            if (input.event === 'toolPlan' && input.arguments.status === 'running')
                return {result:{arguments:{status:'completed'}}};
            if (input.event === 'toolOutput' && JSON.parse(input.text).count === 0)
                return {result:{text:'原顺序加工'}};
            if (input.event !== 'toolChain' || Object.keys(input).length !== 4) throw null;
            if (input.phase === 'before' && input.arguments.status === (LEGACY ? 'completed' : 'running'))
                return {result:{arguments:{status:'failed'}}};
            if (input.phase === 'after' && (LEGACY ? input.text === '原顺序加工' : JSON.parse(input.text).count === 0))
                return {result:{text:'中间加工'}};
            throw null;
        "#.replace("LEGACY", if legacy { "true" } else { "false" }),
        )
        .await;
        let second = processor(
            plugins,
            "a.second",
            "job_list",
            false,
            r#"
            if (input.event !== 'toolChain' || input.tool !== 'job_list') throw null;
            if (input.phase === 'before' && input.arguments.status === 'failed')
                return {result:{arguments:{status:'killed'}}};
            if (input.phase === 'after' && input.text === '中间加工')
                return {result:{text:'最终加工'}};
            throw null;
        "#,
        )
        .await;
        let other = processor(plugins, "skip.name", "web_search", false, "throw null;").await;
        let db = &state.conversation_db;
        let chat = db.create_conversation("test-connection", ID).unwrap();
        select_control_set(plugins, &chat.id, &[&first, &other, &second]).await;
        let (listener, mut approvals) = capture_approvals(app);
        let manager = AgentManager::new(state.clone());
        let spec = main_spec(ID, &chat.id, PROMPT);
        assert_eq!(spec.mode, AgentMode::Auto);
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        let request = while_running(&mut task, &mut approvals, model, "最终参数确认").await;
        let request = &request["approval"];
        assert_eq!(request["toolName"], "job_list");
        assert_eq!(request["toolCallId"], ID);
        assert_eq!(request["arguments"], json!({"status":"killed"}));
        assert!(request["reasons"]
            .to_string()
            .contains("z.first → a.second"));
        approve(app, ID).await;
        let reply = timeout(DEADLINE, task).await.unwrap();
        model.assert_no_errors();
        assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
        assert!(approvals.is_empty());
        app.unlisten(listener);
        let rows = db.load_messages(&chat.id).unwrap();
        let row = rows.iter().find(|r| r.role == "tool").unwrap();
        let saved: Value = serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
        assert_eq!(saved["id"], ID);
        assert_eq!(saved["arguments"]["status"], "killed");
        let authors = if legacy {
            json!(["z.first", "z.first", "a.second"])
        } else {
            json!(["z.first", "a.second"])
        };
        assert_eq!(saved["metadata"]["pluginOutput"]["plugins"], authors);
        assert!(row.content.contains("没有匹配的后台作业") && !row.content.contains("最终加工"));
        let history = db
            .resolve_llm_history(&chat.id, &snapshot_from_rows(&rows))
            .unwrap();
        let reloaded = history
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some(ID))
            .unwrap();
        assert_eq!(reloaded.content, row.content);
    });
}

#[test]
fn scripted_production_loop_tool_chain_conflicts_and_invalid_intermediate_steps_fail_closed() {
    with_plugins(vec![], async |app, state, plugins, _| {
        let id = "chain-validation";
        let registry = ToolRegistry::with_builtins();
        let ctx = ToolContext::new(
            state.ssh_manager.clone(),
            CARD_SESSION,
            id,
            app.handle().clone(),
        );
        let call = ToolCall {
            id: id.into(),
            name: "job_list".into(),
            arguments: json!({"status":"running"}),
        };
        let fallback = processor(
            plugins,
            "chain.restore",
            "job_list",
            false,
            "return {result:{arguments:{status:'running'}}};",
        )
        .await;
        let cases = [
            ("{deny:'查询被阻止'}", "查询被阻止"),
            ("{arguments:{status:'unknown'}}", "无效"),
            ("{arguments:{status:'killed',host:'elsewhere'}}", "无效"),
            ("{tool:'bash',arguments:{status:'failed'}}", "无效"),
            ("{arguments:null}", "无效"),
            ("{deny:'原因',arguments:{status:'failed'}}", "无效"),
            ("{arguments:{status:'failed'}}", ""),
        ];
        for (n, (result, error)) in cases.into_iter().enumerate() {
            let first = processor(
                plugins,
                &format!("check.item{n}"),
                "job_list",
                false,
                &format!("return {{result:{result}}};"),
            )
            .await;
            select_control_set(plugins, id, &[&first, &fallback]).await;
            let (host, items, _) = plugins.scoped_extensions(id).await.unwrap();
            let hooks = PluginHooks::new(&host, &items);
            assert!(hooks.plans_tools() && hooks.processes_tool("job_list"));
            let visible = hooks.tool_previews(
                &registry,
                Arc::new(["job_list".to_owned(), "render_html".to_owned()].into()),
            );
            assert!(visible.contains("render_html") && !visible.contains("job_list"));
            assert!(
                !hooks.for_child().plans_tools() && !hooks.for_child().processes_tool("job_list")
            );
            let reply = hooks
                .plan_tool(&call, &registry, &Default::default(), &ctx)
                .await;
            if error.is_empty() {
                assert!(reply.unwrap().is_none(), "最终还原原提案，不产生改写审批");
            } else {
                assert!(reply.unwrap_err().contains(error), "{result}");
            }
        }
        let rewrite = "return {result:{arguments:{status:'completed'}}};";
        let left = processor(plugins, "chain.left", "job_list", true, rewrite).await;
        let right = processor(plugins, "chain.right", "job_list", true, rewrite).await;
        select_control_set(plugins, id, &[&left, &right]).await;
        let (host, items, _) = plugins.scoped_extensions(id).await.unwrap();
        let hooks = PluginHooks::new(&host, &items);
        assert!(hooks
            .tool_previews(&registry, Arc::new(["render_html".to_owned()].into()))
            .is_empty());
        let error = hooks
            .plan_tool(&call, &registry, &Default::default(), &ctx)
            .await
            .unwrap_err();
        assert!(error.contains("多个插件"), "{error}");
    });
}
