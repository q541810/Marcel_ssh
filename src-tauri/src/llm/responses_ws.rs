//! Responses 的 WebSocket 传输。只有握手未成功、发送前绕过、首事件明确拒绝
//! 才能切回完整 HTTP。发出后断线交给 manager 决定是否重试。
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures::{SinkExt, StreamExt};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{json, Value};
use tokio::{
    sync::mpsc,
    time::{timeout, Instant},
};
use tokio_tungstenite::{
    tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::{
            frame::{
                coding::{Data, OpCode},
                Frame as WsFrame,
            },
            Role,
        },
        Bytes, Message, Utf8Bytes,
    },
    WebSocketStream,
};

use super::{
    error::{is_context_overflow_error, LlmError, RequestPhase},
    manager::RetryPolicy,
    provider::{check_send, AgentStream, LlmMessage},
    responses::assistant_items,
    responses_replay::{assistant_replay, is_encrypted_rejection},
    responses_stream::ResponsesStream,
    responses_ws_frame::{digest, eligible, Frame, Key},
    responses_ws_pool::{cooling, defer, Connection, ConnectionKey, Feature, Lease},
    stream_common::TextSink,
    streaming::StreamEvent,
    transport::LlmHttp,
};

const ROTATE_AFTER: Duration = Duration::from_secs(55 * 60);
const BETA: &str = "responses_websockets=2026-02-06";
type Outcome = (Result<LlmMessage, LlmError>, RequestPhase);

pub(super) enum HttpFallback {
    Standard,
    ModelUnavailable(Key),
}

impl HttpFallback {
    pub fn accepted(self) {
        if let Self::ModelUnavailable(key) = self {
            defer(Feature::Model, key);
        }
    }
}

pub(super) fn cache_key(agent: &AgentStream) -> String {
    // 对话身份无需发送原始 ID。主任务与子任务、分叉和不同渠道互不借用。
    let key = digest((&agent.channel_id, &agent.conversation_id, agent.subtask));
    URL_SAFE_NO_PAD.encode(key)
}

struct Route {
    key: ConnectionKey,
    channel: Key,
    url: String,
    headers: HeaderMap,
}

impl Route {
    fn new(http: &LlmHttp, agent: &AgentStream, body: &Value) -> Option<Self> {
        let config = http.config();
        let lane = digest((&agent.conversation_id, agent.subtask));
        let url = http.url("/responses");
        let channel = digest((
            &agent.channel_id,
            &url,
            &config.api_key,
            &config.extra_headers,
        ));
        let route = digest((lane, channel, &body["prompt_cache_key"], agent.options));
        // 网关可能把连接锁到首轮模型。以合并 extra_body 后实际发出的模型为准。
        let key = ConnectionKey {
            lane,
            route,
            model: digest((route, &body["model"])),
        };
        let mut headers = http.build_headers().ok()?;
        // 自定义 Host 是渠道路由的一部分。和 HTTP 一样，只有未指定时才让 reqwest 从 URL 生成。
        for name in [
            "content-type",
            "content-length",
            "transfer-encoding",
            "connection",
            "upgrade",
            "sec-websocket-key",
            "sec-websocket-version",
            "sec-websocket-protocol",
            "sec-websocket-extensions",
        ] {
            headers.remove(name);
        }
        if !headers
            .get("openai-beta")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("responses_websockets="))
        {
            headers.append("openai-beta", HeaderValue::from_static(BETA));
        }
        Some(Self {
            key,
            channel,
            url,
            headers,
        })
    }

    async fn connect(&self) -> Option<Connection> {
        timeout(Duration::from_secs(3), self.upgrade())
            .await
            .ok()
            .flatten()
    }

    async fn upgrade(&self) -> Option<Connection> {
        // reqwest 负责与普通请求相同的平台证书、TLS 和系统代理。禁止带着渠道头跟随重定向。
        let client = reqwest::Client::builder()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .build()
            .ok()?;
        let nonce = generate_key();
        let response = client
            .get(&self.url)
            .headers(self.headers.clone())
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Key", &nonce)
            .header("Sec-WebSocket-Version", "13")
            .send()
            .await
            .ok()?;
        let headers = response.headers();
        if response.status() != reqwest::StatusCode::SWITCHING_PROTOCOLS
            || !headers
                .get("upgrade")?
                .to_str()
                .ok()?
                .eq_ignore_ascii_case("websocket")
            || !headers
                .get("connection")?
                .to_str()
                .ok()?
                .split(',')
                .any(|s| s.trim().eq_ignore_ascii_case("upgrade"))
            || headers.get("sec-websocket-accept")?.to_str().ok()?
                != derive_accept_key(nonce.as_bytes())
            || headers.contains_key("sec-websocket-extensions")
            || headers.contains_key("sec-websocket-protocol")
        {
            return None;
        }
        let max_bytes = headers
            .get("x-codex-websocket-max-message-bytes")
            .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
            .filter(|n| *n > 0);
        let io = response.upgrade().await.ok()?;
        let socket = WebSocketStream::from_raw_socket(io, Role::Client, None).await;
        Some(Connection {
            socket,
            started: Instant::now(),
            max_bytes,
            previous: None,
        })
    }
}

