//! 真实安装的离线 JS 引擎与工具。没有模型配置、外部路由或命令执行。
use super::*;
use crate::agent::hooks::workflow::{EngineState, TeamQueue, ToolStatus, WorkflowRound};
use crate::agent::hooks::PluginHooks;
use crate::agent::tools::{plugin::register_plugin_tools, ToolRegistry};

const SENDER: &str = "scripted.public";
const SHARE: &str = "engine.toolResults";
const PUBLIC: &str = "公开的统计结果";
const RAW: &str = "工具仅向宿主返回的原文";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Check {
    Jobs,
    Alias,
    Registered,
    Clipped,
    OtherName,
    NoGrant,
    NoShare,
    NoPublicText,
    Private,
    Blocked,
    Rejected,
    Model,
    Pause,
    Missing,
}

impl Check {
    fn name(self) -> String {
        match self {
            Self::Jobs | Self::Blocked | Self::Rejected => "job_list".into(),
            _ => plugin_tool_name(SENDER, TOOL),
        }
    }
}

async fn sender(plugins: &PluginManager, check: Check, version: usize) -> Installed {
    let public = match check {
        Check::NoShare | Check::NoPublicText => "",
        Check::Private => "result.publicText = '统计 /private/report';",
        Check::Clipped => "result.publicText = '统计🌻\\n'.repeat(4000);",
        _ => "result.publicText = '公开的统计结果';",
    };
    let source = format!(
        "export function run(op, raw) {{ const result = {{text:'{RAW}'}}; {public} return {{result}}; }}"
    );
    let bytes = test_javascript_bundle(SENDER, &format!("1.0.{version}"), &source, |m| {
        m["api"] = json!("^2.16");
        m["permissions"] = json!({"required":["tool:lookup"], "optional":["output.share"]});
        m["services"] = json!({
            "shareOutput":true,
            "tools":[{"id":TOOL,"name":"统计","description":"读取一项统计","op":1,
                "parameters":{"type":"object","properties":{}}}]
        });
    });
    let mut permissions = vec!["tool:lookup"];
    if check != Check::NoShare {
        permissions.push("output.share");
    }
    install(plugins, bytes, &permissions).await
}

const ENGINE_JS: &str = r#"
    export function run(op, raw) {
        const input = JSON.parse(raw).input;
        function check(ok) { if (!ok) throw Error(test) }
        const has = key => key in input;
        check(!raw.includes('工具仅向宿主返回的原文') && !raw.includes('额外的说明') && !raw.includes('/private/report'));
        if (op !== 1) {
            check(!has('toolResults') && !has('userText') && !has('independent'));
            if (op === 3 && test === 'Blocked') return {result:{deny:'本次不可执行'}};
            return {result:op === 4 ? {append:'额外的说明'} : {}};
        }
        check(input.independent === true && !input.canDelegate && input.phase === 'round');
        check(input.userText === '运行一次检查并报告结果');
        const call = name => ({result:{next:{tool:{name, arguments:{}}}}});
        if (input.round === 1) {
            check(input.from === 'start' && !has('toolResults'));
            if (test === 'Model') return {result:{next:{model:true}}};
            if (test === 'Pause') return {result:{next:{pause:'继续'}}};
            if (test === 'Missing') return {result:{}};
            check(input.canCallTool && input.tools.includes(requested));
            return call(requested);
        }
        check(input.from === 'tools' && input.previousTools.length === 1);
        const previous = input.previousTools[0];
        check(previous.tool === (input.round === 2 ? requested : 'job_list'));
        check(previous.blocked === (test === 'Blocked'));
        check(previous.success === !['Blocked','Private'].includes(test));
        if (input.round === 2 && ['Jobs','Alias','Registered','Clipped'].includes(test)) {
            check(input.toolResults.length === 1);
            const row = input.toolResults[0];
            check(Object.keys(row).sort().join() === 'text,tool,truncated' && row.tool === requested);
            check(row.truncated === (test === 'Clipped') && !has('truncated'));
            if (test === 'Jobs') {
                const counts = JSON.parse(row.text);
                check(counts.count === 0 && !Object.keys(counts.statuses).length);
            } else if (test === 'Clipped') {
                check(row.text.length > 0 && '统计🌻\n'.repeat(4000).startsWith(row.text));
            } else {
                check(row.text === '公开的统计结果');
                if (test === 'Alias') return call('job_list');
            }
        } else {
            check(!has('toolResults'));
        }
        return {result:{next:{finish:'已核对公开投影'}}};
    }
