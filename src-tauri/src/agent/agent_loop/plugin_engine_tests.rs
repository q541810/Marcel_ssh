//! 对话组合 → 任务引擎 → 用户确认 → 原有执行循环。仅脚本模型、回环 SSH 和临时库。
use super::*;
use crate::commands::agent_lifecycle;
use crate::plugins::{test_javascript_bundle, ENGINE_REPLY_TEXT, ENGINE_USER_TEXT};

#[path = "plugin_engine_results_tests.rs"]
mod results;

const OWNER: &str = "scripted.engine";
const INSERT: &str = "改为只汇总，不再继续";
const FIRST: &str = "答复一🌻";
const CHECK: &str = "仅供首轮参考";
const WRAP: &str = "仅供末轮参考";
const PRIVATE: &str = "仅限引擎状态";
const REASON: &str = "要核实一项结果";
const MASKED_REPLY: &str = "Authorization: Bearer test-only";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Case {
    Unselected,
    Notice,
    Conflict,
    MissingStep,
    Restricted,
    Complete,
    UserOnly,
    ReplyOnly,
    Hidden,
    Truncated,
    Overflow,
    Continue,
    Delegate,
    Interrupted,
    Rejected,
    Revoked,
    TextRevoked,
    Cancelled,
    MissingReply,
}

use Case::*;

const CASES: [Case; 19] = [
    Unselected,
    Notice,
    Conflict,
    MissingStep,
    Restricted,
    Complete,
    UserOnly,
    ReplyOnly,
    Hidden,
    Truncated,
    Overflow,
    Continue,
    Delegate,
    Interrupted,
    Rejected,
    Revoked,
    TextRevoked,
    Cancelled,
    MissingReply,
];

impl Case {
    fn requests(self) -> usize {
        match self {
            Conflict | MissingStep | Restricted => 0,
            Overflow | Interrupted => 3,
            Continue => 2,
            _ => 1,
        }
    }

    fn approvals(self) -> &'static [&'static str] {
        match self {
            Continue => &["continueTask", "tool"],
            Interrupted | Rejected | Revoked | TextRevoked | Cancelled => &["continueTask"],
            Delegate => &["subtask"],
            _ => &[],
        }
    }
}

