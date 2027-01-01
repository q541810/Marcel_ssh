//! 在真实任务循环里跑团队派发。只使用模拟连接、脚本模型和测试目录。
use super::*;
use crate::commands::agent_lifecycle;

const OWNER: &str = "scripted.team";
const INSERT: &str = "插话改为只阅读上面的内容";
const STEPS: [(&str, &str, i32); 3] = [
    ("甲角色", "甲的高优先级工作", 10),
    ("乙角色", "乙的同优先级工作", 10),
    ("甲角色", "甲的低优先级工作", -1),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Complete,
    HandBack,
    FirstSuccess,
    GatewayTimeout,
    RequestTimeout,
    ContinueAfterFailure,
    RejectSecond,
    RevokeSecond,
    Interject,
    Conflict,
    Unselected,
}

use Case::*;

const CASES: [Case; 11] = [
    Complete,
    HandBack,
    FirstSuccess,
    GatewayTimeout,
    RequestTimeout,
    ContinueAfterFailure,
    RejectSecond,
    RevokeSecond,
    Interject,
    Conflict,
    Unselected,
];

impl Case {
    fn children(self) -> usize {
        match self {
            Complete => 3,
            ContinueAfterFailure => 2,
            HandBack | FirstSuccess | RejectSecond | RevokeSecond | GatewayTimeout
            | RequestTimeout => 1,
            Interject | Conflict | Unselected => 0,
        }
    }

    fn approvals(self) -> usize {
        self.children() + usize::from(matches!(self, RejectSecond | RevokeSecond | Interject))
    }

    fn summary(self) -> bool {
        !matches!(self, RejectSecond | RevokeSecond | Conflict)
    }
}

async fn install_team(plugins: &PluginManager, case: Case, revision: usize) -> Installed {
    let tasks: Vec<_> = [2, 0, 1].into_iter().map(|i| {
        let (role, prompt, priority) = STEPS[i];
        json!({"role":role, "description":format!("检查 {i}"), "prompt":prompt, "priority":priority})
    }).collect();
    let body = json!({"result":{"team":{
        "roles":[
            {"name":"甲角色","instructions":"甲只看目录","tools":["list_directory"]},
            {"name":"乙角色","instructions":"乙只整理内容","tools":[]}
        ],
        "tasks":tasks,
        "stopOn":if matches!(case, FirstSuccess | RequestTimeout | ContinueAfterFailure) {"success"} else {"never"}
    }}})
    .to_string();
    let conflict = json!({"result":{"model":true}}).to_string();
    let code = format!(
        r#"(data (i32.const 8192) {body:?})
        (data (i32.const 16384) {conflict:?})
        (func (export "run") (param i32 i32) (result i32)
            local.get 0 i32.const 2 i32.eq if
                i32.const 0 i32.const 16384 i32.const {b} memory.copy i32.const {b} return
            end
            i32.const 0 i32.const 8192 i32.const {a} memory.copy i32.const {a})"#,
        a = body.len(),
        b = conflict.len()
    );
    let mut grants = vec!["hook:agentTeam"];
    let mut hooks = vec![json!({"event":"agentTeam","op":1})];
    if case == Conflict {
        grants.push("hook:agentDriver");
        hooks.push(json!({"event":"agentDriver","op":2}));
    }
    let bytes = test_plugin_bundle(OWNER, &format!("1.0.{revision}"), &code, |manifest| {
        manifest["api"] = json!("^2.8");
        manifest["actions"] = json!([]);
        manifest["services"] = json!({"hooks":hooks});
        manifest["permissions"] = json!({"required":grants,"optional":[]});
    });
    install(plugins, bytes, &grants).await
}

#[test]
fn scripted_production_loop_plugin_team_queue() {
    let mut script = Vec::new();
    for case in CASES {
        for (i, &(role, prompt, _)) in STEPS[..case.children()].iter().enumerate() {
            script.push(ModelStep {
                label: "team child",
                check: Box::new(move |request| {
                    let raw = request.to_string();
                    require(
                        raw.contains(role) && raw.contains(prompt),
                        "角色或派发顺序不符",
                    )?;
                    require(!raw.contains(PROMPT), "子任务不能拿到主任务原文")?;
                    let tools = request["tools"].as_array().ok_or("缺少子任务工具")?;
                    require(
                        tools.iter().all(|tool| {
                            let name = &tool["function"]["name"];
                            name == "hand_back" || (role == "甲角色" && name == "list_directory")
                        }),
                        "子任务获得了超出角色的工具",
                    )?;
                    require(
                        tools
                            .iter()
                            .any(|tool| tool["function"]["name"] == "hand_back"),
                        "所有角色都能交回结果",
                    )
                }),
                frames: if case == HandBack {
                    tool_call_frames(
                        "return-to-main",
                        "hand_back",
                        &json!({"report":"需要确认重要变更"}),
                    )
                } else {
                    text_frames(FINAL_TEXT)
                },
                // 服务端响应正文不含任何超时字样。两种续派策略遇到超时都不能再审批，
                // 普通失败则必须按 success 策略继续，直到下一角色成功。
                error_status: match (i, case) {
                    (0, GatewayTimeout) => Some(504),
                    (0, RequestTimeout) => Some(408),
                    (0, ContinueAfterFailure) => Some(500),
                    _ => None,
                },
                abort_stream: false,
            });
        }
        if case.summary() {
            script.push(ModelStep {
                label: "team summary",
                check: Box::new(move |request| {
                    let messages = main_request_messages(request)?;
                    require(
                        messages.iter().any(|m| is_stamped_prompt(m, PROMPT)),
                        "缺少主任务输入",
                    )?;
                    require(
                        messages.iter().any(|m| is_stamped_prompt(m, INSERT))
                            == (case == Interject),
                        "插话与撤回状态错误",
                    )?;
                    let raw = request.to_string();
                    if case == HandBack {
                        require(raw.contains("需要确认重要变更"), "交回内容必须交给主模型")?;
                    }
                    for (_, prompt, _) in &STEPS[case.approvals()..] {
                        require(!raw.contains(*prompt), "队尾指令不得提前进入主模型历史")?;
                    }
                    Ok(())
                }),
                frames: text_frames(FINAL_TEXT),
                error_status: None,
                abort_stream: false,
            });
        }
    }
    with_plugins(script, exercise);
}