"#;

async fn engine(plugins: &PluginManager, check: Check, version: usize) -> Installed {
    let declared = match check {
        Check::OtherName => "web_search".into(),
        Check::Registered | Check::Jobs | Check::Blocked | Check::Rejected => check.name(),
        _ => format!("plugin:{SENDER}:{TOOL}"),
    };
    let source = format!(
        "const test = '{check:?}', requested = '{}';{ENGINE_JS}",
        check.name()
    );
    let mut grants = vec![
        "hook:agentEngine",
        ENGINE_USER_TEXT,
        "hook:agentDriver",
        "hook:beforeTool",
        "hook:toolResult",
    ];
    let bytes = test_javascript_bundle(OWNER, &format!("1.0.{version}"), &source, |m| {
        m["api"] = json!("^2.16");
        m["permissions"] = json!({"required":grants,"optional":[SHARE]});
        m["services"] = json!({
            "independentEngine":true,"engineTools":[declared],
            "hooks":[{"event":"agentEngine","op":1},{"event":"agentDriver","op":2},
                {"event":"beforeTool","op":3},{"event":"toolResult","op":4}]
        });
        if check == Check::Clipped {
            m["bufferBytes"] = json!(8192);
        }
    });
    if check != Check::NoGrant {
        grants.push(SHARE);
    }
    install(plugins, bytes, &grants).await
}

async fn answer(
    app: &App,
    approvals: &mut mpsc::UnboundedReceiver<Value>,
    task: &str,
    tool: &str,
    reject: bool,
) {
    let event = timeout(DEADLINE, approvals.recv()).await.unwrap().unwrap();
    assert_eq!(event["taskId"], task);
    let approval = &event["approval"];
    assert_eq!(approval["toolName"], "plugin__workflow");
    assert_eq!(approval["metadata"]["pluginId"], OWNER);
    assert_eq!(approval["arguments"]["name"], tool);
    assert!(!event.to_string().contains(PUBLIC));
    let id = approval["toolCallId"].as_str().unwrap().to_owned();
    if reject {
        agent_lifecycle::agent_reject_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            task.into(),
            id,
            Some(REJECT.into()),
        )
        .await
        .unwrap();
    } else {
        agent_lifecycle::agent_approve_operation(
            app.handle().clone(),
            app.state::<AppState>(),
            task.into(),
            id,
        )
        .await
        .unwrap();
    }
}

