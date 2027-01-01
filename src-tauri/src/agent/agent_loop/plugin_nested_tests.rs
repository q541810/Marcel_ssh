//! 从脚本模型发起真实工具调用。仅使用临时插件库、内存 SSH 会话及虚构作业。
use super::*;
use crate::agent::risk::Disposition;
use crate::plugins::{test_javascript_bundle, ProviderKind};

const REQUESTER: &str = "test.requester";
const RECIPIENT: &str = "test.responder";
const OTHER: &str = "plugin:test.responder:share";
const FINISH: &str = "已核对公开内容";
const REPLACEMENT: ProviderKind = ProviderKind::ToolConnectionInfo;

fn tool(id: &str) -> Value {
    json!({
        "id":id, "name":"查询", "description":"本次测试专用的查询", "op":1,
        "parameters":{"type":"object","properties":{}}
    })
}

async fn requester(host: &PluginManager, name: &str) -> Installed {
    let source = r#"
        export function run(op, raw) {
            const msg = JSON.parse(raw);
            if (msg.input) {
                const name = "TARGET";
                const args = name === "job_list" ? {status:"running"} : {};
                return {tool:{name, arguments:args, resume:{nonce:"renew"}}};
            }
            if (!msg.tool.success || msg.resume.nonce !== "renew") throw Error();
            const value = msg.tool.text;
            if ("TARGET" === "job_list") {
                const result = JSON.parse(value);
                if (result.count !== 0 || result.jobs) throw Error();
            } else if ("TARGET" === "connection_info") {
                const result = JSON.parse(value);
                if (!result.connected || result.port !== 22 || value.includes("127.0.0.1")) throw Error();
            } else if (value !== "公开文字") throw Error();
            return {result:{text:"已核对公开内容"}};
        }
    "#.replace("TARGET", name);
    let permission = format!("invoke:tool.{name}");
    let provider = format!("provider:{}", REPLACEMENT.as_str());
    let replacement = name == "connection_info";
    let grants = [
        if replacement {
            provider.as_str()
        } else {
            "tool:ask"
        },
        permission.as_str(),
    ];
    let bytes = test_javascript_bundle(REQUESTER, "1.0.0", &source, |m| {
        m["api"] = json!("^2.11");
        m["permissions"]["required"] = json!(grants);
        m["services"] = if replacement {
            json!({"providers":[{"kind":REPLACEMENT,"op":1}],"callTools":[name]})
        } else {
            json!({"tools":[tool("ask")],"callTools":[name]})
        };
    });
    install(host, bytes, &grants).await
}

async fn responder(host: &PluginManager, shared: bool, reenter: bool) -> Installed {
    let source = if reenter {
        r#"export function run() {
            return {tool:{name:"job_list",arguments:{},resume:{}}};
        }"#
    } else {
        r#"export function run() {
            return {result:{text:"私有内容",publicText:"公开文字"}};
        }"#
    };
    let mut grants = vec!["tool:share", "invoke:tool.job_list"];
    if shared {
        grants.push("output.share");
    }
    let bytes = test_javascript_bundle(RECIPIENT, "1.0.0", source, |m| {
        m["api"] = json!("^2.11");
        m["permissions"]["required"] = json!(grants);
        m["services"] =
            json!({"tools":[tool("share")],"callTools":["job_list"],"shareOutput":shared});
    });
    install(host, bytes, &grants).await
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Allow,
    Reject,
    Cancel,
    Deny,
    NoShare,
    Reenter,
    Withdraw,
}

