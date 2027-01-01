//! 经真实工具调度、显式组合和两份本机 WASM 包验证。工具原文保留在历史中，
//! 本轮模型收到署名结果，接收插件最多拿到逐项点名、由发送方公开的文字。
use super::*;

const SOURCE: &str = "scripted.source";
const PUBLIC: &str = "允许分享的可见说明";
const REPLACEMENT: &str = "本轮专用加工结果";
const NOTE: &str = "保留补充说明";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Unselected,
    OtherTool,
    Process,
    InvalidReply,
    InvalidPolicy,
    Custom,
    CustomPrivate,
}
use Case::*;

const CASES: [Case; 7] = [
    Unselected,
    OtherTool,
    Process,
    InvalidReply,
    InvalidPolicy,
    Custom,
    CustomPrivate,
];

impl Case {
    fn custom(self) -> bool {
        matches!(self, Custom | CustomPrivate)
    }

    fn name(self) -> String {
        if self.custom() {
            plugin_tool_name(SOURCE, TOOL)
        } else {
            "job_list".into()
        }
    }

    fn replaced(self) -> bool {
        matches!(self, Process | Custom)
    }
}

async fn processor(plugins: &PluginManager, endpoint: &str, case: Case, index: usize) -> Installed {
    let policy = if case == InvalidPolicy {
        json!({"retries":3})
    } else {
        json!({"timeoutMs":5000,"retries":1})
    };
    let reply = if case == InvalidReply {
        json!({"text":REPLACEMENT,"success":false})
    } else {
        json!({"text":REPLACEMENT})
    };
    let code = probe_wat(&[(10, policy), (11, reply), (12, json!({"append":NOTE}))]);
    let grants = [
        "network:probe",
        "hook:toolPolicy",
        "hook:toolOutput",
        "hook:toolResult",
    ];
    let target = match case {
        OtherTool => "web_search".into(),
        Custom | CustomPrivate => format!("plugin:{SOURCE}:{TOOL}"),
        _ => "job_list".into(),
    };
    let bundle = test_plugin_bundle(PLUGIN, &format!("1.0.{index}"), &code, |m| {
        m["api"] = json!("^2.8");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":grants,"optional":[]});
        m["services"] = json!({
            "outputTools":[target],
            "routes":[{"id":"probe","name":"本机","method":"POST","endpoint":endpoint}],
            "hooks":[{"event":"toolPolicy","op":10},{"event":"toolOutput","op":11},{"event":"toolResult","op":12}]
        });
    });
    install(plugins, bundle, &grants).await
}