// 声明一个只返回固定动作的测试函数。对收到的信息作断言，接收意外字段时令本轮失败。
async fn fixture(host: &PluginManager, case: Case, index: usize) -> Installed {
    let source = r#"
        export function run(op, raw) {
            const check = ok => { if (!ok) throw Error() };
            const input = JSON.parse(raw).input;
            check(!('toolResults' in input) && !('independent' in input));
            if (op === 2) {
                check(!('userText' in input) && !('replyText' in input));
                return {result:test === 'Conflict' ? {model:true} : {}};
            }
            if (op === 3) return {result:{tools:[]}};
            if (op === 4) {
                check(input.text === '运行一次检查并报告结果');
                return {result:{text:'改写后的问题'}};
            }
            check(op === 1 && input.event === 'agentEngine');
            const {phase, from, state, round, previousTools} = input;
            const both = ['Continue','Interrupted','Delegate','TextRevoked','Hidden','Truncated'].includes(test);
            const user = (both || test === 'UserOnly') && phase === 'round';
            const reply = (both || test === 'ReplyOnly') && phase === 'reply';
            check(('userText' in input) === user && ('replyText' in input) === reply);
            check(!raw.includes('不交给引擎') && !raw.includes('需要更多信息') && !raw.includes('子任务的独立指令'));
            if (test === 'Truncated') {
                const prefix = user ? input.userText : input.replyText;
                check(input.truncated === true && prefix.length > 0 && prefix.length < 20000);
                check('问题🌻'.repeat(5000).startsWith(prefix) && !prefix.includes('�'));
                if (reply) check(input.characters === 15000);
            } else {
                check(!('truncated' in input));
                if (user) check(input.userText === (test === 'UserOnly' ? '改写后的问题' :
                    test === 'Hidden' ? '[已隐藏]' : test === 'Interrupted' && round === 3 ?
                    '改为只汇总，不再继续' : '运行一次检查并报告结果'));
                if (reply) check(input.replyText === (test === 'Hidden' ? '[已隐藏]' :
                    round === 3 ? '检查结果是 harness-probe。' : '答复一🌻'));
            }
            if (phase === 'reply') {
                check(Object.keys(input).filter(k=>!['replyText','truncated'].includes(k)).sort().join() ===
                    'canContinue,characters,event,maxRounds,mode,phase,round,state');
                check(input.canContinue);
                if (test === 'Hidden' || test === 'Truncated') return {result:{complete:true}};
                if (test === 'Overflow') {
                    check(round === 2 && state.private === '仅限引擎状态');
                    return {result:{complete:true}};
                }
                if (round === 3) {
                    check((test === 'Continue' || test === 'Interrupted') && state.step === 3);
                    return {result:{complete:true}};
                }
                check(round === 1 && input.characters === 4 && state.private === '仅限引擎状态');
                if (test === 'MissingReply') return {result:{}};
                if (['Complete','UserOnly','ReplyOnly'].includes(test)) return {result:{complete:true}};
                return {result:{continue:'要核实一项结果', state:{step:2}}};
            }
            check(phase === 'round' && input.mode === 'auto');
            if (round === 1) {
                check(from === 'start' && !previousTools.length && !Object.keys(state).length);
                if (['Unselected','Notice','MissingStep'].includes(test)) return {result:{}};
                if (test === 'Restricted') return {result:{next:{tool:{name:'job_list',arguments:{}}}}};
                if (test === 'Delegate') {
                    check(input.canDelegate);
                    return {result:{next:{subtask:{description:'核对记录',prompt:'子任务的独立指令'}},state:{kind:'delegated'}}};
                }
                return {result:{next:{model:true},state:{private:'仅限引擎状态'},context:'仅供首轮参考'}};
            }
            if (round === 2 && test === 'Continue') {
                check(from === 'reply' && !previousTools.length && state.step === 2 && !state.private);
                check(input.canCallTool && input.tools.includes('job_list'));
                return {result:{next:{tool:{name:'job_list',arguments:{status:'running'}}}}};
            }
            check(from === 'tools' && previousTools.length === 1);
            const feedback = previousTools[0];
            check(Object.keys(feedback).sort().join() === 'blocked,handedBack,success,timedOut,tool');
            check(feedback.success && !feedback.blocked && !feedback.timedOut);
            if (test === 'Delegate') {
                check(round === 2 && state.kind === 'delegated' && feedback.tool === 'subagent' && feedback.handedBack);
                return {result:{next:{finish:'子任务已交回'}}};
            }
            if (test === 'Interrupted') check(Object.keys(state).length === 0);
            else check(test === 'Continue' && state.step === 2);
            check(round === 3 && feedback.tool === 'job_list' && !feedback.handedBack);
            return {result:{next:{model:true},state:{step:3},context:'仅供末轮参考'}};
        }
    "#;
    let mut hooks = vec![json!({"event":"agentEngine","op":1})];
    let mut grants = vec!["hook:agentEngine"];
    if matches!(case, Conflict | UserOnly) {
        hooks.push(json!({"event":"agentDriver","op":2}));
        grants.push("hook:agentDriver");
    }
    if matches!(case, UserOnly | ReplyOnly) {
        hooks.push(json!({"event":"userMessage","op":4}));
        grants.push("hook:userMessage");
    }
    if case == Restricted {
        hooks.push(json!({"event":"agentMode","op":3}));
        grants.push("hook:agentMode");
    }
    let bytes = test_javascript_bundle(
        OWNER,
        &format!("1.0.{index}"),
        &format!("const test = '{case:?}';{source}"),
        |m| {
            m["services"] = json!({"hooks":hooks});
            m["permissions"]["required"] = json!(grants);
            m["permissions"]["optional"] = json!([ENGINE_USER_TEXT, ENGINE_REPLY_TEXT]);
            if case == Truncated {
                m["bufferBytes"] = json!(8192);
            }
        },
    );
    match case {
        UserOnly => grants.push(ENGINE_USER_TEXT),
        ReplyOnly => grants.push(ENGINE_REPLY_TEXT),
        Continue | Interrupted | Delegate | Hidden | Truncated | TextRevoked | Unselected
        | Notice => {
            grants.extend([ENGINE_USER_TEXT, ENGINE_REPLY_TEXT]);
        }
        _ => {}
    }
    install(host, bytes, &grants).await
}

