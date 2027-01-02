//! 从实际选择的组合启动：插件有自己的回环路由，宿主模型另有可计数的脚本端点。
//! 两个端点分别断言，避免把「没有任何东西跑起来」误当成无模型执行成功。
use super::*;
use crate::agent::task::TurnState;
use crate::command_exec::CommandSource;
use crate::commands::agent_lifecycle;
use crate::plugins::{test_javascript_bundle, ENGINE_USER_TEXT};

const ENGINE: &str = "scripted.independent";
const RESULT: &str = "引擎已完成本次检查";
const SOURCE: &str = r#"
    export async function run(op, raw, host) {
        const {input} = JSON.parse(raw);
        const prompt = input.userText;
        if (input.independent !== true || input.canDelegate || input.phase !== 'round') throw Error();
        if (input.tools.includes('subagent') || input.tools.includes('local_subagent')) throw Error();
        if (prompt === '补充输入' && input.round === 2 && !input.previousTools.length) {
            return {result:{next:{finish:'已处理补充输入'}}};
        }
        if (input.round === 1) {
            const {response} = await host.step({http:{route:'probe',body:{prompt}}});
            return {result:{next:response.body}};
        }
        const [previous] = input.previousTools;
        if (input.round !== 2 || !previous) throw Error();
        if (prompt === '审批' || prompt === 'Jev') {
            if (previous.tool !== 'bash' || !previous.blocked || previous.success) throw Error();
        } else if (previous.tool !== 'job_list' || !previous.success) throw Error();
        return {result:{next:{finish:'引擎已完成本次检查'}}};
    }
"#;

#[test]
fn scripted_production_loop_plugin_independent_start_and_model_isolation() {
    let control = ModelStep {
        label: "没有选择独立引擎时仍应使用本会话的模型",
        frames: text_frames(FINAL_TEXT),
        error_status: None,
        abort_stream: false,
        check: Box::new(|request| {
            let messages = main_request_messages(request)?;
            require(
                messages
                    .last()
                    .is_some_and(|m| is_stamped_prompt(m, PROMPT)),
                "普通请求不应被独立引擎接管",
            )
        }),
    };
    with_plugins(vec![control], exercise_independent);
}