async fn sender(plugins: &PluginManager, endpoint: &str, case: Case, index: usize) -> Installed {
    let mut grants = vec!["network:probe", "tool:lookup"];
    let mut reply = json!({"text":ANSWER});
    if case == Custom {
        grants.push("output.share");
        reply["publicText"] = json!(PUBLIC);
    }
    let code = probe_wat(&[(10, reply)]);
    let bytes = test_plugin_bundle(SOURCE, &format!("1.0.{index}"), &code, |m| {
        m["api"] = json!("^2.8");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":grants,"optional":[]});
        m["services"] = json!({
            "shareOutput": case == Custom,
            "routes":[{"id":"probe","name":"本机","method":"POST","endpoint":endpoint}],
            "tools":[{"id":TOOL,"name":"查询","description":"查询测试数据","op":10,
                "parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}]
        });
    });
    install(plugins, bytes, &grants).await
}

#[test]
fn scripted_production_loop_plugin_tool_pipeline() {
    let mut steps = vec![];
    for (index, case) in CASES.into_iter().enumerate() {
        let id = format!("pipeline-{index}");
        let args = if case.custom() {
            json!({"query":"不可转交"})
        } else {
            json!({"status":"running"})
        };
        steps.push(ModelStep {
            label: "query",
            frames: tool_call_frames(&id, &case.name(), &args),
            error_status: None,
            abort_stream: false,
            check: Box::new(|_| Ok(())),
        });
        if case == Process {
            let tool_row = id.clone();
            steps.push(ModelStep {
                label: "query-then-command",
                frames: tool_call_frames(
                    "blocked-command",
                    "bash",
                    &json!({"command":PAR_CMD_A,"description":"检查审批隔离"}),
                ),
                error_status: None,
                abort_stream: false,
                check: Box::new(move |request| {
                    let content = tool_content(main_request_messages(request)?, &tool_row)?;
                    require(content.contains(REPLACEMENT), "主模型应收到已加工的结果")
                }),
            });
            steps.push(ModelStep {
                label: "command-approval-isolation",
                frames: text_frames(r#"{"decision":"block","reasons":["测试拒绝"]}"#),
                error_status: None,
                abort_stream: false,
                check: Box::new(|request| {
                    let body = request.to_string();
                    require(
                        is_approval_request(request)
                            && body.contains("没有匹配的后台作业")
                            && !body.contains(REPLACEMENT),
                        "命令审批必须使用原工具记录，不能把加工结果当作审批上下文",
                    )
                }),
            });
        }
        steps.push(ModelStep {
            label: "query-result",
            frames: text_frames(FINAL_TEXT),
            error_status: None,
            abort_stream: false,
            check: Box::new(move |request| {
                let messages = main_request_messages(request)?;
                if case == Process {
                    require(
                        tool_content(messages, "blocked-command")?.contains("测试拒绝"),
                        "命令仍应经过审批并被阻止",
                    )?;
                }
                let content = tool_content(messages, &id)?;
                require(
                    content.contains(REPLACEMENT) == case.replaced(),
                    "只应采用所选工具和有效加工结果",
                )?;
                require(
                    content.contains(NOTE) == !matches!(case, Unselected | InvalidPolicy),
                    "应保留批准的工具补充说明",
                )?;
                require(
                    content.contains(ANSWER) == (case == CustomPrivate),
                    "仅本轮采用加工结果时替换模型看到的原文",
                )?;
                require(!content.contains(PUBLIC), "分享字段不能进入模型请求")?;
                if case.replaced() {
                    require(
                        content.contains(PLUGIN) && !content.contains("没有匹配的后台作业"),
                        "加工结果应署名并替换原文",
                    )?;
                }
                Ok(())
            }),
        });
    }
    with_plugins(steps, exercise_pipeline);
}

#[tokio::test]
async fn plugin_tool_pipeline_revoking_sender_cancels_a_waiting_processor() {
    use crate::plugins::{ExtensionTarget, PluginError};
    let dir = tempfile::tempdir().unwrap();
    let plugins = PluginManager::new(dir.path());
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", socket.local_addr().unwrap());
    let (tx, mut inputs) = mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let wait = release.clone();
    let router = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            let wait = wait.clone();
            tx.send(body["input"].clone()).unwrap();
            async move {
                wait.notified().await;
                Json(json!({"ok":true}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let source = sender(&plugins, &endpoint, Custom, 0).await;
    let hook = processor(&plugins, &endpoint, Custom, 0).await;
    select_control_set(&plugins, "share", &[&source, &hook]).await;
    let host = plugins.scoped_extensions("share").await.unwrap().0;
    let from = ExtensionTarget::from(&source);
    let to = ExtensionTarget::from(&hook);
    let name = Custom.name();
    let input = json!({"event":"toolOutput","tool":name,"text":PUBLIC});
    let call = host.process_shared_output(&from, TOOL, &to, &name, PUBLIC);
    tokio::pin!(call);
    tokio::select! {
        received = timeout(DEADLINE, inputs.recv()) => assert_eq!(received.unwrap().unwrap(),input),
        _ = &mut call => panic!("接收方不应在放行前返回"),
    }
    plugins
        .change(
            SOURCE.into(),
            source.revision,
            Change::Disable,
            vec![],
            uuid::Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
    let result = timeout(Duration::from_secs(2), &mut call)
        .await
        .expect("停用发送方必须中断正在等网络的处理者");
    assert!(matches!(result, Err(PluginError::Cancelled)));
    release.notify_one();
    assert!(host
        .process_shared_output(&from, TOOL, &to, &name, PUBLIC)
        .await
        .is_err());
    assert!(inputs.is_empty(), "已失效的发送方不得再次交出正文");
    server.abort();
}

async fn probe() -> (
    String,
    mpsc::UnboundedReceiver<Value>,
    tokio::task::JoinHandle<()>,
) {
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", socket.local_addr().unwrap());
    let (tx, inputs) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/probe",
        post(move |Json(body): Json<Value>| {
            tx.send(body["input"].clone()).unwrap();
            async { Json(json!({"ok":true})) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    (endpoint, inputs, server)
}

#[tokio::test]
async fn plugin_tool_pipeline_composes_only_named_targets_in_profile_order() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = PluginManager::new(dir.path());
    let (endpoint, mut inputs, server) = probe().await;
    let grants = ["network:probe", "hook:toolOutput"];
    let mut selected = Vec::new();
    for (id, tool, text) in [
        ("last.id", "job_list", "第一次加工"),
        ("other.id", "web_search", "不能收到"),
        ("first.id", "job_list", "最终结果"),
    ] {
        let code = probe_wat(&[(10, json!({"text":text}))]);
        let bytes = test_plugin_bundle(id, "1.0.0", &code, |m| {
            m["api"] = json!("^2.8");
            m["actions"] = json!([]);
            m["permissions"] = json!({"required":grants,"optional":[]});
            m["services"] = json!({
                "outputTools":[tool],
                "routes":[{"id":"probe","name":"本机","method":"POST","endpoint":endpoint}],
                "hooks":[{"event":"toolOutput","op":10}]
            });
        });
        selected.push(install(&plugins, bytes, &grants).await);
    }
    select_control_set(
        &plugins,
        "chain",
        &[&selected[0], &selected[1], &selected[2]],
    )
    .await;
    let (host, items, _) = plugins.scoped_extensions("chain").await.unwrap();
    let hooks = crate::agent::hooks::PluginHooks::new(&host, &items);
    assert!(!hooks.for_child().processes_tool("job_list"));
    let tool = crate::agent::tools::ToolRegistry::with_builtins()
        .get("job_list")
        .unwrap();
    let jobs = json!({"jobs":[{"status":"running","command":"绝不转交"}]});
    let result = hooks
        .process_tool(tool.as_ref(), &jobs)
        .await
        .unwrap()
        .unwrap();
    let mut metadata = Some(jobs);
    let text = result.record(&mut metadata).unwrap();
    assert!(text.contains("最终结果") && !text.contains("第一次加工"));
    assert_eq!(
        metadata.unwrap()["pluginOutput"]["plugins"],
        json!(["last.id", "first.id"])
    );
    assert_eq!(
        inputs.try_recv().unwrap()["text"],
        json!({"count":1,"statuses":{"running":1}}).to_string()
    );
    assert_eq!(inputs.try_recv().unwrap()["text"], "第一次加工");
    assert!(inputs.is_empty(), "不能调用未点名该工具的处理者");
    server.abort();
}

async fn exercise_pipeline(
    app: &App,
    state: &AppState,
    plugins: &PluginManager,
    model: &ScriptedModel,
) {
    state
        .settings
        .mutate_transient(|s| {
            s.agent_mode_settings.enable_model_command_approval = true;
            s.agent_mode_settings.command_approval_engine =
                crate::config::settings::CommandApprovalEngine::Model;
        })
        .await;
    let (endpoint, mut inputs, server) = probe().await;
    let manager = AgentManager::new(state.clone());
    let db = &state.conversation_db;
    for (index, case) in CASES.into_iter().enumerate() {
        let id = format!("pipeline-{index}");
        let chat = db.create_conversation("test-connection", &id).unwrap();
        let hook = processor(plugins, &endpoint, case, index).await;
        if case.custom() {
            let source = sender(plugins, &endpoint, case, index).await;
            select_control_set(plugins, &chat.id, &[&hook, &source]).await;
        } else if case != Unselected {
            select_controls(plugins, &chat.id, &hook).await;
        }
        let spec = main_spec(&id, &chat.id, PROMPT);
        let task = manager.spawn(app.handle(), spec).await.unwrap().join();
        let reply = timeout(DEADLINE, task).await.unwrap();
        model.assert_no_errors();
        assert_eq!(reply.as_deref(), Some(FINAL_TEXT), "{case:?}");
        let rows = db.load_messages(&chat.id).unwrap();
        let row = rows.iter().find(|m| m.role == "tool").unwrap();
        let saved: Value = serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            saved["success"],
            case != InvalidPolicy,
            "{case:?} {}",
            row.content
        );
        assert_eq!(saved["blocked"], case == InvalidPolicy);
        assert!(!row.content.contains(REPLACEMENT));
        assert_eq!(row.content.contains(ANSWER), case.custom());
        assert_eq!(
            row.content.contains("没有匹配的后台作业"),
            !case.custom() && case != InvalidPolicy
        );
        let record = &saved["metadata"]["pluginOutput"];
        assert_eq!(record.is_object(), case.replaced());
        if case.replaced() {
            assert_eq!(record["plugins"], json!([PLUGIN]));
            let model = record["text"].as_str().unwrap();
            assert!(model.contains(REPLACEMENT) && model.contains(NOTE));
            let history = db
                .resolve_llm_history(&chat.id, &snapshot_from_rows(&rows))
                .unwrap();
            let reloaded = history
                .iter()
                .find(|m| m.tool_call_id.as_deref() == Some(id.as_str()))
                .unwrap();
            assert_eq!(reloaded.content, row.content, "重新加载消息时只用原始结果");
        } else if case == InvalidReply {
            assert!(saved["summary"].as_str().unwrap().contains("已保留原输出"));
        }
        let name = case.name();
        let mut observed = vec![];
        while let Ok(input) = inputs.try_recv() {
            observed.push(input);
        }
        let mut expected = vec![];
        if case.custom() {
            expected.push(json!({"arguments":{"query":"不可转交"}}));
        } else if case != Unselected {
            expected.push(json!({"event":"toolPolicy","tool":name}));
        }
        if matches!(case, Process | InvalidReply | Custom) {
            let public = if case.custom() {
                PUBLIC.to_owned()
            } else {
                json!({"count":0,"statuses":{}}).to_string()
            };
            expected.push(json!({"event":"toolOutput","tool":name,"text":public}));
        }
        if !matches!(case, Unselected | InvalidPolicy) {
            expected.push(json!({"event":"toolResult","tool":name,"success":true,"blocked":false,"timedOut":false}));
        }
        assert_eq!(
            observed, expected,
            "{case:?} 必须精确匹配分享范围和调用顺序"
        );
    }
    server.abort();
}
