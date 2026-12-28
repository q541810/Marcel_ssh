use super::*;
use crate::commands::agent_lifecycle::{agent_change_interjection, agent_request_interjection};

const INSERT: &str = "保留日志，先别改配置";
const IMAGE_INSERT: &str = "只记录路径\n\n[image] 图片 1：本机原始路径：/tmp/图.png";
fn reply(label: &'static str, frames: Vec<Value>) -> ModelStep {
    ModelStep {
        label,
        frames,
        check: Box::new(|request| main_request_messages(request).map(|_| ())),
        error_status: None,
        abort_stream: false,
    }
}

#[test]
fn scripted_production_loop_interjection_keeps_inflight_tool_and_forces_only_pending_request() {
    let _lock = crate::image_store::test_lock();
    let Scenario { dir, app, runtime } = build_scenario();
    crate::image_store::init(dir.path());
    runtime.block_on(exercise(&app, dir.path()));
    drop(runtime);
    #[allow(deprecated)]
    drop(app.unmanage::<AppState>());
    drop(app);
    dir.close().unwrap();
}

async fn exercise(app: &tauri::App<tauri::Wry>, dir: &Path) {
    let question = json!({"questions":[{"header":"确认","question":"检查哪个服务？"}]});
    let mut two_calls = tool_call_frames("ask", "ask_user", &question);
    two_calls[0]["choices"][0]["delta"]["tool_calls"].as_array_mut().unwrap().push(json!({
            "index":1,"id":"next","type":"function","function":{"name":"ask_user","arguments":question.to_string()}
        }));
    let model = ScriptedModel::start(vec![
        reply("tool", two_calls),
        ModelStep {
            check: Box::new(|request| {
                let messages = main_request_messages(request)?;
                require(
                    tool_content(messages, "ask")?.contains("nginx"),
                    "丢失在途工具结果",
                )?;
                require(
                    tool_content(messages, "next")?.contains("尚未执行"),
                    "启动了后续工具",
                )?;
                require(
                    is_stamped_prompt(messages.last().unwrap(), INSERT),
                    "插话不是最后一条消息",
                )
            }),
            ..reply("after tool", text_frames("收到"))
        },
        reply("force", tool_call_frames("ask", "ask_user", &question)),
        reply("writing", text_frames("完整输出")),
        ModelStep {
            check: Box::new(|request| {
                let messages = main_request_messages(request)?;
                require(
                    messages[messages.len() - 2]["content"] == "完整输出",
                    "截断了原输出",
                )?;
                require(
                    is_stamped_prompt(messages.last().unwrap(), IMAGE_INSERT)
                        && !request.to_string().contains("data:image"),
                    "切换到非视觉模型后插话，原视觉任务应只收到原件路径",
                )
            }),
            ..reply("after text", text_frames("继续"))
        },
    ])
    .await;
    let state = isolated_state(dir, &model.base_url, Arc::new(ScriptedExec::default()));
    app.manage(state.clone());
    state
        .ssh_manager
        .register_loopback_session(CARD_SESSION)
        .await;
    let manager = AgentManager::new(state.clone());
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let listener = app.listen(AGENT_INTERACTION_EVENT, move |event| {
        let payload: Value = serde_json::from_str(event.payload()).unwrap();
        if let Some(id) = payload["taskId"].as_str() {
            let _ = tx.send(id.into());
        }
    });
    let (events, event_listener) = capture_events(app);
    let create = || {
        state
            .conversation_db
            .create_conversation("scripted-connection", "插话")
            .unwrap()
            .id
    };
    let insert = |task: &str, conv: &str, id: &str| {
        agent_request_interjection(
            app.state::<AppState>(),
            task.into(),
            conv.into(),
            id.into(),
            INSERT.into(),
            Some(json!({"version":1,"text":INSERT,"textAttachments":[]})),
            vec![],
        )
    };
    let change = |task: &str, id: &str, force| {
        agent_change_interjection(
            app.handle().clone(),
            app.state::<AppState>(),
            task.into(),
            id.into(),
            force,
        )
    };
    let conv = create();
    let handle = manager
        .spawn(app.handle(), main_spec("preserve", &conv, PROMPT))
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(DEADLINE, rx.recv())
            .await
            .unwrap()
            .unwrap(),
        "preserve"
    );
    assert!(!insert("preserve", "other", "old").await.unwrap());
    assert!(insert("preserve", &conv, "old").await.unwrap());
    assert!(change("preserve", "old", false).await.unwrap());
    assert!(insert("preserve", &conv, "new").await.unwrap());
    assert!(!change("preserve", "old", true).await.unwrap());
    assert!(state.agent_interaction.respond_question(
        app.handle(),
        "preserve",
        "ask",
        vec![json!({"custom":"nginx"})]
    ));
    assert_eq!(
        tokio::time::timeout(DEADLINE, handle.join())
            .await
            .unwrap()
            .as_deref(),
        Some("收到")
    );
    assert!(!change("preserve", "new", true).await.unwrap());
    let rows = state.conversation_db.load_messages(&conv).unwrap();
    assert_eq!(
        rows.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
        ["user", "assistant", "tool", "tool", "user", "assistant"]
    );
    assert_eq!(rows[0].turn_state.as_deref(), Some("completed"));
    assert_eq!(rows[4].turn_state.as_deref(), Some("completed"));
    assert!(rows[4].user_input_json.as_deref().unwrap().contains(INSERT));
    assert!(events
        .lock()
        .iter()
        .any(|e| e["data"]["type"] == "interjectionApplied"
            && e["data"]["requestId"] == "new"
            && e["data"]["dbId"] == rows[4].id));

    let conv = create();
    let handle = manager
        .spawn(app.handle(), main_spec("force", &conv, PROMPT))
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(DEADLINE, rx.recv())
            .await
            .unwrap()
            .unwrap(),
        "force"
    );
    assert!(insert("force", &conv, "force-id").await.unwrap());
    assert!(change("force", "force-id", true).await.unwrap());
    assert!(tokio::time::timeout(DEADLINE, handle.join())
        .await
        .unwrap()
        .is_none());
    assert!(
        events
            .lock()
            .iter()
            .any(|e| e["data"]["type"] == "interjectionForced"
                && e["data"]["requestId"] == "force-id")
    );
    let rows = state.conversation_db.load_messages(&conv).unwrap();
    assert_eq!(rows[0].turn_state.as_deref(), Some("cancelled"));
    assert!(!rows.iter().any(|m| m.content == INSERT));

    // 卡住模型响应，在请求已发出、还没读完的窗口插入。
    let conv = create();
    state
        .settings
        .mutate(|settings| {
            settings.llm_registry.models[0].vision = true;
            Ok(())
        })
        .await
        .unwrap();
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    model.script.lock().concurrency_gate = Some((
        |req| {
            is_stamped_prompt(
                req["messages"].as_array().unwrap().last().unwrap(),
                "输出中",
            )
        },
        gate.clone(),
    ));
    let handle = manager
        .spawn(app.handle(), main_spec("writing", &conv, "输出中"))
        .await
        .unwrap();
    tokio::time::timeout(DEADLINE, async {
        while model.requests().len() < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(agent_request_interjection(
        app.state::<AppState>(),
        "writing".into(),
        conv.clone(),
        "during-output".into(),
        IMAGE_INSERT.into(),
        Some(json!({
            "version":1, "text":"只记录路径", "textAttachments":[],
            "imageOriginalPaths":["/tmp/图.png"], "imagePathsOnlyThisTurn":true
        })),
        vec!["data:image/webp;base64,AA==".into()],
    )
    .await
    .unwrap());
    tokio::time::timeout(DEADLINE, gate.wait()).await.unwrap();
    assert_eq!(
        tokio::time::timeout(DEADLINE, handle.join())
            .await
            .unwrap()
            .as_deref(),
        Some("继续")
    );
    model.assert_consumed();
    // 插话回执与重载历史都保留原图。后续独立开启的视觉任务照旧可以读到历史图片。
    let rows = state.conversation_db.load_messages(&conv).unwrap();
    let history = state
        .conversation_db
        .resolve_llm_history(&conv, &snapshot_from_rows(&rows))
        .unwrap();
    let image = history.iter().find(|m| m.content == IMAGE_INSERT).unwrap();
    let path = &image.image_paths.as_ref().unwrap()[0];
    assert_eq!(crate::image_store::read_image_bytes(path).unwrap(), [0]);
    assert!(events.lock().iter().any(|e| {
        e["data"]["type"] == "interjectionApplied"
            && e["data"]["requestId"] == "during-output"
            && e["data"]["imagePaths"][0] == path.as_str()
    }));
    state.conversation_db.delete_conversation(&conv).unwrap();
    // 最后一轮已给出完整文本，插话应留给队列在终态后接手，不能再请求一次模型。
    let conv = create();
    state
        .agent_tasks
        .write()
        .insert("limit".into(), parent_task_fixture("limit", &conv));
    assert!(insert("limit", &conv, "at-limit").await.unwrap());
    let persister = crate::agent::conversation_persister::ConversationPersister::new(
        state.conversation_db.clone(),
        conv.clone(),
    );
    use crate::agent::agent_loop::phases::{finish_turn, FinishPolicy, TextReplyOutcome};
    let outcome = finish_turn(
        &state,
        "limit",
        &mut vec![],
        &persister,
        FinishPolicy {
            is_notice_turn: false,
            can_continue: false,
        },
        "完成".into(),
        None,
    )
    .await;
    assert!(matches!(
        outcome,
        TextReplyOutcome::Stop(crate::agent::completion::LoopOutcome::Completed(_))
    ));
    assert!(change("limit", "at-limit", false).await.unwrap());
    app.unlisten(listener);
    app.unlisten(event_listener);
}
