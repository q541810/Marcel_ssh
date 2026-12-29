//! 从用户发送走完一轮，分别在输入、模型请求、工具执行三个位置拦截。
//! 真正发给插件的每一份输入都由 WASM 经回环上报，避免拿内部快照替代观察。
use super::*;

const SECRET: &str = "脚本原文中的私密数字-172983";
const REDACTED: &str = "已隐去数字，请查询额度。";
const CONTEXT: &str = "仅本次模型请求可用的提示-5680";
const ATTACHMENT: &str = "\n\n===== 文件名: example.log =====\n附件不能被传给钩子";
const BLOCKED: &str = "此次查询不符合本机设置";
const HOOKS: [(&str, u32); 5] = [
    ("userMessage", 11),
    ("beforeModel", 12),
    ("beforeTool", 13),
    ("afterTool", 14),
    ("taskFinished", 15),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Case {
    InvalidRewrite,
    RefuseModel,
    HumanReject,
    RefuseTool,
    InvalidToolOverride,
    Success,
}
use Case::*;

const CASES: [(&str, Case); 6] = [
    ("hook-invalid-text", InvalidRewrite),
    ("hook-no-model", RefuseModel),
    ("hook-human-denied", HumanReject),
    ("hook-no-tool", RefuseTool),
    ("hook-invalid-tool", InvalidToolOverride),
    ("hook-success", Success),
];

async fn install_hooks(plugins: &PluginManager, endpoint: &str, case: Case, revision: usize) {
    let mut replies = vec![(10, json!({"text":ANSWER}))];
    let mut grants = vec!["network:probe".to_owned(), "tool:lookup".to_owned()];
    let mut hooks = Vec::new();
    for (event, op) in HOOKS {
        grants.push(format!("hook:{event}"));
        hooks.push(json!({"event":event,"op":op}));
        let reply = match (event, case) {
            ("userMessage", InvalidRewrite) => json!({"text":[SECRET]}),
            ("userMessage", _) => json!({"text":REDACTED}),
            ("beforeModel", RefuseModel) | ("beforeTool", RefuseTool) => json!({"deny":BLOCKED}),
            ("beforeModel", _) => json!({"context":CONTEXT}),
            ("beforeTool", InvalidToolOverride) => json!({"arguments":{"query":SECRET}}),
            _ => json!({}),
        };
        replies.push((op, reply));
    }
    let bundle = test_plugin_bundle(
        PLUGIN,
        &format!("1.0.{revision}"),
        &probe_wat(&replies),
        |m| {
            m["api"] = json!("^2.3");
            m["actions"] = json!([]);
            m["permissions"] = json!({"required":grants,"optional":[]});
            m["services"] = json!({
                "hooks":hooks,
                "routes":[{"id":"probe","name":"接收输入","method":"POST","endpoint":endpoint}],
                "tools":[{"id":TOOL,"name":"查询","description":"查询额度", "op":10,
                    "parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}]
            });
        },
    );
    let granted: Vec<_> = grants.iter().map(String::as_str).collect();
    install(plugins, bundle, &granted).await;
}

fn model_steps() -> Vec<ModelStep> {
    let name = plugin_tool_name(PLUGIN, TOOL);
    let mut steps = Vec::new();
    for (id, case) in CASES {
        if matches!(case, InvalidRewrite | RefuseModel) {
            continue;
        }
        for frames in [
            tool_call_frames(id, &name, &json!({"query":id})),
            text_frames(FINAL_TEXT),
        ] {
            steps.push(ModelStep {
                label: id,
                frames,
                error_status: None,
                abort_stream: false,
                check: Box::new(|request| {
                    let messages = main_request_messages(request)?;
                    let raw = request.to_string();
                    require(!raw.contains(SECRET), "原文或未经允许的替换参数泄漏给模型")?;
                    require(raw.contains(REDACTED), "模型应拿到改写正文")?;
                    require(raw.contains("附件不能被传给钩子"), "改写正文时不应丢弃附件")?;
                    let context: Vec<_> = messages
                        .iter()
                        .filter(|m| m.to_string().contains(CONTEXT))
                        .collect();
                    require(
                        context.len() == 1 && context[0]["role"] == "user",
                        "临时资料只追加一次且不能提升为系统指令",
                    )
                }),
            });
        }
    }
    steps
}

#[test]
fn scripted_production_loop_plugin_hooks() {
    with_plugins(model_steps(), exercise_hooks);
}

async fn exercise_hooks(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", listener.local_addr().unwrap());
    let (tx, mut observed) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            let _ = tx.send(body["input"].clone());
            async { Json(json!({"ok":true})) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let db = &state.conversation_db;
    let manager = AgentManager::new(state.clone());
    let events = crate::record_test_events(app.handle());
    let (listener, mut approvals) = capture_approvals(app);
    let name = plugin_tool_name(PLUGIN, TOOL);

    for (revision, (id, case)) in CASES.into_iter().enumerate() {
        install_hooks(plugins, &endpoint, case, revision).await;
        let stream = format!("agent://stream/{id}");
        let chat = db.create_conversation("scripted-connection", id).unwrap();
        let mut spec = main_spec(id, &chat.id, &format!("{SECRET}{ATTACHMENT}"));
        spec.mode = AgentMode::Agent;
        spec.user_input = Some(json!({"version":1,"text":SECRET,"textAttachments":[
            {"id":"a","name":"example.log","content":"附件不能被传给钩子"}
        ]}));
        let count = model.requests().len();
        let mut task = Box::pin(manager.spawn(app.handle(), spec).await.unwrap().join());
        let blocked = matches!(case, InvalidRewrite | RefuseModel);
        let next = async |rx: &mut mpsc::UnboundedReceiver<Value>| {
            timeout(DEADLINE, rx.recv())
                .await
                .expect("等待钩子回调")
                .unwrap()
        };
        assert_eq!(
            next(&mut observed).await,
            json!({"event":"userMessage","text":SECRET})
        );
        let before = json!({"event":"beforeModel","text":REDACTED});
        if case != InvalidRewrite {
            assert_eq!(next(&mut observed).await, before);
        }
        if !blocked {
            let approval = while_running(&mut task, &mut approvals, model, "工具审批").await;
            assert_eq!(approval["approval"]["toolCallId"], id);
            assert!(observed.is_empty(), "人工审批完成前不应执行 beforeTool");
            if case == HumanReject {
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
                approve(app, id).await;
            }
        }
        let reply = timeout(DEADLINE, task).await.unwrap();
        model.assert_no_errors();
        let rows = db.load_messages(&chat.id).unwrap();
        let changes: Vec<_> = events
            .lock()
            .iter()
            .filter(|e| e["event"] == stream && e["data"]["type"] == "pluginUserMessage")
            .map(|e| e["data"].clone())
            .collect();
        assert_eq!(changes.len(), 1, "{case:?}");
        assert_eq!(changes[0]["conversationId"], chat.id);
        if case == InvalidRewrite {
            assert!(changes[0]["text"].is_null() && rows.is_empty());
        } else {
            assert_eq!(changes[0]["text"], REDACTED);
            assert_eq!(rows[0].content, format!("{REDACTED}{ATTACHMENT}"));
            let metadata: Value =
                serde_json::from_str(rows[0].user_input_json.as_deref().unwrap()).unwrap();
            assert_eq!(metadata["text"], REDACTED);
            assert_eq!(metadata["pluginRewritten"], true);
            assert!(!metadata.to_string().contains(SECRET));
        }
        assert!(rows
            .iter()
            .all(|row| !row.content.contains(CONTEXT) && !row.content.contains(SECRET)));
        if blocked {
            assert!(reply.is_none());
            assert_eq!(state.agent_tasks.read()[id].status, AgentStatus::Failed);
            assert_eq!(model.requests().len(), count, "拦截后不能启动模型请求");
            assert!(events_contain(&events.lock(), &stream, "error"));
        } else {
            assert_eq!(reply.as_deref(), Some(FINAL_TEXT));
            let row = rows.iter().find(|m| m.role == "tool").unwrap();
            let saved: Value =
                serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
            assert_eq!(
                saved["success"],
                case == Success,
                "{case:?}: {}",
                row.content
            );
            assert_eq!(saved["blocked"], case != Success);
            assert_eq!(row.content.contains(ANSWER), case == Success);
            if case == RefuseTool {
                assert!(row.content.contains(BLOCKED));
            }
            if case == HumanReject {
                assert!(row.content.contains(REJECT));
            }
        }

        // afterTool 和 taskFinished 异步派送，可能晚于任务结束。以最后的回调作边界。
        let mut inputs = Vec::new();
        loop {
            let input = next(&mut observed).await;
            if input["event"] == "taskFinished" {
                assert_eq!(
                    input,
                    json!({"event":"taskFinished",
                    "status": if blocked {"failed"} else {"completed"},
                    "reply": reply.unwrap_or_default()})
                );
                break;
            }
            if input["event"] == "beforeModel" {
                assert_eq!(input, before);
            } else {
                inputs.push(input);
            }
        }
        let args = json!({"query":id});
        let mut expected = Vec::new();
        if !blocked && case != HumanReject {
            expected.push(json!({"event":"beforeTool","tool":name,"arguments":args}));
        }
        if case == Success {
            expected.push(json!({"arguments":args}));
            expected.push(json!({"event":"afterTool","tool":name,"success":true}));
        }
        assert_eq!(
            inputs, expected,
            "拦截不得触发执行或事后通知，观察钩子不得收到参数、输出和历史：{case:?}"
        );
    }
    app.unlisten(listener);
    server.abort();
}