#[test]
fn scripted_production_loop_plugin_engine_public_results() {
    use Check::*;
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let state = isolated_test_state(dir.path());
        state.settings.mutate_transient(|s| s.llm_registry = Default::default()).await;
        let plugins = PluginManager::new(dir.path());
        assert!(app.manage(state.clone()));
        assert!(app.manage(plugins.clone()));
        state.ssh_manager.register_loopback_session(CARD_SESSION).await;
        let manager = AgentManager::new(state.clone());
        let (listener, mut approvals) = capture_approvals(&app);
        for (index, check) in [
            Jobs, Alias, Registered, Clipped, OtherName, NoGrant, NoShare, NoPublicText, Private, Blocked,
            Rejected, Model, Pause, Missing,
        ].into_iter().enumerate() {
            let id = format!("independent-{index}");
            let chat = state.conversation_db.create_conversation("engine", &id).unwrap();
            let source = sender(&plugins, check, index).await;
            let reader = engine(&plugins, check, index).await;
            select_control_set(&plugins, &chat.id, &[&source, &reader]).await;
            let mut spec = main_spec(&id, &chat.id, PROMPT);
            spec.model_override = None;
            let mut join = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
            let invalid = matches!(check, Model | Pause | Missing);
            if !invalid {
                let name = check.name();
                for name in std::iter::once(name.as_str()).chain((check == Alias).then_some("job_list")) {
                    tokio::select! {
                        () = answer(&app, &mut approvals, &id, name, check == Rejected) => (),
                        reply = &mut join => panic!("{check:?} 在流程确认前结束：{reply:?}，{:?}", state.agent_tasks.read()[&id].failure),
                    }
                }
            }
            let reply = timeout(DEADLINE, join).await.unwrap();
            assert!(approvals.is_empty(), "{check:?}");
            let rows = state.conversation_db.load_messages(&chat.id).unwrap();
            let tasks = state.agent_tasks.read();
            let task = &tasks[&id];
            if invalid || check == Rejected {
                assert!(reply.is_none());
                assert_eq!(task.status, if invalid { AgentStatus::Failed } else { AgentStatus::Cancelled });
                assert!(!rows.iter().any(|row| row.role == "tool"));
                if invalid {
                    assert!(task.failure.as_deref().unwrap().contains("引擎"));
                }
            } else {
                assert_eq!(task.status, AgentStatus::Completed, "{check:?} {:?}", task.failure);
                assert!(reply.unwrap().contains("已核对公开投影"));
                assert_eq!(rows.iter().filter(|row| row.role == "tool").count(), 1 + usize::from(check == Alias));
                if check.name() != "job_list" && check != Private {
                    assert!(rows.iter().any(|row| row.role == "tool" && row.content.contains(RAW)));
                }
                assert!(rows.iter().all(|row| !row.content.contains(PUBLIC)));
            }
        }
        app.unlisten(listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<PluginManager>());
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

/// 本机回环只用于卡住已收到输入的处理者，撤权后放行，不用延时猜测时序。
#[test]
fn scripted_production_loop_plugin_engine_revoked_processor_blocks_callback() {
    with_plugins(vec![], async |app, state, plugins, _| {
        let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("http://{}/probe", socket.local_addr().unwrap());
        let (tx, mut pending) = mpsc::unbounded_channel();
        let router = Router::new().route(
            "/probe",
            post(move |Json(body): Json<Value>| {
                let (release, wait) = oneshot::channel::<()>();
                tx.send((body["input"].clone(), release)).unwrap();
                async move {
                    let _ = wait.await;
                    Json(json!({"ok":true}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        let manager = AgentManager::new(state.clone());
        let (listener, mut approvals) = capture_approvals(app);
        for (index, (event, revoke)) in [
            ("toolOutput", false),
            ("toolOutput", true),
            ("toolResult", true),
        ]
        .into_iter()
        .enumerate()
        {
            let reader = engine(plugins, Check::Jobs, index).await;
            let grant = format!("hook:{event}");
            let grants = ["network:probe", grant.as_str()];
            let reply = if event == "toolOutput" {
                json!({"text":"仅提供给模型的加工结果"})
            } else {
                json!({"append":"额外的说明"})
            };
            let code = probe_wat(&[(10, reply)]);
            let bytes = test_plugin_bundle(PLUGIN, &format!("1.0.{index}"), &code, |m| {
                m["api"] = json!("^2.8");
                m["actions"] = json!([]);
                m["permissions"] = json!({"required":grants,"optional":[]});
                m["services"] = json!({
                    "routes":[{"id":"probe","name":"测试回环","method":"POST","endpoint":endpoint}],
                    "hooks":[{"event":event,"op":10}]
                });
                if event == "toolOutput" {
                    m["services"]["outputTools"] = json!(["job_list"]);
                }
            });
            let processor = install(plugins, bytes, &grants).await;
            let id = format!("engine-processor-{index}");
            let chat = state
                .conversation_db
                .create_conversation("engine", &id)
                .unwrap();
            select_control_set(plugins, &chat.id, &[&reader, &processor]).await;
            let mut spec = main_spec(&id, &chat.id, PROMPT);
            spec.model_override = None;
            let task = manager.spawn(app.handle(), spec).await.unwrap();
            answer(app, &mut approvals, &id, "job_list", false).await;
            let (input, release) = timeout(DEADLINE, pending.recv()).await.unwrap().unwrap();
            assert_eq!(input["event"], event);
            assert_eq!(input["tool"], "job_list");
            if revoke {
                plugins
                    .change(
                        PLUGIN.into(),
                        processor.revision,
                        Change::Disable,
                        vec![],
                        uuid::Uuid::new_v4().to_string(),
                    )
                    .await
                    .unwrap();
            }
            let _ = release.send(());
            let reply = timeout(DEADLINE, task.join()).await.unwrap();
            let rows = state.conversation_db.load_messages(&chat.id).unwrap();
            let tool = rows.iter().find(|row| row.role == "tool").unwrap();
            let saved: Value =
                serde_json::from_str(tool.tool_calls_json.as_deref().unwrap()).unwrap();
            assert_eq!(saved["success"], true);
            // 仅看任务失败不足以证明没有交付：旧逻辑在引擎执行后才报错。
            let report = plugins
                .diagnostics(OWNER.into(), reader.revision, false)
                .await
                .unwrap();
            let report = serde_json::to_value(report).unwrap();
            let calls = report["records"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|record| record["kind"] == "任务引擎")
                .count();
            if revoke {
                assert!(reply.is_none());
                assert_eq!(state.agent_tasks.read()[&id].status, AgentStatus::Failed);
                assert_eq!(calls, 1, "撤销 {event} 后不应再次调用引擎");
            } else {
                assert!(reply.unwrap().contains("已核对公开投影"));
                assert_eq!(calls, 2);
            }
        }
        app.unlisten(listener);
        server.abort();
    });
}

#[test]
fn scripted_production_loop_plugin_engine_revoked_source_cannot_deliver_public_text() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(async {
        let state = isolated_test_state(dir.path());
        assert!(app.manage(state.clone()));
        let plugins = PluginManager::new(dir.path());
        let id = "engine-source-revoked";
        let mut task = parent_task_fixture(id, id);
        task.mode = AgentMode::Auto;
        state.agent_tasks.write().insert(id.into(), task);
        let source = sender(&plugins, Check::Registered, 0).await;
        let reader = engine(&plugins, Check::Registered, 0).await;
        let (global, items, _) = plugins.scoped_extensions(id).await.unwrap();
        assert!(!PluginHooks::new(&global, &items).independent_engine());
        select_control_set(&plugins, id, &[&source, &reader]).await;
        let (host, items, _) = plugins.scoped_extensions(id).await.unwrap();
        let hooks = PluginHooks::new(&host, &items);
        assert!(hooks.independent_engine());
        assert!(!hooks.for_child().independent_engine());
        assert!(!PluginHooks::dormant(&host, &items).independent_engine());
        assert!(!PluginHooks::new(&host, &[reader.clone(), reader.clone()]).independent_engine());
        let mut registry = ToolRegistry::with_builtins();
        register_plugin_tools(&mut registry, &host, &items);
        let definitions = crate::agent::manager::build_definitions(&registry, &AgentMode::Auto);
        let name = Check::Registered.name();
        let tool = registry.get(&name).unwrap();
        let mut user = [crate::llm::provider::LlmMessage::user(PROMPT)];
        let (_stop, mut cancel) = watch::channel(false);
        let checked = hooks.user_message(&mut user, &mut None, &mut cancel).await.ok().unwrap();
        hooks.accept(checked);
        let mut round = WorkflowRound {
            hooks: &hooks, registry: &registry, engine: &EngineState::default(),
            team: &TeamQueue::default(), round: 1, max_rounds: 3, previous: &[],
        };
        let (listener, mut approvals) = capture_approvals(&app);
        let (step, ()) = tokio::join!(
            round.prepare(app.handle(), &state, id, &AgentMode::Auto, &definitions, false),
            answer(&app, &mut approvals, id, &name, false)
        );
        let mut calls = step.ok().flatten().unwrap().tool_calls.unwrap();
        let call = calls.pop().unwrap();
        let mut changed = call.clone();
        changed.arguments = json!({"extra":true});
        hooks.check_approved_tool(&registry, &changed, None).await.unwrap();
        assert!(!hooks.processes_tool(&name));
        hooks.check_approved_tool(&registry, &call, None).await.unwrap();
        assert!(hooks.processes_tool(&name));
        let metadata = json!({"publicText":PUBLIC});
        hooks.remember_engine_result(&changed, tool.as_ref(), &metadata);
        assert!(hooks.processes_tool(&name));
        hooks.remember_engine_result(&call, tool.as_ref(), &metadata);
        assert!(!hooks.processes_tool(&name));
        plugins.change(
            SENDER.into(), source.revision, Change::Permissions, vec!["tool:lookup".into()],
            uuid::Uuid::new_v4().to_string(),
        ).await.unwrap();
        let previous = [ToolStatus {
            tool: name, success: true, blocked: false, timed_out: false, handed_back: false,
        }];
        round.previous = &previous;
        round.round = 2;
        let step = round.prepare(app.handle(), &state, id, &AgentMode::Auto, &definitions, false).await;
        assert!(matches!(step, Err(crate::agent::completion::LoopOutcome::Failed { message, .. }) if message.contains("来源工具")));
        assert!(!hooks.processes_tool(tool.name()));
        app.unlisten(listener);
    });
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}
