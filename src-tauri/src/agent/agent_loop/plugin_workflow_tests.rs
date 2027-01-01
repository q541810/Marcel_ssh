//! 仅用临时会话库、脚本模型和固定测试应答，验证流程控制在真实派发入口的边界。
use super::*;
use crate::plugins::{ExtensionTarget, HookEvent};

const FLOW: &str = "scripted.workflow";
const PROMPT_CHILD: &str = "只读检查工作目录";
const FINISH: &str = "本次检查已处理完毕";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Case {
    Unselected,
    Notice,
    Finish,
    Resume,
    Stop,
    Reject,
    Restricted,
    Unbound,
    Conflict,
    Delegate,
    DelegateAndContinue,
    RetryVeto,
    Revoke,
}

use Case::*;

async fn fixture(plugins: &PluginManager, id: &str, case: Case, revision: usize) -> Installed {
    let first = match case {
        Unselected | Notice | Finish => json!({"finish":FINISH}),
        Resume | Stop | Revoke | Conflict => json!({"pause":"需要人工核对"}),
        Reject | Restricted | Unbound | Delegate | DelegateAndContinue => {
            json!({"subtask":{"description":"查目录","prompt":PROMPT_CHILD}})
        }
        RetryVeto => json!({}),
    };
    // 固定应答的选择条件仅检查第二次工作流回调的标志。op=12 是模式筛选。
    let (needle, next) = match case {
        RetryVeto => (*b":\"retry\"", json!({"retry":false})),
        DelegateAndContinue => (*b"round\":2", json!({})),
        _ => (*b"round\":2", json!({"finish":FINISH})),
    };
    let first = json!({"result":first}).to_string();
    let next = json!({"result":next}).to_string();
    let restrict = json!({"result":{"tools":[]}}).to_string();
    let wat = format!(
        r#"(data (i32.const 8192) {first:?})
        (data (i32.const 12288) {next:?})
        (data (i32.const 16384) {restrict:?})
        (func (export "run") (param $op i32) (param $len i32) (result i32) (local $i i32)
            local.get $op i32.const 12 i32.eq if
                i32.const 0 i32.const 16384 i32.const {c} memory.copy i32.const {c} return
            end
            loop $scan
                local.get $i i64.load align=1 i64.const {test} i64.eq if
                    i32.const 0 i32.const 12288 i32.const {b} memory.copy i32.const {b} return
                end
                local.get $i i32.const 1 i32.add local.tee $i
                i32.const 8 i32.add local.get $len i32.le_u br_if $scan
            end
            i32.const 0 i32.const 8192 i32.const {a} memory.copy i32.const {a})"#,
        test = i64::from_le_bytes(needle),
        a = first.len(),
        b = next.len(),
        c = restrict.len()
    );
    let mut grants = vec!["hook:workflow"];
    let mut hooks = vec![json!({"event":"workflow","op":11})];
    if case == Restricted {
        grants.push("hook:agentMode");
        hooks.push(json!({"event":"agentMode","op":12}));
    }
    let bytes = test_plugin_bundle(id, &format!("1.0.{revision}"), &wat, |m| {
        m["api"] = json!("^2.6");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":grants,"optional":[]});
        m["services"] = json!({"hooks":hooks});
    });
    install(plugins, bytes, &grants).await
}

#[test]
fn scripted_production_loop_plugin_workflow() {
    // 两次委派各有一条子任务请求，后一次将结果送回主模型。
    let script = [
        Unselected,
        Notice,
        Resume,
        Delegate,
        Delegate,
        DelegateAndContinue,
        RetryVeto,
    ]
    .into_iter()
    .map(|case| ModelStep {
        label: "workflow",
        frames: text_frames(FINAL_TEXT),
        error_status: (case == RetryVeto).then_some(503),
        abort_stream: false,
        check: Box::new(move |request| {
            let raw = request.to_string();
            if case == Delegate {
                require(raw.contains(PROMPT_CHILD), "子任务应收到已批准的指令")?;
                require(!raw.contains(PROMPT), "不得把父任务消息转发给子任务")?;
            } else {
                let messages = main_request_messages(request)?;
                if case == DelegateAndContinue {
                    let call = messages
                        .iter()
                        .map(|m| &m["tool_calls"][0])
                        .find(|call| call["function"]["name"] == "subagent")
                        .ok_or("缺少已审批的子任务")?;
                    let id = call["id"].as_str().ok_or("缺少工具调用标识")?;
                    require(
                        tool_content(messages, id)?.contains(FINAL_TEXT),
                        "子任务结果应关联原调用",
                    )?;
                    require(
                        raw.contains(FLOW) && raw.contains(PROMPT_CHILD),
                        "主模型应可识别插件来源和委派指令",
                    )?;
                }
                require(raw.contains(PROMPT), "主任务输入已丢失")?;
                require(!raw.contains("需要人工核对"), "暂停原因不应进入模型")?;
            }
            Ok(())
        }),
    })
    .collect();
    with_plugins(script, exercise_workflow);
}