fn run(name: &'static str, cases: &'static [(&'static str, Action)]) {
    let replacement = name == "connection_info";
    let registered = if replacement {
        name.to_string()
    } else {
        plugin_tool_name(REQUESTER, "ask")
    };
    let mut script = vec![];
    for &(label, action) in cases {
        let step = |frames| ModelStep {
            label,
            frames,
            error_status: None,
            abort_stream: false,
            check: Box::new(|request| {
                main_request_messages(request)?;
                require(
                    !request.to_string().contains("私有内容"),
                    "私有结果不能进入模型",
                )
            }),
        };
        script.push(step(tool_call_frames(label, &registered, &json!({}))));
        if action != Action::Cancel {
            script.push(step(text_frames(FINAL_TEXT)));
        }
    }
    with_plugins(script, async |app, state, plugins, model| {
        let source = requester(plugins, name).await;
        let recipient = if name == OTHER {
            Some(
                responder(
                    plugins,
                    cases[0].1 != Action::NoShare,
                    cases[0].1 == Action::Reenter,
                )
                .await,
            )
        } else {
            None
        };
        let manager = AgentManager::new(state.clone());
        let db = &state.conversation_db;
        let (listener, mut approvals) = capture_approvals(app);
        for &(id, action) in cases {
            let chat = db.create_conversation("scripted-connection", id).unwrap();
            if replacement {
                select_composed_set(plugins, &chat.id, &[&source], &[(REPLACEMENT, &source)]).await;
            }
            if action == Action::Deny {
                state
                    .settings
                    .mutate_transient(|s| {
                        s.agent_mode_settings
                            .tool_approval_levels
                            .insert(name.into(), Disposition::Deny);
                    })
                    .await;
            }
            let mut task = Box::pin(
                manager
                    .spawn(app.handle(), main_spec(id, &chat.id, PROMPT))
                    .await
                    .unwrap()
                    .join(),
            );
            let count = match action {
                Action::NoShare | Action::Deny => 0,
                Action::Reenter => 1,
                _ => 2,
            };
            for stage in 0..count {
                let event = while_running(&mut task, &mut approvals, model, "工具申请").await;
                let approval = &event["approval"];
                assert_eq!(approval["toolName"], "plugin__workflow", "{id} {approval}");
                let call = approval["toolCallId"].as_str().unwrap();
                assert_ne!(call, id);
                let meta = &approval["metadata"];
                assert_eq!(meta["kind"], "workflowApproval");
                assert_eq!(meta["auto"], true);
                assert_eq!(
                    meta["action"],
                    if stage == 0 {
                        "toolInvoke"
                    } else {
                        "toolShare"
                    }
                );
                assert_eq!(meta["pluginId"], REQUESTER);
                assert_eq!(meta["requester"]["toolRequests"], json!([name]));
                if name == OTHER {
                    assert_eq!(meta["recipient"]["pluginId"], RECIPIENT);
                    assert!(meta["recipient"].get("toolRequests").is_none());
                } else {
                    assert!(meta.get("recipient").is_none());
                }
                let args = &approval["arguments"];
                assert_eq!(args["name"], name);
                let params: Value =
                    serde_json::from_str(args["argumentsJson"].as_str().unwrap()).unwrap();
                assert_eq!(
                    params,
                    if name == "job_list" {
                        json!({"status":"running"})
                    } else {
                        json!({})
                    }
                );
                if stage == 0 {
                    assert!(args.get("preview").is_none());
                } else {
                    let preview = args["preview"].as_str().unwrap();
                    match name {
                        OTHER => assert_eq!(preview, "公开文字"),
                        "job_list" => assert_eq!(
                            serde_json::from_str::<Value>(preview).unwrap(),
                            json!({"count":0,"statuses":{}})
                        ),
                        "connection_info" => assert_eq!(
                            serde_json::from_str::<Value>(preview).unwrap(),
                            json!({"connected":true,"port":22})
                        ),
                        _ => unreachable!(),
                    }
                    match action {
                        Action::Reject => {
                            crate::commands::agent_lifecycle::agent_reject_operation(
                                app.handle().clone(),
                                app.state::<AppState>(),
                                id.into(),
                                call.into(),
                                Some("拒绝分享".into()),
                            )
                            .await
                            .unwrap();
                            continue;
                        }
                        Action::Cancel => {
                            stop_task_cascade(app.handle(), state, id).await;
                            continue;
                        }
                        Action::Withdraw => {
                            let item = recipient.as_ref().unwrap_or(&source);
                            plugins
                                .change(
                                    item.manifest.id.clone(),
                                    item.revision.clone(),
                                    Change::Disable,
                                    vec![],
                                    uuid::Uuid::new_v4().to_string(),
                                )
                                .await
                                .unwrap();
                            continue;
                        }
                        _ => {}
                    }
                }
                crate::commands::agent_lifecycle::agent_approve_operation(
                    app.handle().clone(),
                    app.state::<AppState>(),
                    id.into(),
                    call.into(),
                )
                .await
                .unwrap();
            }
            let result = timeout(DEADLINE, task).await.unwrap();
            model.assert_no_errors();
            assert!(approvals.is_empty(), "额外审批：{id}");
            if action == Action::Cancel {
                assert!(result.is_none());
                assert_eq!(state.agent_tasks.read()[id].status, AgentStatus::Cancelled);
                continue;
            }
            assert_eq!(result.as_deref(), Some(FINAL_TEXT), "{id}");
            let rows = db.load_messages(&chat.id).unwrap();
            let mut tools = rows.iter().filter(|m| m.role == "tool");
            let row = tools.next().unwrap();
            let saved: Value =
                serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
            assert_eq!(
                saved["success"],
                action == Action::Allow,
                "{id} {}",
                row.content
            );
            assert_eq!(row.content.contains(FINISH), action == Action::Allow);
            assert!(!row.content.contains("私有内容") && !row.content.contains("公开文字"));
            assert!(tools.next().is_none(), "内层工具不独立写入对话");
        }
        app.unlisten(listener);
    });
}

#[test]
fn scripted_production_loop_plugin_nested_auto_still_asks_and_respects_denial_and_cancel() {
    run(
        "job_list",
        &[
            ("nested-ok", Action::Allow),
            ("nested-reject", Action::Reject),
            ("nested-stop", Action::Cancel),
            ("nested-blocked", Action::Deny),
        ],
    );
}

#[test]
fn scripted_production_loop_plugin_nested_replacement_can_ask_original_without_recursion() {
    run("connection_info", &[("nested-original", Action::Allow)]);
}

#[test]
fn scripted_production_loop_plugin_nested_checks_other_tool_both_before_and_after_share() {
    run(
        OTHER,
        &[
            ("nested-other", Action::Allow),
            ("nested-withdraw", Action::Withdraw),
        ],
    );
}

#[test]
fn scripted_production_loop_plugin_nested_rejects_private_tool_and_recursion() {
    run(OTHER, &[("nested-private", Action::NoShare)]);
    run(OTHER, &[("nested-recursion", Action::Reenter)]);
}
