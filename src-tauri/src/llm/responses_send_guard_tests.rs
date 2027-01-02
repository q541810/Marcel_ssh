//! 只用本地假服务；收到第一份正文后改变授权，避免依赖复核次数或时间窗口。
use super::*;
use crate::error::AppError;
use crate::llm::{manager::PendingRetry, provider::ToolCall};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(super) struct Guard(AtomicBool);

#[async_trait::async_trait]
impl RetryPolicy for Guard {
    fn guards_body(&self) -> bool {
        true
    }

    async fn before_send(&self) -> Result<(), AppError> {
        if self.0.load(Ordering::SeqCst) {
            return Err(AppError::Agent("任务资料已撤销".into()));
        }
        Ok(())
    }

    async fn delay(&self, _: PendingRetry) -> Result<Duration, AppError> {
        panic!("撤权和协议修复都不应触发 manager 重试")
    }

    async fn recheck(&self) -> Result<(), AppError> {
        unreachable!()
    }
}

fn task_messages() -> [LlmMessage; 2] {
    let mut call = LlmMessage::assistant("");
    call.tool_calls = Some(vec![ToolCall {
        id: "call_task".into(),
        name: "marcel_task_context".into(),
        arguments: json!({}),
    }]);
    let data = LlmMessage {
        role: LlmRole::Tool,
        tool_call_id: Some("call_task".into()),
        ..LlmMessage::assistant(json!({"source":"task.context","context":"test-ref"}).to_string())
    };
    [call, data]
}

#[tokio::test]
async fn only_guarded_http_rejects_implicit_redirect_replay() {
    for chat in [false, true] {
        check_redirect(chat).await;
    }
}

async fn check_redirect(chat: bool) {
    for guarded in [true, false] {
        let redirect = b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /relay\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let reply = if chat {
            json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]})
        } else {
            completed("ok")
        };
        let (addr, requests) = serve(vec![redirect, sse_response(&[reply])]).await;
        let mut cfg = config();
        if chat {
            cfg.provider_type = crate::llm::provider::ProviderType::OpenAI;
        }
        cfg.base_url = Some(format!("http://{addr}/v1"));
        let llm = LlmManager::new(cfg).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let guard = Guard::default();
        let result = llm
            .stream_chat_with_policy(
                &task_messages(),
                &tools(),
                &tx,
                None,
                &mut vec![],
                guarded.then_some(&guard as &dyn RetryPolicy),
            )
            .await;
        if guarded {
            assert!(matches!(result, Err(AppError::Llm(message)) if message.contains("307")));
            assert_eq!(requests.lock().unwrap().len(), 1);
        } else {
            result.unwrap();
            assert_eq!(requests.lock().unwrap().len(), 2);
        }
    }
}

#[tokio::test]
async fn rotation_keeps_guarded_data_out_of_background_prewarm_and_next_request() {
    let (_permit, listener, cfg, mut agent) = setup().await;
    agent.options.prewarm = true;
    let llm = manager(&cfg, &agent);
    let server = async {
        let mut ws = accept(&listener).await;
        for _ in 0..14 {
            read(&mut ws).await;
            reply(&mut ws, completed("prior")).await;
        }
        let guarded = read(&mut ws).await;
        assert!(guarded["input"].to_string().contains("test-ref"));
        reply(&mut ws, completed("guarded")).await;
        // 轮换若误把完整资料交给预热，当前连接会被关闭而不是继续服务前台。
        let next = read(&mut ws).await;
        assert!(next.get("previous_response_id").is_none());
        assert!(next.get("generate").is_none());
        assert!(!next["input"].to_string().contains("test-ref"));
        reply(&mut ws, completed("next")).await;
    };
    let run = async {
        // 沿用普通预热对照的分步推进，保持连接空闲时间在五分钟内。
        for _ in 0..14 {
            chat(&llm, &[LlmMessage::user("开始")]).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(240)).await;
            tokio::time::resume();
        }
        let guard = Guard::default();
        let (tx, _rx) = mpsc::unbounded_channel();
        llm.stream_chat_with_policy(
            &task_messages(),
            &tools(),
            &tx,
            None,
            &mut vec![],
            Some(&guard),
        )
        .await
        .unwrap();
        guard.0.store(true, Ordering::SeqCst);
        chat(&llm, &[LlmMessage::user("下一轮")]).await;
    };
    tokio::join!(run, server);
}

