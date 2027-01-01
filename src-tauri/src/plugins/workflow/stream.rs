//! 一个多步调用同时只能拥有一条流。插件只收发文字，授权目标、凭据和连接一直
//! 留在宿主。没有跨运行句柄、后台读任务、断线重放或换账号后恢复旧流的入口。
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use reqwest::{header::ACCEPT, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use tokio::{
    sync::watch,
    time::{sleep, sleep_until, Instant},
};
use tokio_tungstenite::{
    tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::{frame::coding::CloseCode, Role, WebSocketConfig},
        Bytes, Error as SocketError, Message,
    },
    WebSocketStream,
};
use zeroize::Zeroizing;

use super::{active, bad_step, http, object, present, Authority, PluginError, Result, Workflow};
use crate::plugins::media::EchoGuard;
use crate::utf8_carry::Utf8Carry;

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;

const IO_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_LIFETIME: Duration = Duration::from_secs(300);
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_READS: usize = 4096;
const DONE: &str = r#"{"stream":{"done":true}}"#;
const SENT: &str = r#"{"stream":{"done":false}}"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command<'a> {
    op: String,
    #[serde(default, borrow, deserialize_with = "present")]
    request: Option<&'a RawValue>,
    #[serde(default, deserialize_with = "present")]
    text: Option<String>,
}

enum Operation<'a> {
    Open(Box<http::Http<'a>>),
    Read,
    Send(String),
    Close,
}

fn parse(raw: &RawValue) -> Result<Operation<'_>> {
    let cmd: Command<'_> = object(raw.get())?;
    match (cmd.op.as_str(), cmd.request, cmd.text) {
        ("open", Some(request), None) => Ok(Operation::Open(Box::new(object(request.get())?))),
        ("read", None, None) => Ok(Operation::Read),
        ("send", None, Some(text)) => Ok(Operation::Send(text)),
        ("close", None, None) => Ok(Operation::Close),
        _ => Err(bad_step()),
    }
}

/// 只有已经打开的流能读。由会话另行记账，发包、建连和主动关闭仍占普通步骤。
pub(super) fn is_read(raw: &RawValue) -> bool {
    matches!(parse(raw), Ok(Operation::Read))
}

type Socket = WebSocketStream<reqwest::Upgraded>;

enum Transport {
    Http { response: Response, pending: Bytes },
    Socket { socket: Socket },
}

struct Connection {
    transport: Transport,
    guard: EchoGuard,
}

/// 逐次开关不能重置预算。用总字节和读取次数双重记账，空消息也会耗用一次。
#[derive(Default)]
struct Budget {
    opened: Option<Instant>,
    bytes: usize,
    reads: usize,
}

impl Budget {
    fn charge(&mut self, size: usize) -> Result<()> {
        self.bytes = self.bytes.checked_add(size).ok_or_else(too_large)?;
        if self.bytes > MAX_BYTES {
            return Err(too_large());
        }
        Ok(())
    }