fn network_error() -> LlmError {
    LlmError::Network("Responses WebSocket 在响应完成前断开".into())
}

async fn send(conn: &mut Connection, frame: &mut Frame) -> Result<(), LlmError> {
    // tungstenite 按帧扩容写缓冲，部分写入时搬动剩余字节，连接归池后也保留容量。
    // 大请求分帧发送同一条文本消息，整条消息的大小检查和首事件超时仍由外层负责。
    const FRAME_BYTES: usize = 256 * 1024;
    let text = Utf8Bytes::from(std::mem::take(&mut frame.payload));
    if text.len() <= FRAME_BYTES {
        return conn
            .socket
            .send(Message::Text(text))
            .await
            .map_err(|_| network_error());
    }

    let bytes: &Bytes = text.as_ref();
    let mut start = 0;
    let mut opcode = Data::Text;
    while start < text.len() {
        let mut end = (start + FRAME_BYTES).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let part = WsFrame::message(
            bytes.slice(start..end),
            OpCode::Data(opcode),
            end == text.len(),
        );
        conn.socket
            .send(Message::Frame(part))
            .await
            .map_err(|_| network_error())?;
        opcode = Data::Continue;
        start = end;
    }
    Ok(())
}

async fn receive(conn: &mut Connection) -> Result<Value, LlmError> {
    loop {
        match conn.socket.next().await {
            Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => {
                let event =
                    serde_json::from_slice::<Value>(&message.into_data()).map_err(|_| {
                        LlmError::ParseError("Responses WebSocket 事件不是合法 JSON".into())
                    })?;
                if !event["type"].is_string() {
                    return Err(LlmError::ParseError(
                        "Responses WebSocket 事件缺少类型".into(),
                    ));
                }
                return Ok(event);
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => return Err(network_error()),
        }
    }
}

fn too_large(conn: &Connection, frame: &Frame) -> bool {
    conn.max_bytes.is_some_and(|max| frame.payload.len() > max)
}

enum Rejected {
    Lifetime,
    Previous,
    Lite,
    ModelUnavailable,
    Ticket,
    CacheKey,
    Http { status: u16, detail: &'static str },
}

/// 仅检查首事件。请求级错误有明确状态时交给 manager 的 HTTP 重试策略。
fn rejection(event: &Value, frame: &Frame, original: &Value) -> Option<Rejected> {
    let error = match event["type"].as_str()? {
        "error" => event.get("error").unwrap_or(event),
        "response.failed" => &event["response"]["error"],
        _ => return None,
    };
    let status = [&event["status"], &error["status"]]
        .into_iter()
        .filter_map(Value::as_u64)
        .find(|s| (400..600).contains(s))
        .map(|s| s as u16);
    let param = error["param"].as_str().unwrap_or_default();
    let code = error["code"].as_str().unwrap_or_default();
    match code {
        // New API 可以先完成握手，再发现该模型没有 WS 渠道。普通 503 和已经
        // 分配给响应的错误都不能证明尚未生成，不在适配器中补发。
        "model_not_found"
            if event["type"] == "error"
                && event["status"] == 503
                && error["type"] == "new_api_error"
                && event["response"].is_null()
                && event["response_id"].is_null()
                && error["response_id"].is_null() =>
        {
            Some(Rejected::ModelUnavailable)
        }
        "websocket_connection_limit_reached" => Some(Rejected::Lifetime),
        "unsupported_parameter" if param == "prompt_cache_key" => Some(Rejected::CacheKey),
        "previous_response_not_found" if frame.delta => Some(Rejected::Previous),
        "unsupported_parameter" if frame.delta && param == "previous_response_id" => {
            Some(Rejected::Previous)
        }
        "unsupported_parameter" | "unsupported_value" if frame.lite_injected(original, param) => {
            Some(Rejected::Lite)
        }
        _ if (frame.sent_reasoning || frame.delta)
            && is_encrypted_rejection(
                status.unwrap_or(400),
                &json!({"error":error}).to_string(),
            ) =>
        {
            // 增量未发送历史密文，不能凭上游的连接状态作废本地票。完整请求被拒则直接去票。
            Some(if frame.delta {
                Rejected::Previous
            } else {
                Rejected::Ticket
            })
        }
        // 错误体可能包含密文或请求内容。只传递已知诊断，避免上层把任意正文再次当成回程票拒绝。
        _ => status.map(|status| {
            // 部分网关只有 message 提及超窗，脱敏前保留 Agent 触发压缩所需的信号。
            let message = error["message"]
                .as_str()
                .or_else(|| event["message"].as_str());
            let detail = if is_context_overflow_error(code)
                || message.is_some_and(is_context_overflow_error)
            {
                "context_length_exceeded"
            } else {
                match code {
                    "unsupported_parameter" => "unsupported_parameter",
                    "unsupported_value" => "unsupported_value",
                    _ => "Responses WebSocket 请求被拒绝",
                }
            };
            Rejected::Http { status, detail }
        }),
    }
}

fn completed_id(event: &Value, created: Option<&str>) -> Option<String> {
    let response = &event["response"];
    if event["type"] != "response.completed"
        || response.get("status").is_some_and(|s| s != "completed")
    {
        return None;
    }
    let id = response.get("id").map(Value::as_str).unwrap_or(created)?;
    if id.trim().is_empty() || created.is_some_and(|first| first != id) {
        return None;
    }
    Some(id.to_owned())
}

/// 跳过未知类型、拒答、未完成调用和无法完整回放的输出，避免用 ID 带回本地已经丢弃的内容。
fn replayable(item: &Value) -> bool {
    if item
        .get("status")
        .is_some_and(|status| status != "completed")
    {
        return false;
    }
    let nonempty = |key: &str| item[key].as_str().is_some_and(|s| !s.is_empty());
    match item["type"].as_str() {
        Some("reasoning") => nonempty("encrypted_content") && nonempty("id"),
        Some("function_call") => {
            nonempty("name")
                && nonempty("call_id")
                && item.get("namespace").is_none_or(|v| v == "functions")
                && item["arguments"]
                    .as_str()
                    .is_some_and(|s| serde_json::from_str::<Value>(s).is_ok())
        }
        Some("message") => {
            item["role"] == "assistant"
                && item["content"].as_array().is_some_and(|parts| {
                    !parts.is_empty()
                        && parts
                            .iter()
                            .all(|v| v["type"] == "output_text" && v["text"].is_string())
                })
        }
        _ => false,
    }
}

async fn warm(route: &Route, mut frame: Frame) -> Option<Connection> {
    let mut conn = route.connect().await?;
    if too_large(&conn, &frame) {
        return None;
    }
    send(&mut conn, &mut frame).await.ok()?;
    let mut created = None;
    loop {
        let event = receive(&mut conn).await.ok()?;
        match event["type"].as_str()? {
            "response.created" => created = event["response"]["id"].as_str().map(str::to_owned),
            "response.in_progress" => (),
            "response.completed" if event["response"]["output"].as_array()?.is_empty() => {
                let id = completed_id(&event, created.as_deref())?;
                conn.previous = Some(frame.complete(id, &[]));
                return Some(conn);
            }
            // 中转忽略 generate:false 时立即关掉预热，任何事件都不发往前台。
            _ => return None,
        }
    }
}

fn retire(lease: Lease, route: Route, body: Value, lite: bool) {
    lease.park(async move {
        // 轮换时把完整请求转移给后台任务，前台不等待长历史重新编码。
        let warmup = Frame::prepare(&body, None, lite, true);
        drop(body);
        let conn = timeout(Duration::from_secs(15), warm(&route, warmup))
            .await
            .ok()
            .flatten();
        if conn.is_none() {
            defer(Feature::Prewarm, route.channel);
        }
        conn
    });
}

pub(super) async fn try_stream(
    http: &LlmHttp,
    agent: &AgentStream,
    body: &mut Value,
    tx: &mpsc::UnboundedSender<StreamEvent>,
    sink: Option<TextSink<'_>>,
    send_guard: Option<&dyn RetryPolicy>,
) -> Result<Outcome, HttpFallback> {
    if !eligible(body) {
        return Err(HttpFallback::Standard);
    }
    let route = Route::new(http, agent, body).ok_or(HttpFallback::Standard)?;
    let (lease, mut available) = Lease::acquire(route.key)
        .await
        .ok_or(HttpFallback::Standard)?;
    let lite = agent.options.lite_tools && !cooling(Feature::Lite, route.channel);
    // 后台预热会另发一次完整正文，其执行期可能超过本次任务的授权。
    let prewarm = agent.options.prewarm && send_guard.is_none();
    let mut renewed = false;
    'connect: loop {
        let mut conn = match available.take() {
            Some(c) => c,
            None => match route.connect().await {
                Some(c) => c,
                None => {
                    defer(Feature::Upgrade, route.key.model);
                    log::debug!("Responses WS 握手失败，改走 HTTP");
                    return Err(HttpFallback::Standard);
                }
            },
        };
        let mut frame = Frame::prepare(body, conn.previous.take().as_ref(), lite, false);
        if too_large(&conn, &frame) {
            return Err(HttpFallback::Standard);
        }
        // 换连接也会回到这里。授权失效不是握手失败，不能触发 HTTP 回退或渠道冷却。
        if let Err(error) = check_send(send_guard).await {
            return Ok((Err(error), RequestPhase::Probing));
        }
        let mut phase = RequestPhase::Probing;
        let mut state = ResponsesStream::new();
        let mut created = None;
        let wait = http.first_byte_timeout();
        let started = Instant::now();
        log::debug!(
            "Responses WS {} items={} bytes={}",
            if frame.delta { "delta" } else { "full" },
            frame.count,
            frame.payload.len()
        );
        let mut first = true;
        loop {
            // Ping 不能延长等待业务事件的期限。
            let received = timeout(wait, async {
                if first {
                    send(&mut conn, &mut frame).await?;
                }
                receive(&mut conn).await
            })
            .await
            .unwrap_or_else(|_| {
                Err(LlmError::Timeout {
                    detail: format!("Responses WebSocket 等待响应超过 {} 秒", wait.as_secs()),
                })
            });
            let event = match received {
                Ok(event) => event,
                Err(e) => {
                    defer(Feature::Upgrade, route.key.model);
                    return Ok((Err(e), phase));
                }
            };
            if first {
                first = false;
                log::debug!(
                    "Responses WS 首事件耗时 {}ms",
                    started.elapsed().as_millis()
                );
                match rejection(&event, &frame, body) {
                    Some(Rejected::Lifetime) if !renewed => {
                        renewed = true;
                        continue 'connect;
                    }
                    Some(Rejected::Lite) => {
                        defer(Feature::Lite, route.channel);
                        return Err(HttpFallback::Standard);
                    }
                    Some(Rejected::ModelUnavailable) => {
                        log::debug!("Responses WS 无可用模型渠道，改走 HTTP");
                        return Err(HttpFallback::ModelUnavailable(route.key.model));
                    }
                    Some(Rejected::Ticket) => {
                        // 复用 Responses 现有的作废、去票和一次修复流程，不把含密文的上游原文带入日志。
                        return Ok((
                            Err(LlmError::HttpStatus {
                                status: 400,
                                body: json!({"error":{"code":"invalid_encrypted_content"}})
                                    .to_string(),
                            }),
                            phase,
                        ));
                    }
                    Some(Rejected::CacheKey | Rejected::Lifetime) => {
                        defer(Feature::Upgrade, route.key.model);
                        return Err(HttpFallback::Standard);
                    }
                    Some(Rejected::Previous) => return Err(HttpFallback::Standard),
                    Some(Rejected::Http { status, detail }) => {
                        return Ok((
                            Err(LlmError::HttpStatus {
                                status,
                                body: detail.into(),
                            }),
                            phase,
                        ));
                    }
                    None => (),
                }
                // 可回退 HTTP、换连接的分支都已退出。续传只用帧摘要，只有预热还需完整历史。
                if !prewarm {
                    drop(body.take());
                }
            }
            phase = RequestPhase::Streaming;
            if event["type"] == "response.created" {
                created = event["response"]["id"].as_str().map(str::to_owned);
            }
            let id = completed_id(&event, created.as_deref());
            if let Err(e) = state.feed_event(event, tx, sink) {
                return Ok((Err(e), phase));
            }
            if !state.is_terminal() {
                continue;
            }
            let output_len = state.replayable_items().count();
            let can_resume = output_len > 0 && state.replayable_items().all(replayable);
            let model = &http.config().model;
            let base = http.base_url();
            let result = state.finish(model, base);
            if let (Some(id), Ok(msg)) = (id.filter(|_| can_resume), &result) {
                let replay = assistant_items(msg, assistant_replay(msg, model, base));
                if output_len == replay.len() {
                    if prewarm
                        && conn.started.elapsed() >= ROTATE_AFTER
                        && !cooling(Feature::Prewarm, route.channel)
                    {
                        drop(conn);
                        retire(lease, route, body.take(), lite);
                    } else {
                        // 连接可以复用，但不能把受保护的正文变成后续请求的续传基线。
                        conn.previous = send_guard.is_none().then(|| frame.complete(id, &replay));
                        lease.park(std::future::ready(Some(conn)));
                    }
                }
            }
            return Ok((result, phase));
        }
    }
}
