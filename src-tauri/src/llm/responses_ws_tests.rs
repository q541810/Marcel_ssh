//! 用本地 HTTP/1.1 与真实 WebSocket 帧检查发给上游的内容，不依赖外部 API。
use super::tests::*;
use super::*;
use crate::llm::{
    manager::{LlmManager, RetryPolicy},
    provider::AgentStream,
    registry::ResponsesWsOptions,
    responses_ws_frame::{eligible, Frame},
    responses_ws_pool::MAX_CONNECTIONS,
};
use futures::SinkExt;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::{Semaphore, SemaphorePermit},
    time::{timeout, Duration},
};
use tokio_tungstenite::{accept_async, tungstenite::Message, WebSocketStream};

#[path = "responses_send_guard_tests.rs"]
mod send_guard_tests;

type Socket = WebSocketStream<TcpStream>;

async fn setup() -> (
    SemaphorePermit<'static>,
    TcpListener,
    LlmConfig,
    AgentStream,
) {
    // 所有测试共用生产连接池，每个用例最多同时保留两条连接。让独立网关
    // 在测试入口等名额，避免用例互相淘汰续传连接，单个用例内部仍可并发。
    static GATEWAYS: Semaphore = Semaphore::const_new(MAX_CONNECTIONS / 2);
    let permit = GATEWAYS.acquire().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config();
    cfg.base_url = Some(format!("http://{}/v1", listener.local_addr().unwrap()));
    cfg.extra_headers
        .insert("X-Test-Routing".into(), "channel-a".into());
    let agent = AgentStream {
        channel_id: uuid::Uuid::new_v4().to_string(),
        conversation_id: uuid::Uuid::new_v4().to_string(),
        subtask: false,
        options: ResponsesWsOptions::default(),
    };
    (permit, listener, cfg, agent)
}

fn manager(cfg: &LlmConfig, agent: &AgentStream) -> LlmManager {
    LlmManager::new(cfg.clone())
        .unwrap()
        .with_agent(agent.clone())
}

async fn chat(llm: &LlmManager, messages: &[LlmMessage]) -> LlmMessage {
    let (tx, _rx) = mpsc::unbounded_channel();
    timeout(
        Duration::from_secs(5),
        llm.stream_chat(messages, &tools(), &tx, None),
    )
    .await
    .unwrap()
    .unwrap()
}

async fn accept(listener: &TcpListener) -> Socket {
    let (stream, _) = listener.accept().await.unwrap();
    accept_async(stream).await.unwrap()
}

async fn read(socket: &mut Socket) -> Value {
    let message = socket.next().await.unwrap().unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

async fn reply(socket: &mut Socket, event: Value) {
    socket
        .send(Message::Text(event.to_string().into()))
        .await
        .unwrap();
}

fn completed(id: &str) -> Value {
    json!({"type":"response.completed","response":{"id":id,"status":"completed","output":[
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"完成"}]}
    ]}})
}

async fn http(listener: &TcpListener) -> Value {
    let (mut stream, _) = listener.accept().await.unwrap();
    let raw = read_http_request(&mut stream).await;
    let (path, body) = request_line_and_body(&raw);
    assert_eq!(path, "/v1/responses");
    stream
        .write_all(&sse_response(&[completed("http")]))
        .await
        .unwrap();
    body
}

fn no_ws_channel() -> Value {
    json!({"type":"error","status":503,"error":{
        "type":"new_api_error","code":"model_not_found","message":"没有可用渠道"
    }})
}

#[tokio::test]
async fn mixed_models_keep_independent_connections_and_only_cool_the_rejected_model() {
    let (_permit, listener, cfg, mut agent) = setup().await;
    agent.options.lite_tools = true;
    let mut other = cfg.clone();
    other.model = "http-only".into();
    let mut history = vec![LlmMessage::user("开始")];
    let server = tokio::spawn(async move {
        let mut first = accept(&listener).await;
        let initial = read(&mut first).await;
        reply(&mut first, completed("one")).await;
        let mut second = accept(&listener).await;
        let request = read(&mut second).await;
        assert_eq!(request["model"], "http-only");
        assert!(request.get("previous_response_id").is_none());
        assert_eq!(request["input"][0]["type"], "additional_tools");
        reply(&mut second, no_ws_channel()).await;
        let fallback = http(&listener).await;
        assert_eq!(fallback["model"], "http-only");
        assert_eq!(fallback["input"].as_array().unwrap().len(), 3);
        assert!(fallback["tools"].is_array());
        assert!(fallback.get("prompt_cache_key").is_none());
        assert!(fallback.get("client_metadata").is_none());
        let delta = read(&mut first).await;
        assert_eq!(delta["model"], initial["model"]);
        assert_eq!(delta["previous_response_id"], "one");
        assert_eq!(delta["input"].as_array().unwrap().len(), 3);
        reply(&mut first, completed("two")).await;
        let cooled = http(&listener).await;
        assert_eq!(cooled["model"], "http-only");
        assert_eq!(cooled["input"].as_array().unwrap().len(), 7);
    });
    for model in [&cfg, &other, &cfg, &other] {
        history.push(chat(&manager(model, &agent), &history).await);
        history.push(LlmMessage::user("继续"));
    }
    server.await.unwrap();
}