    fn read(&mut self) -> Result<()> {
        if self.reads >= MAX_READS {
            return Err(PluginError::Limit(
                "插件流式读取次数过多，已关闭连接".into(),
            ));
        }
        self.reads += 1;
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Session {
    connection: Option<Box<Connection>>,
    budget: Budget,
    // 仅在首次建连、主动关闭或读到 EOF 时更新，连续读取不会重置复核计时。
    live: Option<watch::Sender<Option<Instant>>>,
}

fn too_large() -> PluginError {
    PluginError::Limit("插件流式收发总量超过 16 MiB，已关闭连接".into())
}

fn too_long() -> PluginError {
    PluginError::Limit("插件流式数据单行或单条消息超过缓冲区容量".into())
}

fn timed_out() -> PluginError {
    PluginError::Runtime("插件流式请求超时，服务可能已经处理，请先核对结果再重试".into())
}

fn socket_error(error: SocketError) -> PluginError {
    match error {
        SocketError::Capacity(_) => too_long(),
        _ => PluginError::Runtime("插件 WebSocket 意外断开，未自动重连".into()),
    }
}

fn wrong_state() -> PluginError {
    PluginError::Runtime("请检查插件流式操作顺序和当前连接类型".into())
}

impl Session {
    /// 与整个工作流并行等待。不另起任务，失效时外层直接丢弃工作流及其连接。
    /// 即使插件已转去等用户确认、文件选择、子插件或其他服务，也仍然受流的有效期约束。
    pub(super) fn monitor(
        &mut self,
        workflow: &Workflow,
    ) -> Option<watch::Receiver<Option<Instant>>> {
        if !workflow
            .services
            .routes
            .iter()
            .any(|route| route.stream.is_some())
        {
            return None;
        }
        let (tx, rx) = watch::channel(None);
        self.live = Some(tx);
        Some(rx)
    }

    pub(super) async fn step(
        &mut self,
        workflow: &Workflow,
        raw: &RawValue,
        cancel: &watch::Receiver<bool>,
        authority: &Authority,
    ) -> Result<String> {
        // 操作中连接归本次调用所有。撤权或超时丢弃 future 即关闭连接，不与下次共享。
        let previous = self.connection.take();
        active(cancel)?;
        let op = parse(raw)?;
        let now = Instant::now();
        let deadline = *self.budget.opened.get_or_insert(now) + MAX_LIFETIME;
        if now >= deadline {
            return Err(timed_out());
        }
        if previous.is_none() && matches!(op, Operation::Open(_)) {
            if let Some(live) = &self.live {
                live.send_replace(Some(deadline));
            }
        }
        let mut stop = cancel.clone();
        let (next, reply) = tokio::select! {
            biased;
            _ = stop.wait_for(|cancelled| *cancelled) => return Err(PluginError::Cancelled),
            _ = sleep_until((now + IO_TIMEOUT).min(deadline)) => return Err(timed_out()),
            result = self.run(previous, workflow, op, cancel, authority) => result?,
        };
        active(cancel)?;
        workflow.check_size(&reply)?;
        if next.is_none() {
            if let Some(live) = &self.live {
                live.send_replace(None);
            }
        }
        self.connection = next;
        Ok(reply)
    }

    async fn run(
        &mut self,
        mut connection: Option<Box<Connection>>,
        workflow: &Workflow,
        op: Operation<'_>,
        cancel: &watch::Receiver<bool>,
        authority: &Authority,
    ) -> Result<(Option<Box<Connection>>, String)> {
        let reply = match op {
            Operation::Open(step) if connection.is_none() => {
                let (stream, status) = open(workflow, *step, cancel, authority).await?;
                connection = Some(stream);
                format!(r#"{{"stream":{{"status":{status},"done":false}}}}"#)
            }
            Operation::Open(_) => return Err(wrong_state()),
            Operation::Send(text) => {
                let Some(Transport::Socket { socket }) =
                    connection.as_deref_mut().map(|c| &mut c.transport)
                else {
                    return Err(wrong_state());
                };
                self.budget.charge(text.len())?;
                socket
                    .send(Message::Text(text.into()))
                    .await
                    .map_err(socket_error)?;
                SENT.into()
            }
            Operation::Close => {
                let mut current = connection.take().ok_or_else(wrong_state)?;
                if let Transport::Socket { socket } = &mut current.transport {
                    socket.close(None).await.map_err(socket_error)?;
                }
                DONE.into()
            }
            Operation::Read => {
                let current = connection.as_deref_mut().ok_or_else(wrong_state)?;
                self.budget.read()?;
                let limit = workflow.capacity.saturating_sub(data("")?.len());
                match current.read(&mut self.budget, limit).await? {
                    Some(text) => data(&text)?,
                    None => {
                        connection = None;
                        DONE.into()
                    }
                }
            }
        };
        Ok((connection, reply))
    }
}

pub(super) async fn guard(
    mut state: watch::Receiver<Option<Instant>>,
    authority: &Authority,
    cancel: &watch::Receiver<bool>,
) -> PluginError {
    let mut stop = cancel.clone();
    loop {
        let deadline = *state.borrow_and_update();
        // 等待激活期间，不给不使用流的流程添加任何时限或定时查询。
        let change = if let Some(end) = deadline {
            let check = async {
                loop {
                    sleep(Duration::from_secs(1)).await;
                    if let Err(error) = authority.verify().await {
                        return error;
                    }
                }
            };
            tokio::select! {
                biased;
                result = state.changed() => result,
                _ = stop.wait_for(|cancelled| *cancelled) => return PluginError::Cancelled,
                _ = sleep_until(end) => return timed_out(),
                error = check => return error,
            }
        } else {
            state.changed().await
        };
        if change.is_err() {
            return PluginError::Cancelled;
        }
    }
}

async fn open(
    workflow: &Workflow,
    step: http::Http<'_>,
    cancel: &watch::Receiver<bool>,
    authority: &Authority,
) -> Result<(Box<Connection>, u16)> {
    let protocol = workflow
        .services
        .routes
        .iter()
        .find(|route| route.id == step.route)
        .and_then(|route| route.stream.as_deref());
    let websocket = match protocol {
        Some("websocket") => true,
        Some("http") => false,
        _ => return Err(PluginError::Denied("该路由未声明流式请求".into())),
    };
    let (mut request, credential) = workflow.prepare_stream(step, websocket, cancel).await?;
    let nonce = if websocket {
        let nonce = generate_key();
        request = request
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Key", &nonce)
            .header("Sec-WebSocket-Version", "13");
        Some(nonce)
    } else {
        request = request.header(
            ACCEPT,
            "text/event-stream, application/x-ndjson, text/plain, */*",
        );
        None
    };
    // 账号刷新可能已经等待很久。即将向网络发送之前再查一次修订与本轮选择。
    authority.verify().await?;
    active(cancel)?;
    let response = request.send().await.map_err(http::network_error)?;
    active(cancel)?;
    let status = response.status();
    if status == StatusCode::UNAUTHORIZED {
        if let Some(token) = &credential {
            workflow.rejected(&token.secret).await?;
        }
    }
    let transport = match nonce {
        Some(nonce) if status == StatusCode::SWITCHING_PROTOCOLS => {
            let socket = upgrade(response, &nonce, workflow.capacity).await?;
            Transport::Socket { socket }
        }
        None if status.is_success() => Transport::Http {
            response,
            pending: Bytes::new(),
        },
        _ => return Err(http::status_error(status)),
    };
    Ok((
        Box::new(Connection {
            transport,
            guard: EchoGuard::new(credential.as_ref()),
        }),
        status.as_u16(),
    ))
}

async fn upgrade(response: Response, nonce: &str, capacity: usize) -> Result<Socket> {
    let headers = response.headers();
    let single = |name: &str| {
        let mut values = headers.get_all(name).iter();
        let value = values.next()?.to_str().ok()?;
        values.next().is_none().then_some(value)
    };
    if !single("upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        || !single("connection").is_some_and(|raw| {
            raw.split(',')
                .any(|v| v.trim().eq_ignore_ascii_case("upgrade"))
        })
        || single("sec-websocket-accept") != Some(derive_accept_key(nonce.as_bytes()).as_str())
        || headers.contains_key("sec-websocket-extensions")
        || headers.contains_key("sec-websocket-protocol")
    {
        return Err(PluginError::Runtime("插件 WebSocket 握手校验失败".into()));
    }
    let io = response.upgrade().await.map_err(http::network_error)?;
    // tungstenite 默认每个套接字预分配较大的读写缓冲。手机上只为活跃帧逐步扩容。
    let config = WebSocketConfig::default()
        .read_buffer_size(8 * 1024)
        .write_buffer_size(0)
        .max_message_size(Some(capacity))
        .max_frame_size(Some(capacity.max(125)));
    Ok(WebSocketStream::from_raw_socket(io, Role::Client, Some(config)).await)
}

fn data(text: &str) -> Result<String> {
    #[derive(Serialize)]
    struct Packet<'a> {
        stream: Chunk<'a>,
    }
    #[derive(Serialize)]
    struct Chunk<'a> {
        text: &'a str,
        done: bool,
    }
    serde_json::to_string(&Packet {
        stream: Chunk { text, done: false },
    })
    .map_err(|_| bad_step())
}