/// 请求超长 → 用原始历史生成摘要 → 重试同一步。不应重新决策、泄漏或丢失参考。
fn overflow_script() -> [ModelStep; 3] {
    let request = |retry: bool| ModelStep {
        label: "任务引擎压缩重试",
        error_status: if retry { None } else { Some(400) },
        abort_stream: false,
        check: Box::new(move |request| {
            let wire = request.to_string();
            require(
                wire.matches(CHECK).count() == 1
                    && !wire.contains(PRIVATE)
                    && wire.contains(PROMPT),
                "重试时应只带一次原始参考和当前指令",
            )?;
            require(
                wire.contains(SUMMARY_MARKER) == retry && wire.contains(FILLER_MARKER) != retry,
                "重试请求应以摘要取代旧历史",
            )
        }),
        frames: if retry {
            text_frames(FINAL_TEXT)
        } else {
            vec![json!("context_length_exceeded")]
        },
    };
    [
        request(false),
        ModelStep {
            label: "引擎上下文不得进入摘要",
            check: Box::new(|request| {
                let wire = request.to_string();
                require(
                    wire.contains(FILLER_MARKER)
                        && !wire.contains(CHECK)
                        && !wire.contains(PRIVATE),
                    "摘要请求包含临时内容或缺失原始历史",
                )
            }),
            frames: summary_frames(),
            error_status: None,
            abort_stream: false,
        },
        request(true),
    ]
}

#[test]
fn scripted_production_loop_plugin_engine() {
    let mut script = vec![];
    for case in CASES {
        if case == Overflow {
            script.extend(overflow_script());
            continue;
        }
        for index in 0..case.requests() {
            let first = index == 0 && !matches!(case, Unselected | Notice | Delegate);
            script.push(ModelStep {
                label: "任务引擎",
                error_status: None,
                abort_stream: false,
                check: Box::new(move |request| {
                    let text = request.to_string();
                    require(
                        !text.contains(PRIVATE) && !text.contains(REASON),
                        "状态或审批原因泄漏",
                    )?;
                    require(text.contains(CHECK) == first, "首轮参考应只在当次有效")?;
                    require(
                        text.contains(WRAP)
                            == ((index == 1 && case == Continue)
                                || (index == 2 && case == Interrupted)),
                        "末轮参考错误",
                    )?;
                    if matches!(case, UserOnly | ReplyOnly) {
                        require(
                            text.contains("改写后的问题")
                                && text.contains("不交给引擎的附件")
                                && !text.contains(PROMPT),
                            "只对引擎隐藏附件，不应改动模型输入或回退到改写前的正文",
                        )?;
                    }
                    if case == Delegate {
                        return require(
                            text.contains("子任务的独立指令") && !text.contains(PROMPT),
                            "子任务范围不符",
                        );
                    }
                    let messages = main_request_messages(request)?;
                    if index == 1 {
                        require(text.contains(FIRST), "首轮回答应保留")?;
                        require(
                            messages.iter().any(|m| is_stamped_prompt(m, INSERT))
                                == (case == Interrupted),
                            "插话处理错误",
                        )?;
                        require(
                            messages.iter().any(|m| m["role"] == "tool") == (case == Continue),
                            "工具执行或插话打断错误",
                        )?;
                    }
                    Ok(())
                }),
                frames: if case == Delegate {
                    tool_call_frames(
                        "return-to-engine",
                        "hand_back",
                        &json!({"report":"需要更多信息"}),
                    )
                } else if case == Interrupted && index == 1 {
                    tool_call_frames(
                        "after-interjection",
                        "job_list",
                        &json!({"status":"running"}),
                    )
                } else if case == ReplyOnly {
                    let mut frames =
                        text_frames(&format!("<think>不交给引擎的思考</think>{FIRST}"));
                    frames[0]["choices"][0]["delta"]["reasoning_content"] =
                        json!("不交给引擎的推理");
                    frames
                } else if case == Hidden {
                    text_frames(MASKED_REPLY)
                } else if case == Truncated {
                    text_frames(&"问题🌻".repeat(5000))
                } else {
                    text_frames(if first { FIRST } else { FINAL_TEXT })
                },
            });
        }
    }
    with_plugins(script, exercise);
}