async fn exercise_independent(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", socket.local_addr().unwrap());
    let (tx, mut requests) = mpsc::unbounded_channel();
    let resume = Arc::new(tokio::sync::Notify::new());
    let gate = resume.clone();
    let router = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            let next = match body["prompt"].as_str().unwrap() {
                "模型" => json!({"model":true}),
                "审批" | "Jev" => json!({"tool":{"name":"bash","arguments":{
                    "command":"echo driver-test", "description":"测试命令"
                }}}),
                "结束" | "插话" => json!({"finish":RESULT}),
                _ => json!({"tool":{"name":"job_list","arguments":{}}}),
            };
            let wait = body["prompt"] == "插话";
            let gate = gate.clone();
            tx.send(body).unwrap();
            async move {
                if wait {
                    gate.notified().await;
                }
                Json(next)
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let grants = ["hook:agentEngine", ENGINE_USER_TEXT, "network:probe"];
    let bytes = test_javascript_bundle(ENGINE, "1.0.0", SOURCE, |m| {
        m["api"] = json!("^2.16");
        m["permissions"] = json!({"required":grants,"optional":[]});
        m["services"] = json!({
            "independentEngine":true,
            "hooks":[{"event":"agentEngine","op":1}],
            "routes":[{"id":"probe","name":"测试回环","method":"POST","endpoint":endpoint}]
        });
    });
    let engine = install(plugins, bytes, &grants).await;
    let manager = AgentManager::new(state.clone());
    let db = &state.conversation_db;
    let plain = db.create_conversation("engine", "未选用").unwrap();
    let control = main_spec("ordinary-model", &plain.id, PROMPT);
    let handle = manager.spawn(app.handle(), control).await.unwrap();
    let reply = timeout(DEADLINE, handle.join()).await.unwrap();
    assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
    assert_eq!(model.requests().len(), 1);
    assert!(requests.is_empty());
    assert_eq!(
        state.agent_tasks.read()["ordinary-model"]
            .model_id
            .as_deref(),
        Some(MODEL_ID)
    );

    state
        .settings
        .mutate_transient(|s| {
            s.agent_mode_settings.context_window = 2048;
            s.agent_mode_settings.enable_model_command_approval = true;
            s.agent_mode_settings.command_approval_engine =
                crate::config::settings::CommandApprovalEngine::Model;
            s.llm_registry.slots.model_approval_model_id = MODEL_ID.into();
            s.llm_registry.slots.summarizer_model_id = MODEL_ID.into();
        })
        .await;
    let events = crate::record_test_events(app.handle());
    let (listener, mut approvals) = capture_approvals(app);
    for (index, prompt) in [
        "结束", "审批", "Jev", "模型", "工具", "插话", "拒绝", "撤权",
    ]
    .into_iter()
    .enumerate()
    {
        if prompt == "Jev" {
            state
                .settings
                .mutate_transient(|s| {
                    s.agent_mode_settings.command_approval_engine =
                        crate::config::settings::CommandApprovalEngine::Jev;
                })
                .await;
        }
        if prompt == "工具" {
            state
                .settings
                .mutate_transient(|s| s.llm_registry = Default::default())
                .await;
            let mut control = main_spec("ordinary-missing", &plain.id, PROMPT);
            control.model_override = None;
            let result = manager.spawn(app.handle(), control).await;
            assert!(
                matches!(result, Err(AppError::Llm(reason)) if reason.contains("尚未配置模型"))
            );
            assert!(!state.agent_tasks.read().contains_key("ordinary-missing"));
        }
        let id = format!("independent-start-{index}");
        let chat = db.create_conversation("engine", &id).unwrap();
        select_controls(plugins, &chat.id, &engine).await;
        let mut spec = main_spec(&id, &chat.id, prompt);
        if prompt == "结束" {
            // 即使有有效的会话模型、专用摘要槽和足够压缩的旧轮次，也不能先做摘要。
            for i in 0..3 {
                let user = db
                    .save_message(
                        &chat.id,
                        "user",
                        &compact_long_prompt(),
                        &format!("2026-01-01T00:0{i}:00Z"),
                        None,
                        None,
                    )
                    .unwrap();
                db.set_message_turn_state(&user.id, TurnState::Completed)
                    .unwrap();
                db.save_message(
                    &chat.id,
                    "assistant",
                    "已收到部署记录",
                    &format!("2026-01-01T00:0{i}:01Z"),
                    None,
                    None,
                )
                .unwrap();
            }
            let rows = db.load_messages(&chat.id).unwrap();
            spec.history = db
                .resolve_llm_history(&chat.id, &snapshot_from_rows(&rows))
                .unwrap();
        } else {
            spec.model_override = None;
        }
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        if prompt == "插话" {
            let body = while_running(&mut task, &mut requests, model, "等待引擎给出结论").await;
            assert_eq!(body, json!({"prompt":prompt}));
            assert!(agent_lifecycle::agent_request_interjection(
                app.state::<AppState>(),
                id.clone(),
                chat.id.clone(),
                "independent-insert".into(),
                "补充输入".into(),
                None,
                Vec::new(),
            )
            .await
            .unwrap());
            resume.notify_one();
        } else if !matches!(prompt, "结束" | "模型") {
            let event = while_running(&mut task, &mut approvals, model, "独立引擎审批").await;
            assert_eq!(event["taskId"], id);
            let approval = &event["approval"];
            assert_eq!(approval["toolName"], "plugin__workflow");
            assert_eq!(approval["metadata"]["pluginId"], ENGINE);
            let tool = if matches!(prompt, "审批" | "Jev") {
                "bash"
            } else {
                "job_list"
            };
            assert_eq!(approval["arguments"]["name"], tool);
            let call = approval["toolCallId"].as_str().unwrap().to_owned();
            match prompt {
                "拒绝" => agent_lifecycle::agent_reject_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.clone(),
                    call,
                    Some(REJECT.into()),
                )
                .await
                .unwrap(),
                "撤权" => {
                    plugins
                        .change(
                            ENGINE.into(),
                            engine.revision.clone(),
                            Change::Disable,
                            vec![],
                            uuid::Uuid::new_v4().to_string(),
                        )
                        .await
                        .unwrap();
                }
                _ => agent_lifecycle::agent_approve_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.clone(),
                    call,
                )
                .await
                .unwrap(),
            }
        }
        let reply = timeout(DEADLINE, task).await.unwrap();
        model.assert_consumed();
        if prompt != "插话" {
            assert_eq!(requests.try_recv().unwrap(), json!({"prompt":prompt}));
        }
        assert!(requests.is_empty() && approvals.is_empty());
        assert_eq!(model.requests().len(), 1, "{prompt} 意外动用了宿主模型");
        let rows = db.load_messages(&chat.id).unwrap();
        let tools = rows.iter().filter(|row| row.role == "tool").count();
        let tasks = state.agent_tasks.read();
        let task = &tasks[&id];
        assert!(task.model_id.is_none());
        match prompt {
            "模型" | "撤权" => {
                assert!(reply.is_none());
                assert_eq!(task.status, AgentStatus::Failed);
                assert_eq!(tools, 0);
                if prompt == "模型" {
                    assert!(task.failure.as_deref().unwrap().contains("引擎"));
                }
            }
            "插话" => {
                assert_eq!(task.status, AgentStatus::Completed, "{:?}", task.failure);
                assert!(reply.unwrap().contains("已处理补充输入"));
                assert_eq!(tools, 0);
                assert!(rows.iter().any(|m| m.content.contains(RESULT)));
                assert!(rows
                    .iter()
                    .any(|m| m.role == "user" && m.content == "补充输入"));
            }
            "拒绝" => {
                assert!(reply.is_none());
                assert_eq!(task.status, AgentStatus::Cancelled);
                assert_eq!(tools, 0);
            }
            _ => {
                assert_eq!(task.status, AgentStatus::Completed, "{:?}", task.failure);
                assert!(reply.unwrap().contains(RESULT));
                assert_eq!(tools, usize::from(prompt != "结束"));
                if matches!(prompt, "审批" | "Jev") {
                    let stream = format!("agent://stream/{id}");
                    assert!(events_contain(&events.lock(), &stream, "modelApprovalDone"));
                    assert!(rows
                        .iter()
                        .any(|m| m.role == "tool" && m.content.contains("独立任务引擎")));
                }
            }
        }
    }
    let settings = state.settings.read().await;
    assert_eq!(
        settings.agent_mode_settings.command_approval_engine,
        crate::config::settings::CommandApprovalEngine::Jev
    );
    app.unlisten(listener);
    server.abort();
}