#[tokio::test]
async fn switching_between_two_ws_models_resumes_both_on_their_own_socket() {
    let (_permit, listener, cfg, agent) = setup().await;
    let mut other = cfg.clone();
    other.extra_body = Some(json!({"model":"second"}));
    let server = tokio::spawn(async move {
        let mut first = accept(&listener).await;
        read(&mut first).await;
        reply(&mut first, completed("a")).await;
        let mut second = accept(&listener).await;
        assert_eq!(read(&mut second).await["model"], "second");
        reply(&mut second, completed("b")).await;
        for (socket, id) in [(&mut first, "a"), (&mut second, "b")] {
            let frame = read(socket).await;
            assert_eq!(frame["previous_response_id"], id);
            assert_eq!(frame["input"].as_array().unwrap().len(), 3);
            reply(socket, completed("ok")).await;
        }
    });
    let mut history = vec![LlmMessage::user("开始")];
    for model in [&cfg, &other, &cfg, &other] {
        history.push(chat(&manager(model, &agent), &history).await);
        history.push(LlmMessage::user("继续"));
    }
    server.await.unwrap();
}

#[tokio::test]
async fn rejected_delta_restores_original_http_and_http_failure_does_not_cool() {
    let (_permit, listener, mut cfg, mut agent) = setup().await;
    cfg.extra_body = Some(json!({"max_output_tokens":111320,"prompt_cache_key":"explicit"}));
    agent.options.lite_tools = true;
    let mut input = vec![LlmMessage::user("开始")];
    let llm = manager(&cfg, &agent);
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        read(&mut socket).await;
        reply(&mut socket, completed("before")).await;
        let delta = read(&mut socket).await;
        assert_eq!(delta["previous_response_id"], "before");
        assert_eq!(delta["input"].as_array().unwrap().len(), 1);
        reply(&mut socket, no_ws_channel()).await;
        let (mut stream, _) = listener.accept().await.unwrap();
        let raw = read_http_request(&mut stream).await;
        let (_, body) = request_line_and_body(&raw);
        stream
            .write_all(&json_response(404, "Not Found", json!({})))
            .await
            .unwrap();
        let mut fresh = accept(&listener).await;
        assert!(read(&mut fresh).await.get("previous_response_id").is_none());
        reply(&mut fresh, completed("recovered")).await;
        body
    });
    input.push(chat(&llm, &input).await);
    input.push(LlmMessage::user("继续"));
    let (tx, _rx) = mpsc::unbounded_channel();
    let err = llm
        .stream_chat(&input, &tools(), &tx, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("404"));
    chat(&llm, &input).await;
    assert_eq!(
        server.await.unwrap(),
        request_plan(&cfg, &input, &tools(), None, false).0
    );
}

#[tokio::test]
async fn model_cooldown_is_scoped_and_expires_without_sliding() {
    let (_permit, listener, cfg, agent) = setup().await;
    let server = tokio::spawn(async move {
        let mut ws = accept(&listener).await;
        read(&mut ws).await;
        reply(&mut ws, no_ws_channel()).await;
        let first = http(&listener).await;
        for _ in 0..2 {
            let mut isolated = accept(&listener).await;
            read(&mut isolated).await;
            reply(&mut isolated, completed("isolated")).await;
        }
        assert_eq!(http(&listener).await, first);
        let mut fresh = accept(&listener).await;
        assert!(read(&mut fresh).await.get("previous_response_id").is_none());
        reply(&mut fresh, completed("fresh")).await;
        assert_eq!(read(&mut fresh).await["previous_response_id"], "fresh");
        reply(&mut fresh, completed("resumed")).await;
    });
    let mut input = vec![LlmMessage::user("hi")];
    let llm = manager(&cfg, &agent);
    chat(&llm, &input).await;
    let mut other = agent.clone();
    other.conversation_id.push('2');
    chat(&manager(&cfg, &other), &input).await;
    let mut rotated = cfg.clone();
    rotated.api_key = "rotated".into();
    chat(&manager(&rotated, &agent), &input).await;
    // 第 4 分钟命中 HTTP，第 5 分钟后重新试 WS。网络 IO 期间保持时钟运行。
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(240)).await;
    tokio::time::resume();
    chat(&llm, &input).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::resume();
    input.push(chat(&llm, &input).await);
    input.push(LlmMessage::user("继续"));
    chat(&llm, &input).await;
    server.await.unwrap();
}