#[tokio::test]
async fn workflow_wait_rechecks_changes_from_an_independent_manager() {
    use crate::agent::hooks::{workflow::WorkflowRound, PluginHooks};
    use crate::llm::manager::{PendingRetry, RetryCause};
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let installed = fixture(&manager, FLOW, Resume, 0).await;
    select_controls(&manager, "independent", &installed).await;
    let scoped = manager.scoped_extensions("independent").await.unwrap().0;
    let targets = [(HookEvent::Workflow, ExtensionTarget::from(&installed))];
    let parent = PluginHooks::new(&scoped, std::slice::from_ref(&installed));
    let child = parent.for_child();
    assert!(parent.tracks_workflow() && !child.tracks_workflow());
    let round = WorkflowRound {
        hooks: &child,
        round: 1,
        max_rounds: 10,
        previous: &[],
    };
    let policy = round.retry_policy().expect("子任务应继承撤权检查");
    let delay = policy
        .delay(PendingRetry {
            cause: RetryCause::Request,
            attempt: 1,
            max_retries: 2,
            delay: Duration::from_millis(25),
        })
        .await
        .unwrap();
    assert_eq!(delay, Duration::from_millis(25));
    policy.recheck().await.unwrap();
    assert!(scoped
        .while_controls(&targets, async { true })
        .await
        .unwrap());
    let wait = scoped.while_controls(&targets, async {
        // 两个管理器没有共享取消队列。即使等待刚好拿到“同意”，也必须复查持久修订。
        other
            .change(
                FLOW.into(),
                installed.revision.clone(),
                Change::Disable,
                vec![],
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        true
    });
    assert!(wait.await.is_err());
    assert!(policy.recheck().await.is_err());
    assert!(scoped
        .while_controls(&targets, async {
            panic!("已失效的流程不能再次发起确认");
        })
        .await
        .is_err());
}

async fn exercise_workflow(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    let manager = AgentManager::new(state.clone());
    let db = &state.conversation_db;
    let events = crate::record_test_events(app.handle());
    let (listener, mut approvals) = capture_approvals(app);
    // 普通回环会话没有连接归属，不能建子对话。带归属的夹具也是内存回环，
    // 两个接收端仅用于断言测试全程没有执行任何命令。
    let bound = "workflow-bound-session";
    let (_connection, channels, commands) = state
        .ssh_manager
        .register_exec_loopback_session(bound, None)
        .await;
    for (index, case) in [
        Unselected,
        Notice,
        Finish,
        Resume,
        Stop,
        Reject,
        Restricted,
        Unbound,
        Delegate,
        DelegateAndContinue,
        RetryVeto,
        Conflict,
        Revoke,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("workflow-{index}");
        let stream = format!("agent://stream/{id}");
        let chat = db.create_conversation("test-connection", &id).unwrap();
        let plugin = fixture(plugins, FLOW, case, index).await;
        if case == Conflict {
            let finish = fixture(plugins, "scripted.second", Finish, 0).await;
            select_control_set(plugins, &chat.id, &[&plugin, &finish]).await;
        } else if case != Unselected {
            select_controls(plugins, &chat.id, &plugin).await;
        }
        if case == RetryVeto {
            state
                .settings
                .mutate_transient(|settings| {
                    let net = &mut settings.llm_registry.net_policy;
                    net.max_retries = 1;
                    net.retry_delay_secs = 0.0;
                    net.retry_http_statuses = "503".into();
                })
                .await;
        }
        let before = model.requests().len();
        let mut spec = main_spec(&id, &chat.id, PROMPT);
        if case != Unbound {
            spec.session_id = bound.into();
        }
        if case == Notice {
            spec.prompt_origin = PromptOrigin::JobNotice;
        }
        assert_eq!(spec.mode, AgentMode::Auto);
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        let delegated = matches!(case, Delegate | DelegateAndContinue);
        if delegated || matches!(case, Resume | Stop | Revoke | Reject) {
            let request = while_running(&mut task, &mut approvals, model, "工作流确认").await;
            let approval = &request["approval"];
            assert_eq!(request["taskId"], id);
            assert_eq!(approval["toolName"], "plugin__workflow");
            let call_id = approval["toolCallId"].as_str().unwrap();
            let subtask = delegated || case == Reject;
            assert_eq!(
                approval["metadata"],
                json!({
                    "kind":"workflowApproval", "pluginId":FLOW, "auto":true,
                    "action":if subtask { "subtask" } else { "resume" }
                })
            );
            if subtask {
                assert_eq!(
                    approval["arguments"],
                    json!({"description":"查目录","prompt":PROMPT_CHILD,"mode":"plan"})
                );
            }
            assert_eq!(model.requests().len(), before, "批准前不得启动模型");
            assert!(!events_contain(&events.lock(), &stream, "subTaskStart"));
            assert_eq!(db.load_messages(&chat.id).unwrap().len(), 1);
            match case {
                Stop => {
                    stop_task_cascade(app.handle(), state, &id).await;
                }
                Revoke => {
                    plugins
                        .change(
                            FLOW.into(),
                            plugin.revision.clone(),
                            Change::Disable,
                            vec![],
                            uuid::Uuid::new_v4().to_string(),
                        )
                        .await
                        .unwrap();
                }
                Reject => crate::commands::agent_lifecycle::agent_reject_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.clone(),
                    call_id.into(),
                    Some(REJECT.into()),
                )
                .await
                .unwrap(),
                _ => crate::commands::agent_lifecycle::agent_approve_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.clone(),
                    call_id.into(),
                )
                .await
                .unwrap(),
            }
        }
        let reply = timeout(DEADLINE, task).await.expect("工作流任务未结束");
        model.assert_no_errors();
        assert!(approvals.is_empty(), "{case:?} 未预期的额外审批");
        assert_eq!(
            state
                .agent_interaction
                .cancel_task_interactions(app.handle(), &id),
            0,
            "审批必须已从队列中移除"
        );
        let delta = model.requests().len() - before;
        let expected = match case {
            DelegateAndContinue => 2,
            Unselected | Notice | Resume | Delegate | RetryVeto => 1,
            _ => 0,
        };
        assert_eq!(delta, expected, "{case:?} 请求数错误");
        let rows = db.load_messages(&chat.id).unwrap();
        let tasks = state.agent_tasks.read();
        let status = &tasks[&id].status;
        match case {
            Unselected | Notice | Resume | DelegateAndContinue => {
                assert_eq!(reply.as_deref(), Some(FINAL_TEXT))
            }
            Stop | Reject => {
                assert_eq!(*status, AgentStatus::Cancelled, "{case:?}");
                assert_eq!(rows.len(), 1);
                assert!(reply.is_none());
            }
            Restricted | Unbound | RetryVeto | Revoke | Conflict => {
                assert_eq!(*status, AgentStatus::Failed, "{case:?}");
                assert!(reply.is_none());
                if case == Conflict {
                    assert!(tasks[&id].failure.as_deref().unwrap().contains("多个插件"));
                }
                if case == RetryVeto {
                    assert!(tasks[&id]
                        .failure
                        .as_deref()
                        .unwrap()
                        .contains("停止本轮模型重试"));
                    assert!(!events_contain(&events.lock(), &stream, "retrying"));
                }
            }
            Finish | Delegate => {
                let response = reply.unwrap();
                assert!(response.contains(FLOW) && response.contains(FINISH));
                assert_eq!(rows.last().unwrap().content, response);
                assert!(events_contain(&events.lock(), &stream, "textDelta"));
            }
        }
        assert_eq!(
            events_contain(&events.lock(), &stream, "subTaskStart"),
            delegated
        );
        if delegated {
            let saved = rows.iter().find(|row| row.role == "tool").unwrap();
            let result: Value =
                serde_json::from_str(saved.tool_calls_json.as_deref().unwrap()).unwrap();
            assert_eq!(result["name"], "subagent");
            assert_eq!(result["success"], true, "{}", saved.content);
            assert_eq!(result["arguments"]["mode"], "plan");
            assert!(saved.content.contains(FINAL_TEXT));
        }
    }
    assert!(channels.is_empty() && commands.is_empty());
    app.unlisten(listener);
}