/// 等回环模型收到请求，再只撤销读取答复的授权。宿主应在交付正文之前
/// 停下这次请求，旧引擎不能拿答复做决定，也不能借旧授权发起追加轮。
#[test]
fn scripted_production_loop_plugin_engine_revoked_while_waiting_for_reply() {
    let received = Arc::new(tokio::sync::Notify::new());
    let signal = received.clone();
    let step = ModelStep {
        label: "请求期间撤销读取回复的权限",
        check: Box::new(move |request| {
            require(
                request.to_string().contains(CHECK),
                "任务引擎未参与该轮请求",
            )?;
            signal.notify_one();
            Ok(())
        }),
        frames: text_frames(FIRST),
        error_status: None,
        abort_stream: false,
    };
    with_plugins(vec![step], async move |app, state, plugins, model| {
        let plugin = fixture(plugins, TextRevoked, 0).await;
        let id = "engine-reply-in-flight";
        let chat = state
            .conversation_db
            .create_conversation("test-connection", id)
            .unwrap();
        select_controls(plugins, &chat.id, &plugin).await;
        let gate = Arc::new(tokio::sync::Barrier::new(2));
        model.script.lock().concurrency_gate = Some((|_| true, gate.clone()));
        let (listener, approvals) = capture_approvals(app);
        let manager = AgentManager::new(state.clone());
        let task = manager
            .spawn(app.handle(), main_spec(id, &chat.id, PROMPT))
            .await
            .unwrap();
        timeout(DEADLINE, received.notified()).await.unwrap();
        let updated = plugins
            .change(
                OWNER.into(),
                plugin.revision.clone(),
                Change::Permissions,
                vec!["hook:agentEngine".into(), ENGINE_USER_TEXT.into()],
                "revoke-reply".into(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_ne!(plugin.revision, updated.revision);
        timeout(DEADLINE, gate.wait()).await.unwrap();
        assert!(timeout(DEADLINE, task.join()).await.unwrap().is_none());
        assert!(approvals.is_empty());
        assert_eq!(model.requests().len(), 1);
        let rows = state.conversation_db.load_messages(&chat.id).unwrap();
        assert!(rows.iter().all(|row| !row.content.contains(FIRST)));
        let tasks = state.agent_tasks.read();
        let task = &tasks[id];
        assert_eq!(task.status, AgentStatus::Failed);
        // guard_controls 在等待模型响应期间就会撤销旧请求，早于引擎的正文回调。
        assert!(
            task.failure
                .as_deref()
                .is_some_and(|reason| reason.contains("插件授权已变化或无法复核，已停止本次请求")),
            "{:?}",
            task.failure
        );
        app.unlisten(listener);
    });
}

async fn exercise(app: &App, state: &AppState, plugins: &PluginManager, model: &ScriptedModel) {
    let manager = AgentManager::new(state.clone());
    let events = crate::record_test_events(app.handle());
    let (listener, mut approvals) = capture_approvals(app);
    let session = "engine-session";
    let (_, channels, commands) = state
        .ssh_manager
        .register_exec_loopback_session(session, None)
        .await;
    let connection = state.ssh_manager.get_connection_id(session).await.unwrap();
    let db = &state.conversation_db;
    for (index, case) in CASES.into_iter().enumerate() {
        let id = format!("engine-{index}");
        let chat = db.create_conversation(&connection, &id).unwrap();
        let plugin = fixture(plugins, case, index).await;
        if case != Unselected {
            select_controls(plugins, &chat.id, &plugin).await;
        }
        let before = model.requests().len();
        let mut spec = main_spec(&id, &chat.id, PROMPT);
        spec.session_id = session.into();
        if case == Notice {
            spec.prompt_origin = PromptOrigin::JobNotice;
        }
        if matches!(case, UserOnly | ReplyOnly) {
            spec.prompt = Some(format!(
                "{PROMPT}\n\n===== 文件名: test =====\n不交给引擎的附件"
            ));
            spec.user_input = Some(json!({
                "version":1,"text":PROMPT,
                "textAttachments":[{"id":"1","name":"test","content":"不交给引擎的附件"}]
            }));
        }
        if case == Hidden {
            spec.prompt = Some("password=test-only".into());
        }
        if case == Truncated {
            spec.prompt = Some("问题🌻".repeat(5000));
        }
        if case == Overflow {
            use crate::agent::task::TurnState;
            let user = db
                .save_message(
                    &chat.id,
                    "user",
                    &compact_long_prompt(),
                    "2026-01-01T00:00:00Z",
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
                "2026-01-01T00:00:01Z",
                None,
                None,
            )
            .unwrap();
            let before = db.load_messages(&chat.id).unwrap();
            spec.history = db
                .resolve_llm_history(&chat.id, &snapshot_from_rows(&before))
                .unwrap();
        }
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        for &action in case.approvals() {
            let event = while_running(&mut task, &mut approvals, model, "引擎确认").await;
            let approval = &event["approval"];
            assert_eq!(event["taskId"], id);
            assert_eq!(approval["toolName"], "plugin__workflow");
            assert_eq!(approval["metadata"]["pluginId"], OWNER);
            assert_eq!(approval["metadata"]["action"], action);
            assert_eq!(approval["metadata"]["auto"], true);
            assert!(!event.to_string().contains(PRIVATE));
            assert_eq!(
                model.requests().len(),
                before + usize::from(case != Delegate)
            );
            if action == "continueTask" {
                assert_eq!(approval["arguments"]["reason"], REASON);
                assert_eq!(
                    db.load_messages(&chat.id).unwrap().last().unwrap().content,
                    FIRST
                );
            }
            if action == "tool" {
                assert_eq!(approval["arguments"]["name"], "job_list");
            }
            let call = approval["toolCallId"].as_str().unwrap().to_owned();
            if case == Interrupted {
                assert!(agent_lifecycle::agent_request_interjection(
                    app.state::<AppState>(),
                    id.clone(),
                    chat.id.clone(),
                    "engine-interrupt".into(),
                    INSERT.into(),
                    None,
                    vec![]
                )
                .await
                .unwrap());
            }
            match case {
                Cancelled => {
                    stop_task_cascade(app.handle(), state, &id).await;
                }
                Rejected => agent_lifecycle::agent_reject_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.clone(),
                    call,
                    Some(REJECT.into()),
                )
                .await
                .unwrap(),
                Revoked | TextRevoked => {
                    let (change, grants) = if case == TextRevoked {
                        (Change::Permissions, vec!["hook:agentEngine".to_owned()])
                    } else {
                        (Change::Disable, vec![])
                    };
                    plugins
                        .change(
                            OWNER.into(),
                            plugin.revision.clone(),
                            change,
                            grants,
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
        model.assert_no_errors();
        assert!(approvals.is_empty(), "{case:?} 有多余审批");
        assert_eq!(
            events_contain(
                &events.lock(),
                &format!("agent://stream/{id}"),
                "pluginEngineContinued"
            ),
            matches!(case, Continue | Interrupted),
            "{case:?} 应只在确认后开始新回复"
        );
        assert_eq!(model.requests().len() - before, case.requests(), "{case:?}");
        let rows = db.load_messages(&chat.id).unwrap();
        if case == Overflow {
            assert!(rows
                .iter()
                .any(|m| m.role == "system" && m.content.contains(SUMMARY_MARKER)));
        }
        assert!(rows.iter().all(|row| [PRIVATE, REASON, CHECK, WRAP]
            .iter()
            .all(|&s| !row.content.contains(s))));
        let tasks = state.agent_tasks.read();
        let task = &tasks[&id];
        match case {
            Conflict | Restricted | MissingStep | MissingReply | Revoked | TextRevoked => {
                assert_eq!(task.status, AgentStatus::Failed, "{case:?}");
                assert!(reply.is_none());
                if case == Conflict {
                    assert!(task.failure.as_deref().unwrap().contains("多个插件"));
                }
            }
            Rejected | Cancelled => {
                assert_eq!(task.status, AgentStatus::Cancelled);
                assert!(reply.is_none());
            }
            Delegate => {
                let answer = reply.unwrap();
                assert!(answer.contains(OWNER) && answer.contains("子任务已交回"));
            }
            _ => {
                assert_eq!(
                    task.status,
                    AgentStatus::Completed,
                    "{case:?} {:?}",
                    task.failure
                );
                let full_text;
                let expected = match case {
                    Complete | UserOnly | ReplyOnly => FIRST,
                    Hidden => MASKED_REPLY,
                    Truncated => {
                        full_text = "问题🌻".repeat(5000);
                        &full_text
                    }
                    _ => FINAL_TEXT,
                };
                assert_eq!(reply.as_deref(), Some(expected));
            }
        }
        if matches!(
            case,
            Rejected | Revoked | TextRevoked | Cancelled | MissingReply
        ) {
            assert_eq!(
                rows.last().unwrap().content,
                FIRST,
                "中断不能抹去已显示的答复"
            );
        }
    }
    assert!(channels.is_empty() && commands.is_empty());
    app.unlisten(listener);
}