#[tokio::test]
async fn delayed_http_success_cannot_hide_a_new_ws_connection() {
    let (_permit, listener, cfg, agent) = setup().await;
    let (started, pending) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut rejected = accept(&listener).await;
        read(&mut rejected).await;
        reply(&mut rejected, no_ws_channel()).await;
        let (mut stream, _) = listener.accept().await.unwrap();
        assert!(read_http_request(&mut stream).await.starts_with(b"POST "));
        started.send(()).unwrap();
        let mut newer = accept(&listener).await;
        read(&mut newer).await;
        reply(&mut newer, completed("newer")).await;
        wait.await.unwrap();
        stream
            .write_all(&sse_response(&[completed("late")]))
            .await
            .unwrap();
        assert_eq!(read(&mut newer).await["previous_response_id"], "newer");
        reply(&mut newer, completed("ok")).await;
    });
    let llm = manager(&cfg, &agent);
    let start = [LlmMessage::user("开始")];
    let (_, reply) = tokio::join!(chat(&llm, &start), async {
        pending.await.unwrap();
        let reply = chat(&llm, &start).await;
        release.send(()).unwrap();
        reply
    });
    chat(&llm, &[start[0].clone(), reply, LlmMessage::user("继续")]).await;
    server.await.unwrap();
}

#[tokio::test]
async fn cancelling_while_waiting_for_http_headers_leaves_ws_available() {
    let (_permit, listener, cfg, agent) = setup().await;
    let (stop, mut cancel) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        read(&mut socket).await;
        reply(&mut socket, no_ws_channel()).await;
        let (mut stream, _) = listener.accept().await.unwrap();
        assert!(read_http_request(&mut stream).await.starts_with(b"POST "));
        stop.send(true).unwrap();
        let mut next = accept(&listener).await;
        read(&mut next).await;
        reply(&mut next, completed("ok")).await;
    });
    let llm = manager(&cfg, &agent);
    let input = [LlmMessage::user("hi")];
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(matches!(
        llm.stream_chat(&input, &tools(), &tx, Some(&mut cancel))
            .await,
        Err(crate::error::AppError::Cancelled(_))
    ));
    chat(&llm, &input).await;
    server.await.unwrap();
}

#[tokio::test]
async fn changing_credentials_retires_both_parked_and_in_flight_models() {
    let (_permit, listener, cfg, agent) = setup().await;
    let mut other = cfg.clone();
    other.model = "other".into();
    let mut rotated = other.clone();
    rotated.api_key = "rotated".into();
    let (started, pending) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut parked = accept(&listener).await;
        read(&mut parked).await;
        reply(&mut parked, completed("parked")).await;
        let mut busy = accept(&listener).await;
        read(&mut busy).await;
        started.send(()).unwrap();
        // 切换身份时不抢占正在生成的回复，新请求改用 HTTP。
        assert_eq!(http(&listener).await["model"], "other");
        reply(&mut busy, completed("busy")).await;
        for socket in [&mut parked, &mut busy] {
            assert!(!matches!(socket.next().await, Some(Ok(Message::Text(_)))));
        }
        for _ in 0..2 {
            let mut fresh = accept(&listener).await;
            let frame = read(&mut fresh).await;
            assert!(frame.get("previous_response_id").is_none());
            reply(&mut fresh, completed("ok")).await;
        }
    });
    let mut history = vec![LlmMessage::user("开始")];
    history.push(chat(&manager(&cfg, &agent), &history).await);
    history.push(LlmMessage::user("继续"));
    let llm = manager(&other, &agent);
    let (answer, _) = tokio::join!(chat(&llm, &history), async {
        pending.await.unwrap();
        chat(&manager(&rotated, &agent), &history).await
    });
    history.push(answer);
    history.push(LlmMessage::user("再来"));
    for model in [&cfg, &other] {
        chat(&manager(model, &agent), &history).await;
    }
    server.await.unwrap();
}

#[tokio::test]
async fn model_errors_with_a_response_or_another_status_never_fall_back() {
    let error = no_ws_channel()["error"].clone();
    for event in [
        json!({"type":"error","status":403,"error":error}),
        json!({"type":"error","status":429,"error":error}),
        json!({"type":"error","status":404,"error":error}),
        json!({"type":"error","status":503,"error":{"type":"server_error","code":"model_not_found"}}),
        json!({"type":"error","status":503,"error":{"type":"new_api_error","code":"upstream_error"}}),
        json!({"type":"error","error":{"status":503,"type":"new_api_error","code":"model_not_found"}}),
        json!({"type":"error","status":503,"response_id":"r","error":error}),
        json!({"type":"error","status":503,"response":{},"error":error}),
        json!({"type":"error","status":503,"error":{"type":"new_api_error","code":"model_not_found","response_id":"r"}}),
        json!({"type":"response.failed","status":503,"response":{"error":error}}),
    ] {
        let (_permit, listener, cfg, agent) = setup().await;
        let server = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            read(&mut socket).await;
            reply(&mut socket, event).await;
            let mut next = accept(&listener).await;
            read(&mut next).await;
            reply(&mut next, completed("ok")).await;
        });
        let llm = manager(&cfg, &agent);
        let input = [LlmMessage::user("hi")];
        let (tx, _rx) = mpsc::unbounded_channel();
        let err = llm
            .stream_chat(&input, &tools(), &tx, None)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Responses WebSocket 请求被拒绝"),
            "{err}"
        );
        chat(&llm, &input).await;
        server.await.unwrap();
    }
}