#[tokio::test]
async fn fallback_and_ticket_repair_each_require_a_live_guard() {
    #[derive(Clone, Copy, PartialEq)]
    enum Revoke {
        BeforeFallback,
        BeforeRepair,
        Never,
    }
    for at in [Revoke::BeforeFallback, Revoke::BeforeRepair, Revoke::Never] {
        let (_permit, listener, mut cfg, agent) = setup().await;
        cfg.max_retries = 2;
        let llm = manager(&cfg, &agent);
        let mut messages = vec![
            ticketed_assistant(&cfg, "row"),
            LlmMessage {
                role: LlmRole::Tool,
                tool_call_id: Some("call_1".into()),
                ..LlmMessage::assistant("ok")
            },
        ];
        messages.extend(task_messages());
        let guard = Guard::default();
        let server = async {
            let mut ws = accept(&listener).await;
            let first = read(&mut ws).await;
            assert!(first["input"].to_string().contains("test-ref"));
            guard
                .0
                .store(at == Revoke::BeforeFallback, Ordering::SeqCst);
            reply(&mut ws, no_ws_channel()).await;
            if at == Revoke::BeforeFallback {
                return;
            }
            let (mut stream, _) = listener.accept().await.unwrap();
            let (_, fallback) = request_line_and_body(&read_http_request(&mut stream).await);
            assert_eq!(fallback["input"][0]["type"], "reasoning");
            assert!(fallback["input"].to_string().contains("test-ref"));
            guard.0.store(at == Revoke::BeforeRepair, Ordering::SeqCst);
            stream
                .write_all(&json_response(
                    400,
                    "Bad Request",
                    json!({"error":{"code":"invalid_encrypted_content"}}),
                ))
                .await
                .unwrap();
            drop(stream);
            if at == Revoke::Never {
                let repaired = http(&listener).await;
                assert!(repaired["input"].to_string().contains("test-ref"));
                assert_ne!(repaired["input"][0]["type"], "reasoning");
            }
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut invalidated = Vec::new();
        let tools = tools();
        let run = llm.stream_chat_with_policy(
            &messages,
            &tools,
            &tx,
            None,
            &mut invalidated,
            Some(&guard),
        );
        let (result, ()) = timeout(Duration::from_secs(5), async { tokio::join!(run, server) })
            .await
            .unwrap();
        if at == Revoke::Never {
            result.unwrap();
        } else {
            assert!(matches!(result, Err(AppError::Agent(reason)) if reason == "任务资料已撤销"));
        }
        if at == Revoke::BeforeFallback {
            assert!(invalidated.is_empty());
        } else {
            assert_eq!(invalidated, ["row"]);
        }
    }
}

#[tokio::test]
async fn renewed_socket_checks_before_sending_and_never_reuses_guarded_prefix() {
    for revoke in [true, false] {
        let (_permit, listener, cfg, mut agent) = setup().await;
        agent.options.prewarm = true;
        let llm = manager(&cfg, &agent);
        let guard = Guard::default();
        let server = async {
            let mut first = accept(&listener).await;
            let original = read(&mut first).await;
            assert!(original["input"].to_string().contains("test-ref"));
            guard.0.store(revoke, Ordering::SeqCst);
            reply(
                &mut first,
                json!({"type":"error","code":"websocket_connection_limit_reached"}),
            )
            .await;
            let mut next = accept(&listener).await;
            if revoke {
                assert!(matches!(
                    next.next().await,
                    None | Some(Err(_)) | Some(Ok(Message::Close(_)))
                ));
                return;
            }
            assert_eq!(read(&mut next).await["input"], original["input"]);
            reply(&mut next, completed("guarded")).await;
            let request = read(&mut next).await;
            assert!(request.get("previous_response_id").is_none());
            assert!(request["input"].to_string().contains("test-ref"));
            reply(&mut next, completed("fresh")).await;
        };
        let run = async {
            let (tx, _rx) = mpsc::unbounded_channel();
            let mut input = task_messages().to_vec();
            let result = llm
                .stream_chat_with_policy(&input, &tools(), &tx, None, &mut vec![], Some(&guard))
                .await;
            if revoke {
                assert!(
                    matches!(result, Err(AppError::Agent(reason)) if reason == "任务资料已撤销")
                );
                return;
            }
            // 保持前缀逐字相同，证明不是历史不匹配导致没有续传。
            input.push(result.unwrap());
            input.push(LlmMessage::user("继续"));
            llm.stream_chat_with_policy(&input, &tools(), &tx, None, &mut vec![], Some(&guard))
                .await
                .unwrap();
        };
        timeout(Duration::from_secs(5), async { tokio::join!(run, server) })
            .await
            .unwrap();
    }
}