/// 与 serde_json 默认字符串编码一致，扣除外层引号。先量尺寸，避免把大量转义
/// 代码点展开成数倍大的临时串，也让每次交付刚好能装进插件缓冲区。
fn encoded_size(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'\\' | b'"' | b'\r' | b'\n' | b'\t' | 8 | 12 => 2,
            0..=31 => 6,
            _ => 1,
        })
        .sum()
}

impl Connection {
    async fn read(
        &mut self,
        budget: &mut Budget,
        limit: usize,
    ) -> Result<Option<Zeroizing<String>>> {
        match &mut self.transport {
            Transport::Http { response, pending } => {
                let text = http_text(response, pending, budget, limit).await?;
                if let Some(text) = &text {
                    self.guard.check_lines(text)?;
                }
                Ok(text)
            }
            Transport::Socket { socket } => loop {
                match socket.next().await.transpose().map_err(socket_error)? {
                    Some(Message::Text(body)) => {
                        budget.charge(body.len())?;
                        if encoded_size(&body) > limit {
                            return Err(too_long());
                        }
                        self.guard.check_message(&body)?;
                        return Ok(Some(Zeroizing::new(body.to_string())));
                    }
                    Some(Message::Ping(_) | Message::Pong(_)) => {
                        // 控制帧可能不断到达，给撤销和超时检查留出机会。
                        tokio::task::yield_now().await;
                    }
                    Some(Message::Close(frame)) => {
                        let _ = socket.flush().await;
                        if frame.is_some_and(|frame| frame.code != CloseCode::Normal) {
                            return Err(PluginError::Runtime(
                                "插件 WebSocket 服务提前结束了会话".into(),
                            ));
                        }
                        return Ok(None);
                    }
                    Some(Message::Binary(_)) => {
                        return Err(PluginError::Runtime("插件 WebSocket 仅接收文本消息".into()))
                    }
                    _ => {
                        return Err(PluginError::Runtime(
                            "插件 WebSocket 在完整关闭前断开".into(),
                        ))
                    }
                }
            },
        }
    }
}