/// 待播报作业和未完成的旧计划原本都会要求模型补一轮。独立引擎已给出结论时，
/// 既不能消费通知，也不能伪造一条用户消息；跨任务唤醒同样不能启用宿主模型。
#[test]
fn scripted_production_loop_plugin_independent_notice_and_finish() {
    let control = ModelStep {
        label: "未选择独立引擎的对话仍可唤醒模型",
        frames: text_frames(FINAL_TEXT),
        error_status: None,
        abort_stream: false,
        check: Box::new(|request| {
            require(
                request.to_string().contains("普通作业告知"),
                "唤醒了错误的对话",
            )
        }),
    };
    with_plugins(vec![control], async |app, state, plugins, model| {
        let grants = ["hook:agentEngine"];
        let source = r#"
            export function run(op, raw) {
                const {input} = JSON.parse(raw);
                if (!input.independent || input.round !== 1) throw Error();
                return {result:{next:{finish:'引擎已完成本次检查'}}};
            }
        "#;
        let bytes = test_javascript_bundle(ENGINE, "1.0.0", source, |m| {
            m["api"] = json!("^2.16");
            m["permissions"] = json!({"required":grants,"optional":[]});
            m["services"] = json!({
                "independentEngine":true,
                "hooks":[{"event":"agentEngine","op":1}]
            });
        });
        let engine = install(plugins, bytes, &grants).await;
        let mut isolated = state.clone();
        isolated.local_command_exec = CommandExecutionManager::with_transport_at_prefixed(
            Arc::new(ScriptedExec::default().with_output(COMMAND, OUTPUT)),
            state.config_dir.join("independent-local"),
            CommandExecutionManager::LOCAL_JOB_ID_PREFIX,
        );
        let jobs = isolated.local_command_exec.clone();
        let manager = AgentManager::new(isolated);
        let db = &state.conversation_db;
        let id = "independent-finish";
        let chat = db.create_conversation("engine", id).unwrap();
        select_controls(plugins, &chat.id, &engine).await;
        db.save_plan(
            "old-plan",
            &chat.id,
            &json!({
                "taskId":"old-plan", "currentIndex":0, "nextItemSeq":2,
                "items":[{"id":"1", "title":"尚未处理", "status":"pending"}]
            })
            .to_string(),
        )
        .unwrap();
        let job = jobs
            .submit_background(
                None,
                CommandTicket::new("local", COMMAND, CommandSource::Agent)
                    .cancellable(id, "测试作业")
                    .owned_by(chat.id.clone()),
                None,
            )
            .await
            .unwrap();
        timeout(DEADLINE, async {
            while jobs.pending_job_notices(&chat.id).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let handle = manager
            .spawn(app.handle(), main_spec(id, &chat.id, PROMPT))
            .await
            .unwrap();
        let reply = timeout(DEADLINE, handle.join()).await.unwrap();
        assert!(reply.unwrap().contains(RESULT));
        assert!(state.agent_tasks.read()[id].has_plan);
        assert_eq!(state.agent_tasks.read()[id].status, AgentStatus::Completed);
        assert_eq!(jobs.pending_job_notices(&chat.id)[0].job_id, job.job_id);

        let mut notice = main_spec("independent-notice", &chat.id, "独立作业告知");
        notice.prompt_origin = PromptOrigin::JobNotice;
        let result = manager.spawn(app.handle(), notice).await;
        assert!(matches!(result, Err(AppError::Agent(s)) if s.contains("独立任务引擎")));
        assert!(!state.agent_tasks.read().contains_key("independent-notice"));
        assert_eq!(jobs.pending_job_notices(&chat.id)[0].job_id, job.job_id);
        let rows = db.load_messages(&chat.id).unwrap();
        let roles: Vec<_> = rows.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant"]);
        assert!(model.requests().is_empty());

        let plain = db.create_conversation("engine", "普通唤醒").unwrap();
        let mut notice = main_spec("ordinary-notice", &plain.id, "普通作业告知");
        notice.prompt_origin = PromptOrigin::JobNotice;
        let handle = manager.spawn(app.handle(), notice).await.unwrap();
        let reply = timeout(DEADLINE, handle.join()).await.unwrap();
        assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
        assert_eq!(model.requests().len(), 1);
    });
}
