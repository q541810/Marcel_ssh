use super::*;
use serde_json::{json, Value};

#[test]
fn missing_done_for_a_complete_json_body_cannot_trigger_a_billable_retry() {
    let partial = r#"{"chunks":[{"choices":[{"delta":{"content":"部分回复"}}]}]}"#;
    let err = decode_frame(ModelStreamFormat::Json, partial)
        .err()
        .unwrap();
    assert!(!err.is_retryable(RequestPhase::Streaming, &[], true));
    assert!(decode_frame(ModelStreamFormat::Json, r#"{"done":true}"#).is_ok());
    for format in [ModelStreamFormat::Ndjson, ModelStreamFormat::Sse] {
        assert!(!decode_frame(format, partial).unwrap().done);
    }
}

#[tokio::test]
async fn network_model_preserves_retry_status_but_never_returns_the_response_body() {
    use crate::llm::error::RetryCondition;
    let conditions = [RetryCondition::Code(429), RetryCondition::Code(503)];
    for status in [302, 401, 429, 503] {
        let response = axum::http::Response::builder()
            .status(status)
            .body("test-private-http-error")
            .unwrap();
        let error = LlmHttp::check_plugin_response(response.into(), Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(&error, LlmError::HttpStatus {status: actual, ..} if *actual == status));
        assert!(!error.to_string().contains("test-private-http-error"));
        assert_eq!(
            error.is_retryable(RequestPhase::Probing, &conditions, true),
            matches!(status, 429 | 503)
        );
        assert!(!error.is_retryable(RequestPhase::Streaming, &conditions, true));
    }
    assert!(matches!(
        plugin_error(PluginError::ModelNetwork),
        LlmError::Network(_)
    ));
    assert!(matches!(
        plugin_error(PluginError::ModelTimeout),
        LlmError::Timeout { .. }
    ));
    for error in [
        PluginError::Denied("拒绝申请".into()),
        PluginError::Conflict,
        PluginError::Cancelled,
    ] {
        assert!(!plugin_error(error).is_retryable(RequestPhase::Probing, &conditions, true));
    }
}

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
    let message = finish_model(output, &guard).unwrap();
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
    let guard = StreamGuard::new(None);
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
        assert!(finish_model(output, &guard).is_err());
    }
    for reason in ["length", "content_filter"] {
        let mut output = ChatOutput::default();
        let frame = json!({"choices":[{"delta":{"tool_calls":[tool(0, "a", "read","{}")]},"finish_reason":reason}]});
        output.push(serde_json::from_value(frame).unwrap(), &tx, None);
        assert!(finish_model(output, &guard).is_err());
    }
    let mut output = ChatOutput::default();
    let missing = json!({"choices":[{"finish_reason":"tool_calls"}]});
    output.push(serde_json::from_value(missing).unwrap(), &tx, None);
    assert!(finish_model(output, &guard).is_err());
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
    StreamGuard::new(Some(bearer(Zeroizing::new("abcabcxyz".into()))))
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
    let mut guard = StreamGuard::new(Some(bearer(Zeroizing::new("a".into()))));
    guard.check_input("alpha").unwrap();
    guard
        .check_input(r#"{"choices":[{"delta":{"content":"a"}}]}"#)
        .unwrap();
    guard
        .check_input(r#"{"meta":"\u4e2d","choices":[{"delta":{"content":"a"}}]}"#)
        .unwrap();
    guard.check_chunk(&chunk(json!({"content":"a"}))).unwrap();
    guard
        .check_chunk(&chunk(
            json!({"tool_calls":[tool(0, "id", "demo", r#"{"name":"\u0061"}"#)]}),
        ))
        .unwrap();
    guard.check_arguments(&json!({"name":"a"})).unwrap();
    assert!(guard.check_arguments(&json!({"name":"Bearer a"})).is_err());
    assert!(guard.check_input(r#"{"text":"Bearer \u0061"}"#).is_err());
    guard.check_input("Bearer ").unwrap();
    assert!(guard.check_input("a").is_err());
}

fn account_guard(prefix: &str, secret: &str) -> StreamGuard {
    StreamGuard::new(Some(AccountCredential {
        header: "X-Api-Key".into(),
        prefix: prefix.into(),
        secret: Zeroizing::new(secret.into()),
    }))
}

#[test]
fn reflected_credentials_are_caught_at_any_split_between_three_events() {
    for (key, prefix, token) in [
        ("abc", "", "x-api-key: abc"),
        ("a", "Token ", "Token a"),
        ("abcabacacabaca", "", "abcabacacabaca"),
    ] {
        for first in 0..token.len() {
            for second in first..token.len() {
                let mut guard = account_guard(prefix, key);
                guard.check_input(&token[..first]).unwrap();
                guard.check_input(&token[first..second]).unwrap();
                assert!(guard.check_input(&token[second..]).is_err());
            }
        }
    }
}

#[test]
fn stream_guard_checks_custom_headers_and_json_escapes_before_wasm() {
    let mut guard = account_guard("", "local-test-key");
    guard.check_input("local-te").unwrap();
    let error = guard.check_input("st-key").unwrap_err();
    assert!(!format!("{error:?}").contains("local-test-key"));
    let escaped = r#"{"meta":[{"token":"local-test-\u006bey"}]}"#;
    assert!(account_guard("", "local-test-key")
        .check_input(escaped)
        .is_err());
    let duplicated = r#"{"token":"local-test-\u006bey","token":"ignored"}"#;
    assert!(account_guard("", "local-test-key")
        .check_input(duplicated)
        .is_err());

    let mut prefixed = account_guard("Token ", "abc");
    prefixed.check_input("abc").unwrap();
    prefixed.check_input("Token a").unwrap();
    assert!(prefixed.check_input("bc").is_err());
    let mut bare = account_guard("", "abc");
    bare.check_input(r#"{"text":"abc is a prefix"}"#).unwrap();
    bare.check_input("X-Api-Key: a").unwrap();
    assert!(bare.check_input("bc").is_err());
    assert!(account_guard("", "abc").check_input("abc").is_err());
    assert!(account_guard("", "abc")
        .check_input("x-api-key: abc")
        .is_err());
    account_guard("", "abc")
        .check_input("x-api-key: ABC")
        .unwrap();
    assert!(account_guard("", "abc")
        .check_input(r#"{"x-api-key":"abc"}"#)
        .is_err());
}

#[test]
fn final_tool_check_catches_credentials_only_visible_after_json_decoding() {
    let mut guard = account_guard("", "local-test-key");
    let mut output = ChatOutput::default();
    let (tx, _rx) = mpsc::unbounded_channel();
    for args in [r#"{"path":"local-test-\u00"#, r#"6bey"}"#] {
        let frame = chunk(json!({"tool_calls":[tool(0, "id", "demo", args)]}));
        guard.check_chunk(&frame).unwrap();
        output.push(frame, &tx, None);
    }
    let err = finish_model(output, &guard).unwrap_err();
    assert!(err.to_string().contains("鉴权信息"));
    assert!(!format!("{err:?}").contains("local-test-key"));
}

#[test]
fn stream_guard_rejects_interleaved_account_key_in_tool_arguments() {
    let mut guard = account_guard("Private ", "local-test-key");
    guard
        .check_chunk(&chunk(json!({
            "tool_calls":[tool(0,"call-a","run","local-"),tool(1,"call-b","run","test-key")]
        })))
        .unwrap();
    guard
        .check_chunk(&chunk(json!({"content":"普通字样"})))
        .unwrap();
    let error = guard
        .check_chunk(&chunk(json!({
            "tool_calls":[tool(0,"call-a","run","test-key")]
        })))
        .unwrap_err();
    assert!(!error.to_string().contains("local-test-key"));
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

fn two_steps(query: &str, answer: &str, terminal: &str) -> String {
    format!(
        r#"(data (i32.const 8192) {query:?})
           (data (i32.const 16384) {answer:?})
           (data (i32.const 24576) {terminal:?})
           (func (export "run") (param i32 i32) (result i32)
             local.get 0 i32.const 4 i32.eq if
               i32.const 0 i32.const 24576 i32.const {t} memory.copy
               i32.const {t} return
             end
             global.get $count i32.const 48 i32.eq if
               i32.const 49 global.set $count
               i32.const 0 i32.const 8192 i32.const {q} memory.copy
               i32.const {q} return
             end
             i32.const 0 i32.const 16384 i32.const {a} memory.copy
             i32.const {a})"#,
        q = query.len(),
        a = answer.len(),
        t = terminal.len(),
    )
}

fn catalog_bundle(endpoint: &str) -> Vec<u8> {
    let query = r#"{"http":{"route":"models"}}"#;
    let answer = r#"{"result":{"data":[{"id":"catalog-model"}]}}"#;
    let program = two_steps(query, answer, "");
    crate::plugins::test_plugin_bundle("test.catalog", "1.0.0", &program, |m| {
        m["api"] = json!("^2.2");
        m["actions"] = json!([]);
        m["permissions"] = json!({"required":["model.provider","network:models"], "optional":[]});
        m["modelProvider"] = json!({
            "endpoint":format!("{endpoint}/chat"), "auth":"none",
            "modelsOp":1, "requestOp":2, "eventOp":3
        });
        m["services"] = json!({"routes":[{
            "id":"models","name":"模型目录","method":"GET","endpoint":format!("{endpoint}/models")
        }]});
    })
}

async fn model_dependency(host: &PluginManager, endpoint: &str) -> crate::plugins::ExchangeChange {
    use crate::plugins::{test_plugin_bundle, ExchangeChange, ExchangeKind};

    let terminal = json!({"chunks":[{"choices":[{
        "delta":{"tool_calls":[tool(0, "id", "demo", "{}")]},
        "finish_reason":"tool_calls"
    }]}],"done":true});
    let model = two_steps(
        r#"{"call":{"id":"prepare","input":{}}}"#,
        r#"{"useOriginalRequest":true}"#,
        &terminal.to_string(),
    );
    let mut items = Vec::new();
    for bytes in [
        test_plugin_bundle("test.model", "1.0.0", &model, |m| {
            m["api"] = json!("^2.5");
            m["permissions"]["required"] = json!(["model.provider", "require:prepare"]);
            m["modelProvider"] =
                json!({"endpoint":endpoint,"auth":"none","modelsOp":2,"requestOp":3,"eventOp":4});
            m["services"] = json!({"requires":[{"id":"prepare","name":"预处理","version":"^1"}]});
        }),
        test_plugin_bundle(
            "test.processor",
            "1.0.0",
            &two_steps(r#"{"result":{}}"#, "", ""),
            |m| {
                m["api"] = json!("^2.5");
                m["permissions"]["required"] = json!(["provide:prepare"]);
                m["services"] =
                    json!({"provides":[{"id":"prepare","name":"预处理","version":"1.0.0","op":2}]});
            },
        ),
    ] {
        let preview = host
            .inspect(async { Ok(bytes.clone()) }, "inspect".into())
            .await
            .unwrap();
        items.push(
            host.install(
                async { Ok(bytes) },
                preview.digest,
                None,
                preview.manifest.permissions.required,
                "install".into(),
            )
            .await
            .unwrap(),
        );
    }
    let mut change = ExchangeChange {
        consumer_id: items[0].manifest.id.clone(),
        consumer_revision: items[0].revision.clone(),
        kind: ExchangeKind::Capability,
        id: "prepare".into(),
        selection: String::new(),
        plugin_id: Some(items[1].manifest.id.clone()),
        revision: Some(items[1].revision.clone()),
    };
    change.selection = host
        .select_exchange(change.clone())
        .await
        .unwrap()
        .remove(0)
        .selection;
    change
}

fn dependent_provider(host: &PluginManager) -> PluginProvider {
    use crate::llm::provider::ProviderType;
    PluginProvider::with_host(
        LlmConfig {
            provider_type: ProviderType::Plugin,
            base_url: Some("https://marcel-plugin.invalid/test.model".into()),
            ..LlmConfig::default()
        },
        host.clone(),
    )
}

#[tokio::test]
async fn retries_do_not_send_the_same_model_request_to_a_newly_selected_dependency() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let other = PluginManager::new(dir.path());
    let binding = model_dependency(&host, "https://example.invalid/chat").await;
    let adapter = dependent_provider(&host);
    let mut first = adapter.session(None).await.unwrap();
    assert_eq!(first.request("{}").await.unwrap(), "{}");
    // 模拟另一个进程在转换后、取完凭据发包前重新选同一实现，本地票据收不到通知。
    other.select_exchange(binding).await.unwrap();
    assert!(matches!(
        first.verify_revision().await,
        Err(PluginError::Conflict)
    ));
    drop(first);
    let mut retry = adapter.session(None).await.unwrap();
    assert!(matches!(
        retry.request("{}").await,
        Err(PluginError::Conflict)
    ));
    let mut next = dependent_provider(&host).session(None).await.unwrap();
    assert_eq!(next.request("{}").await.unwrap(), "{}");
}

#[tokio::test]
async fn another_manager_can_revoke_a_pending_model_stream_before_it_hands_off_tools() {
    use axum::{body::Body, routing::post, Router};
    use std::convert::Infallible;
    use tokio::sync::oneshot;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/chat", listener.local_addr().unwrap());
    let (sent, mut waiting) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
    let router = Router::new().route(
        "/chat",
        post(move || {
            let sent = sent.clone();
            async move {
                let first = futures::stream::once(async { Ok::<_, Infallible>(": waiting\n\n") });
                let done = futures::stream::once(async move {
                    let (go, ready) = oneshot::channel();
                    sent.send(go).unwrap();
                    let _ = ready.await;
                    Ok::<_, Infallible>("data: [DONE]\n\n")
                });
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(first.chain(done)),
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for case in ["normal", "change", "disable"] {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let other = PluginManager::new(dir.path());
        let binding = model_dependency(&host, &endpoint).await;
        let provider = dependent_provider(&host);
        let (tx, _rx) = mpsc::unbounded_channel();
        let messages = [LlmMessage::user("hello")];
        let work = provider.execute_stream(&messages, &[], &tx, None, None);
        let control = async {
            let gate = waiting.recv().await.unwrap();
            if case == "change" {
                other.select_exchange(binding).await.unwrap();
            } else if case == "disable" {
                other
                    .change(
                        binding.consumer_id,
                        binding.consumer_revision,
                        crate::plugins::Change::Disable,
                        vec![],
                        "disable".into(),
                    )
                    .await
                    .unwrap();
                // 故意不再发下一个事件，验证撤销无需等待网络恢复。
                return Some(gate);
            }
            let _ = gate.send(());
            None
        };
        let ((result, _phase), gate) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(work, control)
        })
        .await
        .unwrap();
        if case == "normal" {
            assert_eq!(result.unwrap().tool_calls.unwrap()[0].name, "demo");
        } else {
            assert!(
                matches!(result, Err(LlmError::Config(_))),
                "{case}: {result:?}"
            );
        }
        drop(gate);
    }
    server.abort();
}

#[tokio::test]
async fn closing_model_picker_aborts_the_network_wait_and_next_list_can_finish() {
    use crate::llm::provider::ProviderType;
    use std::io::ErrorKind;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;

    async fn accept_query(listener: &TcpListener) -> TcpStream {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line, "GET /models HTTP/1.1\r\n");
        while line != "\r\n" {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        }
        reader.into_inner()
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let package = catalog_bundle(&format!("http://{}", listener.local_addr().unwrap()));
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let preview = host
        .inspect(async { Ok(package.clone()) }, "inspect".into())
        .await
        .unwrap();
    let item = host
        .install(
            async { Ok(package) },
            preview.digest,
            None,
            preview.manifest.permissions.required,
            "install".into(),
        )
        .await
        .unwrap();
    let query = |revision: &str, request_id: &str| {
        let config = LlmConfig {
            provider_type: ProviderType::Plugin,
            base_url: Some("https://marcel-plugin.invalid/test.catalog".into()),
            ..LlmConfig::default()
        };
        let provider = PluginProvider::with_host(config, host.clone());
        let request = PluginListRequest {
            revision: revision.into(),
            request_id: request_id.into(),
        };
        tokio::spawn(async move { provider.list_models_for(Some(request)).await })
    };
    let limit = Duration::from_secs(10);
    assert!(matches!(
        timeout(limit, query("stale", "wrong"))
            .await
            .unwrap()
            .unwrap(),
        Err(LlmError::Config(_))
    ));
    let first = query(&item.revision, "first");
    let mut waiting = timeout(limit, accept_query(&listener)).await.unwrap();
    assert!(host.cancel("first"));
    assert!(matches!(
        timeout(limit, first).await.unwrap().unwrap(),
        Err(LlmError::Cancelled)
    ));
    assert!(!host.cancel("first"));
    // 不向客户端写入任何响应，验证真实连接已被丢弃，不只是前端隐藏了结果。
    let closed = timeout(limit, waiting.read(&mut [0])).await.unwrap();
    assert!(
        matches!(closed, Ok(0))
            || closed.is_err_and(|e| matches!(
                e.kind(),
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
            ))
    );

    let retry = query(&item.revision, "second");
    let mut fresh = timeout(limit, accept_query(&listener)).await.unwrap();
    fresh
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}",
        )
        .await
        .unwrap();
    let models = timeout(limit, retry).await.unwrap().unwrap().unwrap();
    assert_eq!(models[0].id, "catalog-model");
    assert!(!host.cancel("second"));
    let report = host
        .diagnostics(item.manifest.id, item.revision, false)
        .await
        .unwrap();
    let rows = &serde_json::to_value(report).unwrap()["records"];
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["kind"], "模型列表");
    assert_eq!(rows[0]["outcome"], "成功");
    assert_eq!(rows[1]["outcome"], "已取消");
    assert!(!rows.to_string().contains("catalog-model"));
    host.shutdown();
}