#[tokio::test]
async fn resumes_tool_output_and_user_across_tasks_then_rebuilds_on_history_change() {
    let (_permit, listener, mut cfg, agent) = setup().await;
    cfg.extra_body = Some(json!({"reasoning_effort":"low","max_output_tokens":111335}));
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_hdr_async(
            tcp,
            |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                assert_eq!(req.uri().path(), "/v1/responses");
                assert_eq!(req.headers()["authorization"], "Bearer test-key");
                assert_eq!(req.headers()["x-test-routing"], "channel-a");
                Ok(resp)
            },
        )
        .await
        .unwrap();
        let first = read(&mut ws).await;
        assert_eq!(first["type"], "response.create");
        assert_eq!(first["store"], false);
        assert_eq!(first["max_output_tokens"], 111335);
        assert!(first.get("stream").is_none());
        assert!(first.get("previous_response_id").is_none());
        assert!(first["prompt_cache_key"].is_string());
        reply(
            &mut ws,
            json!({"type":"response.created","response":{"id":"one"}}),
        )
        .await;
        reply(&mut ws,json!({"type":"response.completed","response":{"id":"one","output":[
            {"id":"rs","type":"reasoning","encrypted_content":"cipher","summary":[]},
            {"type":"function_call","name":"Read","id":"fc","call_id":"call","arguments":"{ \"path\": \"a\" }"}
        ]}})).await;
        let second = read(&mut ws).await;
        assert_eq!(second["previous_response_id"], "one");
        assert_eq!(
            second["input"],
            json!([{"type":"function_call_output","call_id":"call","output":"工具结果"}])
        );
        assert_eq!(first["tools"], second["tools"]);
        reply(&mut ws, completed("two")).await;
        let third = read(&mut ws).await;
        assert_eq!(third["previous_response_id"], "two");
        assert_eq!(third["input"], json!([{"role":"user","content":"继续"}]));
        assert_eq!(first["prompt_cache_key"], third["prompt_cache_key"]);
        reply(&mut ws, completed("three")).await;
        let fourth = read(&mut ws).await;
        assert!(fourth.get("previous_response_id").is_none());
        assert_eq!(fourth["input"][0]["content"], "历史已改写");
        reply(&mut ws, completed("four")).await;
    });
    let mut history = vec![LlmMessage::user("开始")];
    let llm = manager(&cfg, &agent);
    let msg = chat(&llm, &history).await;
    assert!(msg.provider_output.is_some());
    history.push(msg);
    history.push(LlmMessage {
        role: LlmRole::Tool,
        tool_call_id: Some("call".into()),
        ..LlmMessage::user("工具结果")
    });
    history.push(chat(&llm, &history).await);
    history.push(LlmMessage::user("继续"));
    let next_task = manager(&cfg, &agent);
    history.push(chat(&next_task, &history).await);
    history[0] = LlmMessage::user("历史已改写");
    history.push(LlmMessage::user("再来"));
    assert_eq!(chat(&next_task, &history).await.content, "完成");
    server.await.unwrap();
}

#[tokio::test]
async fn http_only_cools_and_auxiliary_requests_do_not_use_agent_state() {
    let (_permit, _, mut cfg, agent) = setup().await;
    let ok = sse_response(&[completed("ok")]);
    let (addr, requests) = serve(vec![
        json_response(426, "Upgrade Required", json!({})),
        ok.clone(),
        ok.clone(),
        ok,
    ])
    .await;
    cfg.base_url = Some(format!("http://{addr}/v1"));
    let llm = manager(&cfg, &agent);
    let input = [LlmMessage::user("hi")];
    for _ in 0..2 {
        assert_eq!(chat(&llm, &input).await.content, "完成");
    }
    llm.send_message(&input, &[], None).await.unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests[0].starts_with(b"GET /v1/responses "));
    let (_, first) = request_line_and_body(&requests[1]);
    let (_, second) = request_line_and_body(&requests[2]);
    assert_eq!(first, second);
    assert_eq!(first, request_plan(&cfg, &input, &tools(), None, false).0);
    assert!(first.get("previous_response_id").is_none());
    assert!(request_line_and_body(&requests[3])
        .1
        .get("prompt_cache_key")
        .is_none());
}

#[tokio::test]
async fn lite_rejection_restores_http_and_cools_only_lite_for_this_channel() {
    let (_permit, listener, cfg, mut agent) = setup().await;
    agent.options.lite_tools = true;
    let server = tokio::spawn(async move {
        let mut ws = accept(&listener).await;
        let first = read(&mut ws).await;
        assert_eq!(first["input"][0]["type"], "additional_tools");
        assert!(first.get("tools").is_none());
        reply(
            &mut ws,
            json!({"type":"error","error":{"code":"unsupported_value","param":"input[0].type"}}),
        )
        .await;
        let fallback = http(&listener).await;
        assert!(fallback["tools"].is_array());
        assert!(fallback.get("client_metadata").is_none());
        assert!(fallback.get("parallel_tool_calls").is_none());
        assert_eq!(fallback["input"].as_array().unwrap().len(), 1);
        let mut ws = accept(&listener).await;
        let next = read(&mut ws).await;
        assert!(next["tools"].is_array());
        assert_ne!(next["prompt_cache_key"], first["prompt_cache_key"]);
        reply(&mut ws, completed("ok")).await;
    });
    let input = [LlmMessage::user("测试")];
    chat(&manager(&cfg, &agent), &input).await;
    agent.conversation_id.push('2');
    chat(&manager(&cfg, &agent), &input).await;
    server.await.unwrap();
}

