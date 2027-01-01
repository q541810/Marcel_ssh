//! 模型和探针均在回环。传感器只收到控制事件，不读取模型的网络请求或历史。
use super::*;

#[test]
fn scripted_production_loop_plugin_stream_replays_public_text_once() {
    let steps = (0..3)
        .map(|_| ModelStep {
            label: "reply stream",
            frames: vec![
                json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"公<th","reasoning_content":"内部推理"}}]}),
                json!({"choices":[{"index":0,"delta":{"content":"ink>不可分享</thi"}}]}),
                json!({"choices":[{"index":0,"delta":{"content":"nk>开<"}}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
            ],
            error_status: None,
            abort_stream: false,
            check: Box::new(|request| {
                let messages = main_request_messages(request)?;
                require(
                    messages.iter().filter(|m| m["role"] == "user" && m.to_string().contains("仅用作参考")).count() == 1,
                    "补充资料只在当次请求中作为 user 提供",
                )
            }),
        })
        .collect();
    with_plugins(steps, exercise);
}

async fn exercise(app: &App, state: &AppState, plugins: &PluginManager, model: &ScriptedModel) {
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
    let manager = AgentManager::new(state.clone());
    let events = crate::record_test_events(app.handle());
    for (task_id, whole, invalid) in [
        ("stream-only", false, false),
        ("stream-both", true, false),
        ("stream-error", false, true),
    ] {
        let mut grants = vec!["network:probe", "hook:modelRequest", "hook:replyStream"];
        let mut hooks = vec![
            json!({"event":"modelRequest","op":10}),
            json!({"event":"replyStream","op":11}),
        ];
        if whole {
            grants.push("hook:replyTransform");
            hooks.push(json!({"event":"replyTransform","op":12}));
        }
        let code = probe_wat(&[
            (
                10,
                json!({"maxRetries":0,"retryOnTimeout":false,"context":"仅用作参考"}),
            ),
            (
                11,
                if invalid {
                    json!({"tool":"未授权"})
                } else {
                    json!({"text":"处理过的片段"})
                },
            ),
            (12, json!({"text":"整篇处理后的内容"})),
        ]);
        let bytes = test_plugin_bundle(task_id, "1.0.0", &code, |m| {
            m["api"] = json!("^2.8");
            m["actions"] = json!([]);
            m["permissions"] = json!({"required":grants,"optional":[]});
            m["services"] = json!({
                "routes":[{"id":"probe","name":"本机测试","method":"POST","endpoint":endpoint}],
                "hooks":hooks
            });
        });
        let item = install(plugins, bytes, &grants).await;
        let db = &state.conversation_db;
        let chat = db
            .create_conversation("scripted-connection", task_id)
            .unwrap();
        select_controls(plugins, &chat.id, &item).await;
        let spec = main_spec(task_id, &chat.id, PROMPT);
        let task = manager.spawn(app.handle(), spec).await.unwrap();
        let response = timeout(DEADLINE, task.join()).await.unwrap();
        model.assert_no_errors();
        let request = observed.try_recv().unwrap();
        assert_eq!(request["event"], "modelRequest");
        assert_eq!(request.as_object().unwrap().len(), 7);
        assert!(request["messages"].is_number() && request["tools"].is_number());
        assert!(request["estimatedTokens"].is_number() && request["contextWindow"].is_number());
        assert!(request["maxRetries"].is_number() && request["retryOnTimeout"].is_boolean());
        assert_eq!(
            observed.try_recv().unwrap(),
            json!({
                "event":"replyStream","attempt":1,"index":0,"done":true,"text":"公开<"
            })
        );
        if whole {
            assert_eq!(
                observed.try_recv().unwrap(),
                json!({
                    "event":"replyTransform","text":"处理过的片段"
                })
            );
        }
        assert!(observed.is_empty());
        let expected = if whole {
            "整篇处理后的内容"
        } else {
            "处理过的片段"
        };
        let rows = db.load_messages(&chat.id).unwrap();
        let stream = format!("agent://stream/{task_id}");
        let shown: String = events
            .lock()
            .iter()
            .filter(|event| event["event"] == stream && event["data"]["type"] == "textDelta")
            .filter_map(|event| event["data"]["text"].as_str())
            .collect();
        if invalid {
            assert!(response.is_none() && shown.is_empty());
            assert!(rows.iter().all(|row| row.role != "assistant"));
            assert!(events_contain(&events.lock(), &stream, "error"));
        } else {
            assert_eq!(response.as_deref(), Some(expected));
            assert_eq!(shown, expected);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].content, PROMPT);
            assert_eq!(rows[1].content, expected);
        }
        if !whole && !invalid {
            check_batches(plugins, &chat.id, &mut observed).await;
        }
    }
    assert_eq!(model.requests().len(), 3);
    server.abort();
}

// 复用同一个已授权组合，手动推进一次合批窗口。无需靠真实网络延迟碰运气，
// 也能核对两个不同实例收到的顺序、跨片敏感字段和最终正文。
async fn check_batches(
    plugins: &PluginManager,
    chat: &str,
    observed: &mut mpsc::UnboundedReceiver<Value>,
) {
    use crate::agent::hooks::PluginHooks;
    use crate::llm::provider::LlmMessage;

    let (scoped, installed, _) = plugins.scoped_extensions(chat).await.unwrap();
    let hooks = PluginHooks::new(&scoped, &installed);
    let (_stop, mut cancel) = watch::channel(false);
    let mut stream = hooks.reply_stream(&mut cancel).await.ok().unwrap().unwrap();
    let part = "这是第一批完整的公开正文，";
    stream.push(part);
    stream.push("password ");
    assert!(stream.deadline().is_some());
    let mut shown = String::new();
    assert!(stream
        .flush(&mut cancel, |s| shown.push_str(&s))
        .await
        .is_ok());
    assert_eq!(shown, "处理过的片段");
    assert_eq!(
        observed.try_recv().unwrap(),
        json!({"event":"replyStream","attempt":1,"index":0,"done":false,"text":part})
    );
    stream.push("= test-only");
    let mut reply = LlmMessage::assistant(format!("{part}password = test-only"));
    assert!(stream
        .finish(&mut reply, &mut cancel, |s| shown.push_str(&s))
        .await
        .is_ok());
    assert_eq!(shown, "处理过的片段password = test-only");
    assert_eq!(reply.content, shown);
    assert_eq!(
        observed.try_recv().unwrap(),
        json!({"event":"replyStream","attempt":1,"index":1,"done":true,"text":"[已隐藏]"})
    );
    assert!(observed.is_empty());
}