async fn exercise(app: &App, state: &AppState, plugins: &PluginManager, model: &ScriptedModel) {
    let manager = AgentManager::new(state.clone());
    let (listener, mut approvals) = capture_approvals(app);
    let session = "team-session";
    let (_, channels, commands) = state
        .ssh_manager
        .register_exec_loopback_session(session, None)
        .await;
    let connection = state.ssh_manager.get_connection_id(session).await.unwrap();
    for (index, case) in CASES.into_iter().enumerate() {
        let id = format!("team-{index}");
        let chat = state
            .conversation_db
            .create_conversation(&connection, &id)
            .unwrap();
        let plugin = install_team(plugins, case, index).await;
        if case != Unselected {
            select_controls(plugins, &chat.id, &plugin).await;
        }
        let before = model.requests().len();
        let mut spec = main_spec(&id, &chat.id, PROMPT);
        spec.session_id = session.into();
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        for (i, &(role, prompt, priority)) in STEPS[..case.approvals()].iter().enumerate() {
            let event = while_running(&mut task, &mut approvals, model, "团队角色审批").await;
            let approval = &event["approval"];
            assert_eq!(event["taskId"], id);
            assert_eq!(approval["toolName"], "plugin__workflow");
            assert_eq!(approval["metadata"]["pluginId"], OWNER);
            assert_eq!(approval["metadata"]["action"], "subtask");
            assert_eq!(approval["arguments"]["role"]["name"], role);
            assert_eq!(approval["arguments"]["prompt"], prompt);
            assert_eq!(approval["arguments"]["mode"], "plan");
            assert_eq!(approval["arguments"]["team"]["position"], i + 1);
            assert_eq!(approval["arguments"]["team"]["total"], 3);
            assert_eq!(approval["arguments"]["team"]["priority"], priority);
            assert_eq!(model.requests().len(), before + i, "批准前不调用模型");
            let call = approval["toolCallId"].as_str().unwrap().to_owned();
            if i == 0 && matches!(case, Interject | Complete) {
                let receipt = format!("new-{index}");
                assert!(agent_lifecycle::agent_request_interjection(
                    app.state::<AppState>(),
                    id.clone(),
                    chat.id.clone(),
                    receipt.clone(),
                    INSERT.to_owned(),
                    None,
                    vec![]
                )
                .await
                .unwrap());
                if case == Complete {
                    assert!(agent_lifecycle::agent_change_interjection(
                        app.handle().clone(),
                        app.state::<AppState>(),
                        id.clone(),
                        receipt,
                        false
                    )
                    .await
                    .unwrap());
                }
            }
            match (i, case) {
                (1, RevokeSecond) => {
                    plugins
                        .change(
                            OWNER.into(),
                            plugin.revision.clone(),
                            Change::Disable,
                            vec![],
                            uuid::Uuid::new_v4().to_string(),
                        )
                        .await
                        .unwrap();
                }
                (1, RejectSecond) => agent_lifecycle::agent_reject_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.clone(),
                    call,
                    Some(REJECT.into()),
                )
                .await
                .unwrap(),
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
        let result = timeout(DEADLINE, task).await.expect("团队流程未结束");
        model.assert_no_errors();
        assert!(approvals.is_empty(), "{case:?} 多发起了审批");
        assert_eq!(
            result.as_deref(),
            case.summary().then_some(FINAL_TEXT),
            "{case:?}"
        );
        assert_eq!(
            model.requests().len() - before,
            case.children() + usize::from(case.summary())
        );
        let tasks = state.agent_tasks.read();
        match case {
            RejectSecond => assert_eq!(tasks[&id].status, AgentStatus::Cancelled),
            RevokeSecond | Conflict => assert_eq!(tasks[&id].status, AgentStatus::Failed),
            _ => assert_eq!(tasks[&id].status, AgentStatus::Completed),
        }
        if case == Conflict {
            assert!(tasks[&id].failure.as_deref().unwrap().contains("多个插件"));
        }
    }
    assert!(commands.is_empty() && channels.is_empty());
    app.unlisten(listener);
}