#[tokio::test]
async fn expired_previous_restores_full_input_without_ws_options() {
    let (_permit, listener, cfg, agent) = setup().await;
    let server = tokio::spawn(async move {
        let mut ws = accept(&listener).await;
        read(&mut ws).await;
        reply(&mut ws, completed("prev")).await;
        assert_eq!(read(&mut ws).await["previous_response_id"], "prev");
        reply(&mut ws,json!({"type":"response.failed","response":{"error":{"code":"previous_response_not_found"}}})).await;
        let restored = http(&listener).await;
        assert_eq!(restored["input"].as_array().unwrap().len(), 3);
        assert_eq!(restored["stream"], true);
        assert!(restored.get("previous_response_id").is_none());
    });
    let mut input = vec![LlmMessage::user("a")];
    let llm = manager(&cfg, &agent);
    input.push(chat(&llm, &input).await);
    input.push(LlmMessage::user("b"));
    chat(&llm, &input).await;
    server.await.unwrap();
}

#[tokio::test]
async fn streaming_keeps_full_request_only_for_prewarm() {
    for (prewarm, guarded) in [(false, false), (true, false), (true, true)] {
        let (_permit, listener, cfg, mut agent) = setup().await;
        let guard = send_guard_tests::Guard::default();
        let send_guard = guarded.then_some(&guard as &dyn RetryPolicy);
        agent.options.prewarm = prewarm;
        let http = LlmHttp::new(cfg).unwrap();
        let mut body = json!({
            "model":"m", "stream":true, "store":false, "prompt_cache_key":"key",
            "input":[
                {"role":"user","content":[{"type":"input_image","image_url":
                    format!("data:image/png;base64,{}", "A".repeat(128 * 1024))}]},
                {"type":"function_call_output","call_id":"call","output":"完整命令输出".repeat(4096)}
            ]
        });
        let original = body.clone();
        let (tx, mut rx) = mpsc::unbounded_channel();
        // 读到首段就取消，检查流尚未结束时保留的请求，不能靠收尾时释放通过测试。
        timeout(Duration::from_secs(5), async {
            tokio::select! {
                _ = crate::llm::responses_ws::try_stream(&http, &agent, &mut body, &tx, None, send_guard) => {
                    panic!("未收到终态事件就结束了请求");
                }
                _ = async {
                    let mut ws = accept(&listener).await;
                    assert_eq!(read(&mut ws).await["input"], original["input"]);
                    reply(&mut ws, json!({"type":"response.output_text.delta","delta":"首段"})).await;
                    assert!(matches!(rx.recv().await, Some(StreamEvent::TextDelta { text }) if text == "首段"));
                } => {}
            }
        }).await.unwrap();
        if prewarm && !guarded {
            assert_eq!(body, original);
        } else {
            assert!(body.is_null());
        }
    }
}

#[tokio::test]
async fn cancelled_request_discards_socket_and_no_response_is_replayed() {
    let (_permit, listener, cfg, agent) = setup().await;
    let (stop, mut cancel) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(async move {
        let mut ws = accept(&listener).await;
        read(&mut ws).await;
        stop.send(true).unwrap();
        let mut next = accept(&listener).await;
        assert!(read(&mut next).await.get("previous_response_id").is_none());
        reply(&mut next, completed("fresh")).await;
    });
    let llm = manager(&cfg, &agent);
    let input = [LlmMessage::user("hi")];
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(matches!(
        llm.stream_chat(&input, &tools(), &tx, Some(&mut cancel))
            .await,
        Err(crate::error::AppError::Cancelled(_))
    ));
    chat(&llm, &input).await;
    server.await.unwrap();
}

#[test]
fn lite_only_adds_new_functions_and_never_rounds_output_limits() {
    let a = json!({"type":"function","name":"A"});
    let b = json!({"type":"function","name":"B"});
    let mut body = json!({"model":"m","stream":true,"store":false,"prompt_cache_key":"s",
        "input":[{"role":"user","content":"a"}],"tools":[a],"max_output_tokens":111335});
    assert!(eligible(&body));
    let start = Frame::prepare(&body, None, true, false);
    let prev = start.complete("r".into(), &[]);
    body["tools"] = json!([b, a]);
    let delta = Frame::prepare(&body, Some(&prev), true, false);
    let parsed = body_json(&delta.payload);
    assert_eq!(parsed["previous_response_id"], "r");
    assert_eq!(parsed["input"][0]["tools"][0]["tools"], json!([b]));
    assert_eq!(parsed["max_output_tokens"], 111335);
    body["max_output_tokens"] = json!(111320);
    assert!(!Frame::prepare(&body, Some(&prev), true, false).delta);
    body["max_output_tokens"] = json!(111335);
    body["tools"] = json!([b]);
    assert!(!Frame::prepare(&body, Some(&prev), true, false).delta);
    body["parallel_tool_calls"] = json!(true);
    assert!(!Frame::prepare(&body, None, true, false).declaration);
    body["conversation"] = json!("external");
    assert!(!eligible(&body));
}

