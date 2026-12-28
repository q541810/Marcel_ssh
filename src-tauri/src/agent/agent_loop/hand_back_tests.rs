//! 真实派发两侧的子任务，核对主模型在下一次请求里实际收到的工具正文。
use super::*;

#[test]
fn scripted_production_loop_hand_back_reports_reach_the_parent_model() {
    let Scenario { dir, app, runtime } = build_scenario();
    runtime.block_on(exercise(&app, dir.path()));
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

async fn exercise(app: &tauri::App<tauri::Wry>, dir: &Path) {
    const REPORT: &str = "检查结果是两个可用版本。";
    let cases = [
        ("subagent", true),
        ("local_subagent", true),
        ("subagent", false),
        ("local_subagent", false),
    ];
    let mut steps = Vec::new();
    for (tool, hand_back) in cases {
        let step = |label, frames| ModelStep {
            label,
            frames,
            check: Box::new(|_| Ok(())),
            error_status: None,
            abort_stream: false,
        };
        steps.push(step(
            "parent dispatch",
            tool_call_frames("dispatch", tool, &json!({"prompt": "检查可用版本"})),
        ));
        let mut child = step(
            "child report",
            if hand_back {
                tool_call_frames("return", "hand_back", &json!({"report": REPORT}))
            } else {
                text_frames(REPORT)
            },
        );
        child.check = Box::new(|request| {
            require(
                request["tools"].as_array().is_some_and(|tools| {
                    tools.iter().any(|t| t["function"]["name"] == "hand_back")
                }),
                "派发后必须收到子任务请求，不能把主任务重试当成交回",
            )
        });
        steps.push(child);
        steps.push(step("parent conclusion", text_frames(FINAL_TEXT)));
    }
    let model = ScriptedModel::start(steps).await;
    let state = isolated_state(dir, &model.base_url, Arc::new(ScriptedExec::default()));
    app.manage(state.clone());
    // 远端派发按 SSH 会话的 connection_id 创建子对话，普通回环会话没有归属。
    let _session = state
        .ssh_manager
        .register_exec_loopback_session(CARD_SESSION, None)
        .await;
    let connection_id = state
        .ssh_manager
        .get_connection_id(CARD_SESSION)
        .await
        .unwrap();
    let manager = AgentManager::new(state.clone());
    let db = &state.conversation_db;
    for (tool, hand_back) in cases {
        let task = format!("parent-{tool}-{hand_back}");
        let id = db.create_conversation(&connection_id, &task).unwrap().id;
        let handle = manager
            .spawn(app.handle(), main_spec(&task, &id, PROMPT))
            .await
            .unwrap();
        let result = tokio::time::timeout(DEADLINE, handle.join()).await.unwrap();
        model.assert_no_errors();
        assert_eq!(result.as_deref(), Some(FINAL_TEXT), "{task}");

        let requests = model.requests();
        let messages = main_request_messages(requests.last().unwrap()).unwrap();
        let content = tool_content(messages, "dispatch").unwrap();
        let rows = db.load_messages(&id).unwrap();
        let row = rows.iter().find(|r| r.role == "tool").unwrap();
        assert_eq!(row.content, content, "重载后仍应保留相同的工具正文");
        let saved: Value = serde_json::from_str(row.tool_calls_json.as_deref().unwrap()).unwrap();
        assert_eq!(saved["success"], true, "{task}: {content}");
        let meta = &saved["metadata"];
        assert_eq!(meta["status"], "completed");
        assert_eq!(meta["kind"] == "subagentHandBack", hand_back);
        let sub_id = meta["subConversationId"].as_str().unwrap();
        let child = db.load_messages(sub_id).unwrap();
        assert_eq!(
            child.last().unwrap().content,
            REPORT,
            "子对话只应留下原报告"
        );
        assert!(content.contains(REPORT), "{task}");
        assert!(
            content.contains(&format!("continue_id=\"{sub_id}\"")),
            "{task}"
        );
        assert_eq!(content.contains("已交回（未完成）"), hand_back, "{task}");
    }
    model.assert_consumed();
}