/// 从 HTTP 增量交出完整行，保留原换行，最后一段无需换行。提前返回已经到达的行，
/// 不为凑满缓冲区等待服务端下一次发包。一次只能暂存一块未读数据与当前结果。
async fn http_text(
    response: &mut Response,
    pending: &mut Bytes,
    budget: &mut Budget,
    limit: usize,
) -> Result<Option<Zeroizing<String>>> {
    let mut output = Zeroizing::new(String::new());
    let mut carry = Utf8Carry::default();
    let mut remaining = limit;
    let mut at_boundary = false;
    loop {
        if pending.is_empty() {
            if at_boundary {
                break;
            }
            let Some(chunk) = response.chunk().await.map_err(http::network_error)? else {
                let end = carry.flush();
                if end.len() > remaining {
                    return Err(too_long());
                }
                output.push_str(&end);
                break;
            };
            budget.charge(chunk.len())?;
            *pending = chunk;
            continue;
        }
        let newline = pending.iter().position(|b| *b == b'\n');
        // 下一行尚未收全，或完全没有空间时，先交付已读的完整行。
        if at_boundary && newline.is_none_or(|end| end + 1 > remaining) {
            break;
        }
        let amount = newline.map_or(pending.len(), |end| end + 1);
        // 末尾最长只有 3 字节会留在解码器中。先拒绝明显放不下的块，
        // 避免恶意的无效字节在手机上先被展开为很大的替换字符序列。
        if amount > remaining + 3 {
            return Err(too_long());
        }
        let text = carry.decode(&pending[..amount]);
        let size = encoded_size(&text);
        if size > remaining {
            if at_boundary {
                break;
            }
            return Err(too_long());
        }
        output.push_str(&text);
        remaining -= size;
        *pending = pending.slice(amount..);
        at_boundary = newline.is_some();
    }
    Ok((!output.is_empty()).then_some(output))
}
