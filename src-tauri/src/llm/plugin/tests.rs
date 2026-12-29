use super::*;
use serde_json::{json, Value};

#[test]
fn event_and_request_parse_errors_do_not_echo_input() {
    let sensitive = "test-secret-do-not-echo";
    let raw = format!(r#"{{"done":"{sensitive}"}}"#);
    let error = decode_event(&raw).err().expect("invalid done");
    assert!(!error.to_string().contains(sensitive));
    assert!(decode_event(r#"{"error":"raw"}"#).is_err());
    assert!(decode_event("[[],true]").is_err());
    assert!(decode_event(r#"{"done":true,"done":false}"#).is_err());
    assert!(decode_event(r#"{"chunks":[{}]}"#).is_err());
    let bad = validate_body(format!(r#"["{sensitive}"]"#)).unwrap_err();
    assert!(!bad.to_string().contains(sensitive));
    let body = r#"{"text":"示例🌏","model":"v2"}"#;
    assert_eq!(validate_body(body.into()).unwrap(), body.as_bytes());
}

fn chunk(delta: Value) -> ChatChunk {
    serde_json::from_value(json!({"choices":[{"delta":delta}]})).unwrap()
}

fn tool(index: u32, id: &str, name: &str, args: &str) -> Value {
    json!({"index":index, "id":id, "function":{"name":name, "arguments":args}})
}

#[test]
fn incremental_choices_cannot_swap_candidates_or_continue_after_finish() {
    let checked = |guard: &mut StreamGuard, choice: Value| {
        guard.check_chunk(&serde_json::from_value(json!({"choices":[choice]})).unwrap())
    };
    let mut guard = StreamGuard::new(None);
    checked(&mut guard, json!({"delta":{"content":"你好"}})).unwrap();
    checked(&mut guard, json!({"index":0,"delta":{"content":"！"}})).unwrap();
    let call = tool(0, "id", "demo", "{}");
    assert!(checked(&mut guard, json!({"index":1,"delta":{"tool_calls":[call]}})).is_err());
    assert!(checked(&mut guard, json!({"index":"0","delta":{}})).is_err());
    for reason in ["stop", "length", "content_filter", "tool_calls"] {
        let mut guard = StreamGuard::new(None);
        checked(
            &mut guard,
            json!({"index":3,"delta":{},"finish_reason":reason}),
        )
        .unwrap();
        let usage = json!({"choices":[], "usage":{"prompt_tokens":1, "completion_tokens":2, "total_tokens":3}});
        guard
            .check_chunk(&serde_json::from_value(usage).unwrap())
            .unwrap();
        assert!(checked(&mut guard, json!({"index":3,"delta":{"tool_calls":[call]}})).is_err());
        assert!(checked(
            &mut guard,
            json!({"index":3,"delta":{},"finish_reason":"stop"})
        )
        .is_err());
    }
}

#[test]
fn model_output_uses_chat_deltas_text_sink_usage_and_sparse_tools_in_index_order() {
    let event = decode_event(
        r#"{
        "chunks":[
            {"choices":[{"delta":{"reasoning":"先检查","content":"你"}}]},
            {"choices":[{"delta":{"content":"好🌏","tool_calls":[
                {"index":4294967295,"id":"z","function":{"name":"read","arguments":"{\"path\":"}},
                {"index":0,"id":"a","function":{"name":"list","arguments":"{}"}}
            ]}}]},
            {"choices":[{"delta":{"tool_calls":[
                {"index":4294967295,"function":{"arguments":"\"/a\"}"}}
            ]},"finish_reason":"tool_calls"}]},
            {"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}
        ],
        "done":true
    }"#,
    )
    .unwrap();
    assert!(event.done);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let progress = std::sync::Mutex::new(Vec::new());
    let update = |s: &str| progress.lock().unwrap().push(s.to_owned());
    let sink = TextSink {
        reset: &|| {},
        delta: &update,
    };
    let mut guard = StreamGuard::new(None);
    let mut output = ChatOutput::default();
    for chunk in event.chunks {
        guard.check_chunk(&chunk).unwrap();
        output.push(chunk, &tx, Some(sink));
    }
    assert_eq!(output.tool_count(), 2);
    let message = finish_model(output).unwrap();
    assert_eq!(message.content, "你好🌏");
    assert_eq!(message.reasoning_content.as_deref(), Some("先检查"));
    assert_eq!(message.finish_reason.as_deref(), Some("tool_calls"));
    let calls = message.tool_calls.unwrap();
    assert_eq!(calls[0].id, "a");
    assert_eq!(calls[1].id, "z");
    assert_eq!(calls[1].arguments, json!({"path":"/a"}));
    assert_eq!(*progress.lock().unwrap(), ["你", "好🌏"]);
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        matches!(events.first(), Some(StreamEvent::ThinkingDelta { text }) if text == "先检查")
    );
    assert!(
        matches!(events.last(), Some(StreamEvent::Usage { usage }) if usage.total_tokens == 18)
    );
}

#[test]
fn incomplete_mixed_or_duplicated_tools_never_dispatch_a_partial_batch() {
    let (tx, _rx) = mpsc::unbounded_channel();
    for tail in [
        tool(1, "", "list", "{}"),
        tool(1, "z", "", "{}"),
        tool(1, "z", "list", "{\"path\":"),
        tool(1, "z", "list", ""),
        tool(1, "z", "list", "null"),
        tool(1, "a", "list", "{}"),
    ] {
        let mut output = ChatOutput::default();
        output.push(
            chunk(json!({"tool_calls":[tool(0, "a", "read", "{}"),tail]})),
            &tx,
            None,
        );
        assert!(finish_model(output).is_err());
    }
    for reason in ["length", "content_filter"] {
        let mut output = ChatOutput::default();
        let frame = json!({"choices":[{"delta":{"tool_calls":[tool(0, "a", "read","{}")]},"finish_reason":reason}]});
        output.push(serde_json::from_value(frame).unwrap(), &tx, None);
        assert!(finish_model(output).is_err());
    }
    let mut output = ChatOutput::default();
    let missing = json!({"choices":[{"finish_reason":"tool_calls"}]});
    output.push(serde_json::from_value(missing).unwrap(), &tx, None);
    assert!(finish_model(output).is_err());
}

#[test]
fn guard_rejects_ambiguous_reply_or_interleaved_tool_identity() {
    for malformed in [
        json!({"choices":[],"error":{"message":"test-secret"}}),
        json!({"choices":[{"delta":{}},{"delta":{}}]}),
        json!({"choices":[{"finish_reason":"error"}]}),
    ] {
        let mut guard = StreamGuard::new(None);
        let frame = serde_json::from_value(malformed).unwrap();
        let error = guard.check_chunk(&frame).unwrap_err();
        assert!(!error.to_string().contains("test-secret"));
    }
    for mixed in [tool(0, "b", "read", "}"), tool(0, "a", "list", "}")] {
        let mut guard = StreamGuard::new(None);
        let first = chunk(json!({"tool_calls":[tool(0, "a", "read", "{")]}));
        guard.check_chunk(&first).unwrap();
        let second = chunk(json!({"tool_calls":[mixed]}));
        assert!(guard.check_chunk(&second).is_err());
    }
}

fn guarded() -> StreamGuard {
    StreamGuard::new(Some(Zeroizing::new("abcabcxyz".into())))
}

#[test]
fn credential_checks_span_frames_even_when_delta_streams_are_interleaved() {
    let mut guard = guarded();
    guard.check_input("abcabca").unwrap();
    guard.check_input("bcx").unwrap();
    assert!(guard.check_input("yz").is_err());
    let first = chunk(json!({"content":"start abca","reasoning":"abcabc",
        "tool_calls":[tool(0,"id","list","abc")]}));
    for next in [
        json!({"content":"bcxyz"}),
        json!({"reasoning_content":"xyz"}),
        json!({"tool_calls":[tool(0,"id","list","abcxyz")]}),
    ] {
        let mut guard = guarded();
        guard.check_chunk(&first).unwrap();
        guard
            .check_chunk(&chunk(
                json!({"tool_calls":[tool(1,"id2","read","abcxyz")]}),
            ))
            .unwrap();
        let error = guard.check_chunk(&chunk(next)).unwrap_err();
        assert!(!error.to_string().contains("abcabcxyz"));
    }
}

#[test]
fn short_placeholder_token_only_matches_the_bearer_header() {
    let mut guard = StreamGuard::new(Some(Zeroizing::new("a".into())));
    guard.check_input("alpha").unwrap();
    guard.check_chunk(&chunk(json!({"content":"a"}))).unwrap();
    guard.check_input("Bearer ").unwrap();
    assert!(guard.check_input("a").is_err());
}

#[tokio::test]
async fn revocations_cancel_waits_and_late_results_without_hiding_guest_errors() {
    let (tx, rx) = watch::channel(false);
    let ready = while_active(rx.clone(), async {
        tx.send(true).unwrap();
        Ok(())
    })
    .await;
    assert!(matches!(ready, Err(LlmError::Cancelled)));
    let mut invoked = false;
    let already = while_active(rx, async {
        invoked = true;
        Ok(())
    })
    .await;
    assert!(!invoked);
    assert!(matches!(already, Err(LlmError::Cancelled)));

    let (tx, rx) = watch::channel(false);
    let pending = while_active(rx, async {
        tx.send(true).unwrap();
        std::future::pending::<Result<(), LlmError>>().await
    });
    let cancelled = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap();
    assert!(matches!(cancelled, Err(LlmError::Cancelled)));

    let (tx, rx) = watch::channel(false);
    let failure = while_active(rx, async {
        drop(tx);
        Err::<(), _>(plugin_error(PluginError::Limit("超时".into())))
    })
    .await;
    assert!(matches!(failure, Err(LlmError::Config(message)) if message == "超时"));
}