fn body_json(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}

#[tokio::test]
async fn prewarm_on_rotation_uses_an_independent_connection_and_no_generation() {
    let (_permit, listener, cfg, mut agent) = setup().await;
    agent.options.prewarm = true;
    let (ready, prepared) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut ws = accept(&listener).await;
        for _ in 0..15 {
            let request = read(&mut ws).await;
            assert!(request.get("generate").is_none());
            reply(&mut ws, completed("old")).await;
        }
        let mut new = accept(&listener).await;
        let init = read(&mut new).await;
        assert_eq!(init["generate"], false);
        assert!(init.get("previous_response_id").is_none());
        reply(
            &mut new,
            json!({"type":"response.completed","response":{"id":"warm","output":[]}}),
        )
        .await;
        // 验证预热已经转入空闲心跳，避免依赖任意 sleep。
        new.send(Message::Ping(vec![1].into())).await.unwrap();
        assert!(matches!(
            new.next().await.unwrap().unwrap(),
            Message::Pong(_)
        ));
        ready.send(()).unwrap();
        let request = read(&mut new).await;
        assert_eq!(request["previous_response_id"], "warm");
        assert_eq!(request["input"].as_array().unwrap().len(), 2);
        assert!(request.get("generate").is_none());
        reply(&mut new, completed("next")).await;
    });
    let llm = manager(&cfg, &agent);
    let mut input = vec![LlmMessage::user("开始")];
    for i in 0..15 {
        if i > 0 {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(240)).await;
            tokio::time::resume();
        }
        input.push(chat(&llm, &input).await);
        input.push(LlmMessage::user("继续"));
    }
    timeout(Duration::from_secs(5), prepared)
        .await
        .unwrap()
        .unwrap();
    chat(&llm, &input).await;
    server.await.unwrap();
}

#[tokio::test]
async fn first_event_lifetime_rejection_renews_once_then_goes_to_http() {
    let (_permit, listener, cfg, agent) = setup().await;
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let mut socket = accept(&listener).await;
            assert!(read(&mut socket)
                .await
                .get("previous_response_id")
                .is_none());
            reply(
                &mut socket,
                json!({"type":"error","code":"websocket_connection_limit_reached"}),
            )
            .await;
        }
        assert!(http(&listener).await["input"].is_array());
    });
    chat(&manager(&cfg, &agent), &[LlmMessage::user("a")]).await;
    server.await.unwrap();
}

#[tokio::test]
async fn first_event_rejected_full_ticket_repairs_once_without_sending_it_again() {
    let (_permit, listener, cfg, agent) = setup().await;
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        assert_eq!(read(&mut socket).await["input"][0]["type"], "reasoning");
        let err = json!({"type":"error","error":{"code":"invalid_encrypted_content"}});
        reply(&mut socket, err).await;
        let request = http(&listener).await;
        assert!(request["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["type"] != "reasoning"));
    });
    let llm = manager(&cfg, &agent);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut invalidated = Vec::new();
    llm.stream_chat_with_invalidation(
        &[ticketed_assistant(&cfg, "row")],
        &tools(),
        &tx,
        None,
        &mut invalidated,
    )
    .await
    .unwrap();
    assert_eq!(invalidated, vec!["row"]);
    server.await.unwrap();
}

#[tokio::test]
async fn disconnect_after_text_only_replays_with_a_manager_retry() {
    let (_permit, listener, mut cfg, agent) = setup().await;
    cfg.max_retries = 1;
    let server = tokio::spawn(async move {
        let mut ws = accept(&listener).await;
        read(&mut ws).await;
        reply(
            &mut ws,
            json!({"type":"response.output_text.delta","delta":"半截"}),
        )
        .await;
        drop(ws);
        assert_eq!(http(&listener).await["input"].as_array().unwrap().len(), 1);
    });
    let llm = manager(&cfg, &agent);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let msg = llm
        .stream_chat(&[LlmMessage::user("hi")], &tools(), &tx, None)
        .await
        .unwrap();
    assert_eq!(msg.content, "完成");
    drop(tx);
    let mut discarded = 0;
    while let Some(ev) = rx.recv().await {
        if matches!(
            ev,
            StreamEvent::Retrying {
                discard_partial: true,
                ..
            }
        ) {
            discarded += 1;
        }
    }
    assert_eq!(discarded, 1);
    server.await.unwrap();
}

#[tokio::test]
async fn route_change_never_reuses_old_credentials_or_previous_id() {
    let (_permit, listener, mut cfg, agent) = setup().await;
    let server = tokio::spawn(async move {
        for expected in ["Bearer test-key", "Bearer rotated", "Bearer test-key"] {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_hdr_async(
                tcp,
                |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                    assert_eq!(req.headers()["authorization"], expected);
                    Ok(resp)
                },
            )
            .await
            .unwrap();
            let frame = read(&mut ws).await;
            assert!(frame.get("previous_response_id").is_none());
            assert_eq!(frame["prompt_cache_key"], "custom");
            reply(&mut ws, completed("id")).await;
            // 旧连接要等到客户端切换身份时才主动释放。
            if frame["input"].as_array().unwrap().len() < 5 {
                assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))));
            }
        }
    });
    cfg.extra_body = Some(json!({"prompt_cache_key":"custom"}));
    let mut history = Vec::new();
    for key in ["test-key", "rotated", "test-key"] {
        cfg.api_key = key.into();
        history.push(LlmMessage::user("新消息"));
        history.push(chat(&manager(&cfg, &agent), &history).await);
    }
    server.await.unwrap();
}

#[tokio::test]
async fn explicit_rejection_after_created_does_not_duplicate_the_request() {
    let (_permit, listener, cfg, agent) = setup().await;
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        read(&mut socket).await;
        reply(
            &mut socket,
            json!({"type":"response.created","response":{"id":"a"}}),
        )
        .await;
        reply(&mut socket,json!({"type":"error","error":{"code":"websocket_connection_limit_reached","message":"late failure"}})).await;
    });
    let llm = manager(&cfg, &agent);
    let (tx, _rx) = mpsc::unbounded_channel();
    let err = llm
        .stream_chat(&[LlmMessage::user("hi")], &tools(), &tx, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("late failure"));
    server.await.unwrap();
}

#[tokio::test]
async fn large_request_is_one_text_message_and_resumes_on_the_same_socket() {
    use tokio_tungstenite::{accept_async_with_config, tungstenite::protocol::WebSocketConfig};

    let (_permit, listener, cfg, agent) = setup().await;
    let text = "连续输出🙂abc".repeat(50_000);
    let mut history = vec![LlmMessage::user(text.clone())];
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        // 帧上限小于完整请求，单帧发送会被拒绝。服务端应只收到一条完整的 JSON 文本。
        let limits = WebSocketConfig::default().max_frame_size(Some(256 * 1024));
        let mut ws = accept_async_with_config(stream, Some(limits))
            .await
            .unwrap();
        let Message::Text(first) = ws.next().await.unwrap().unwrap() else {
            panic!("预期一条文本消息");
        };
        let request: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(request["type"], "response.create");
        assert_eq!(request["input"][0]["content"], text);
        reply(&mut ws, completed("large")).await;
        let next = read(&mut ws).await;
        assert_eq!(next["previous_response_id"], "large");
        assert_eq!(next["input"], json!([{"role":"user","content":"继续"}]));
        reply(&mut ws, completed("next")).await;
    });
    let llm = manager(&cfg, &agent);
    history.push(chat(&llm, &history).await);
    history.push(LlmMessage::user("继续"));
    assert_eq!(chat(&llm, &history).await.content, "完成");
    server.await.unwrap();
}

#[tokio::test]
async fn explicit_message_limit_uses_full_http_without_ws_business_frame() {
    let (_permit, listener, cfg, agent) = setup().await;
    let text = "超出网关大小".repeat(32_000);
    let input = LlmMessage::user(text.clone());
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_hdr_async(
            tcp,
            |_: &tokio_tungstenite::tungstenite::handshake::server::Request,
             mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                let limit = "300000".parse().unwrap(); // 大于单帧，小于整条消息
                resp.headers_mut()
                    .insert("x-codex-websocket-max-message-bytes", limit);
                Ok(resp)
            },
        )
        .await
        .unwrap();
        assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))));
        assert_eq!(http(&listener).await["input"][0]["content"], text);
    });
    chat(&manager(&cfg, &agent), &[input]).await;
    server.await.unwrap();
}

#[tokio::test]
async fn upgrade_routes_credentials_to_the_configured_virtual_host() {
    let (_permit, listener, mut cfg, agent) = setup().await;
    cfg.extra_headers
        .insert("Host".into(), "tenant.example".into());
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_hdr_async(
            tcp,
            |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                assert_eq!(req.headers()["host"], "tenant.example");
                assert_eq!(req.headers()["authorization"], "Bearer test-key");
                Ok(resp)
            },
        )
        .await
        .unwrap();
        read(&mut ws).await;
        reply(&mut ws, completed("tenant")).await;
    });
    chat(&manager(&cfg, &agent), &[LlmMessage::user("hi")]).await;
    server.await.unwrap();
}

#[tokio::test]
async fn first_event_http_status_uses_manager_budget_without_exposing_error_body() {
    let (_permit, listener, mut cfg, agent) = setup().await;
    cfg.max_retries = 1;
    cfg.retry_http_statuses = "500-599".into();
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        let first = read(&mut socket).await;
        reply(
            &mut socket,
            json!({"type":"error","status":503,"error":{"message":"private detail"}}),
        )
        .await;
        let mut next = accept(&listener).await;
        assert_eq!(read(&mut next).await, first);
        reply(&mut next, completed("ok")).await;
    });
    let (tx, mut rx) = mpsc::unbounded_channel();
    let llm = manager(&cfg, &agent);
    let msg = timeout(
        Duration::from_secs(5),
        llm.stream_chat(&[LlmMessage::user("hi")], &tools(), &tx, None),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(msg.content, "完成");
    assert!(matches!(rx.recv().await, Some(StreamEvent::Retrying {
        attempt:1, discard_partial:false, last_error, ..
    }) if last_error.contains("503") && !last_error.contains("private detail")));
    server.await.unwrap();
}

#[tokio::test]
async fn nested_429_respects_opt_out_and_status_after_created_does_not_restart() {
    for started in [false, true] {
        let (_permit, listener, mut cfg, agent) = setup().await;
        cfg.max_retries = 1;
        cfg.retry_http_statuses = "500-599".into();
        let server = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            drop(listener);
            read(&mut socket).await;
            if started {
                reply(
                    &mut socket,
                    json!({"type":"response.created","response":{"id":"r"}}),
                )
                .await;
                reply(&mut socket, no_ws_channel()).await;
            } else {
                reply(&mut socket, json!({"type":"response.failed","response":{"error":{"status":429,"code":"rate_limit_exceeded","message":"private detail"}}})).await;
            }
        });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let err = manager(&cfg, &agent)
            .stream_chat(&[LlmMessage::user("hi")], &tools(), &tx, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(rx.try_recv().is_err(), "unexpected retry");
        if started {
            assert!(err.contains("没有可用渠道"), "{err}");
        } else {
            assert!(err.contains("429") && !err.contains("private detail"));
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn first_event_400_keeps_overflow_signal_without_exposing_provider_text() {
    for error in [
        json!({"code":"invalid_request_error","message":"maximum context length exceeded: private detail"}),
        json!({"code":"context_limit","message":"private detail"}),
    ] {
        let (_permit, listener, cfg, agent) = setup().await;
        let server = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            read(&mut socket).await;
            reply(
                &mut socket,
                json!({"type":"error","status":400,"error":error}),
            )
            .await;
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let err = manager(&cfg, &agent)
            .stream_chat(&[LlmMessage::user("hi")], &tools(), &tx, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("400") && err.contains("context_length_exceeded"));
        assert!(!err.contains("private detail"));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn status_other_than_400_cannot_invalidate_a_reasoning_ticket() {
    let (_permit, listener, cfg, agent) = setup().await;
    let server = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        drop(listener);
        read(&mut socket).await;
        reply(
            &mut socket,
            json!({"type":"error","status":503,"error":{"code":"invalid_encrypted_content"}}),
        )
        .await;
    });
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut invalidated = Vec::new();
    let err = manager(&cfg, &agent)
        .stream_chat_with_invalidation(
            &[ticketed_assistant(&cfg, "row")],
            &tools(),
            &tx,
            None,
            &mut invalidated,
        )
        .await
        .unwrap_err();
    assert!(invalidated.is_empty());
    assert!(err.to_string().contains("503"));
    server.await.unwrap();
}

#[tokio::test]
async fn lite_injected_parent_rejection_falls_back_and_cools_lite() {
    for param in ["client_metadata", "reasoning", "parallel_tool_calls"] {
        let (_permit, listener, cfg, mut agent) = setup().await;
        agent.options.lite_tools = true;
        let server = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            assert!(read(&mut socket).await.get(param).is_some());
            reply(&mut socket, json!({"type":"error","status":400,"error":{"code":"unsupported_parameter","param":param}})).await;
            let fallback = http(&listener).await;
            assert!(fallback.get(param).is_none());
            assert!(fallback["tools"].is_array());
            let mut next = accept(&listener).await;
            assert!(read(&mut next).await["tools"].is_array());
            reply(&mut next, completed("ok")).await;
        });
        let llm = manager(&cfg, &agent);
        for _ in 0..2 {
            chat(&llm, &[LlmMessage::user("hi")]).await;
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn user_owned_lite_parameters_are_not_retried_or_cooled() {
    for param in [
        "client_metadata",
        "reasoning",
        "parallel_tool_calls",
        "reasoning.context",
        "client_metadata.ws_request_header_x_openai_internal_codex_responses_lite",
    ] {
        let (_permit, listener, mut cfg, mut agent) = setup().await;
        agent.options.lite_tools = true;
        cfg.extra_body = Some(json!({
            "client_metadata":{"ws_request_header_x_openai_internal_codex_responses_lite":"true"},
            "reasoning":{"context":"all_turns"},
            "parallel_tool_calls":false
        }));
        let server = tokio::spawn(async move {
            let mut socket = accept(&listener).await;
            assert_eq!(
                read(&mut socket).await["input"][0]["type"],
                "additional_tools"
            );
            reply(&mut socket, json!({"type":"error","status":400,"error":{"code":"unsupported_parameter","param":param}})).await;
            let mut next = accept(&listener).await;
            assert_eq!(
                read(&mut next).await["input"][0]["type"],
                "additional_tools"
            );
            reply(&mut next, completed("ok")).await;
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let llm = manager(&cfg, &agent);
        let input = [LlmMessage::user("hi")];
        let err = llm
            .stream_chat(&input, &tools(), &tx, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported_parameter"), "{err}");
        chat(&llm, &input).await;
        server.await.unwrap();
    }
}
