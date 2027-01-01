//! 只使用合成响应、本机回环和临时插件库。通过管理器实际执行流程，
//! 不使用系统账号、外部服务、真实模型或已安装的插件。
use super::*;
use crate::plugins::{
    package,
    simulation::OfflineHost,
    tests::{archive_with, install_with_grants},
    AccountCredential, Change, Installed, PluginManager,
};
use serde_json::json;
use std::{io, time::Duration};
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::accept_async;

fn raw(text: &str) -> &RawValue {
    serde_json::from_str(text).unwrap()
}

#[test]
fn read_budget_exemption_requires_the_exact_command() {
    assert!(is_read(raw(r#"{"op":"read"}"#)));
    for bad in [
        r#"["read"]"#,
        r#"{"op":"read","op":"read"}"#,
        r#"{"op":"read","text":null}"#,
        r#"{"op":"read","request":{}}"#,
        r#"{"op":"read","url":"https://example.invalid"}"#,
        r#"{"op":"send"}"#,
        r#"{"op":"open","request":["feed"]}"#,
        r#"{"op":"open","request":{"route":"feed","method":"GET"}}"#,
        r#"{"op":"open","request":{"route":"feed","route":"other"}}"#,
        r#"{"op":"close","text":""}"#,
        r#"{"op":"unknown"}"#,
    ] {
        assert!(parse(raw(bad)).is_err(), "{bad}");
        assert!(!is_read(raw(bad)));
    }
    for other in [
        r#"{"op":"send","text":""}"#,
        r#"{"op":"close"}"#,
        r#"{"op":"open","request":{"route":"feed","body":null}}"#,
    ] {
        assert!(parse(raw(other)).is_ok());
        assert!(!is_read(raw(other)));
    }
}

#[test]
fn byte_and_empty_frame_limits_survive_reopening() {
    let mut budget = Budget::default();
    budget.charge(MAX_BYTES).unwrap();
    assert!(matches!(budget.charge(1), Err(PluginError::Limit(_))));
    for _ in 0..MAX_READS {
        budget.read().unwrap();
    }
    assert!(matches!(budget.read(), Err(PluginError::Limit(_))));
    let sample: String = (0..=127u8)
        .map(char::from)
        .chain("中文🌲".chars())
        .collect();
    assert_eq!(
        data(&sample).unwrap().len(),
        data("").unwrap().len() + encoded_size(&sample)
    );
}

fn response(chunks: Vec<Vec<u8>>) -> Response {
    let body = reqwest::Body::wrap_stream(futures::stream::iter(
        chunks.into_iter().map(Ok::<_, io::Error>),
    ));
    axum::http::Response::new(body).into()
}

#[tokio::test]
async fn http_reassembles_unicode_keeps_line_endings_and_bounds_the_encoded_packet() {
    let full = "data: 你🌲\r\n\n{\"a\":\"b\"}\n尾行";
    for size in 1..=full.len() {
        let mut reply = response(full.as_bytes().chunks(size).map(|v| v.to_vec()).collect());
        let mut pending = Bytes::new();
        let mut budget = Budget::default();
        let mut result = String::new();
        while let Some(text) = http_text(&mut reply, &mut pending, &mut budget, 17)
            .await
            .unwrap()
        {
            assert!(text.ends_with('\n') || text.ends_with("尾行"));
            assert!(encoded_size(&text) <= 17);
            result.push_str(&text);
        }
        assert_eq!(result, full);
        assert_eq!(budget.bytes, full.len());
    }
    let mut reply = response(vec![vec![0; 3], b"\n".to_vec()]);
    let oversized = http_text(&mut reply, &mut Bytes::new(), &mut Budget::default(), 17).await;
    assert!(matches!(
        oversized.map_err(StreamError::short),
        Err(PluginError::Limit(_))
    ));
}

#[tokio::test]
async fn http_returns_a_line_while_the_next_line_is_still_pending() {
    let stream = futures::stream::iter([Ok::<_, io::Error>(b"one\ntwo".to_vec())])
        .chain(futures::stream::pending());
    let mut reply: Response = axum::http::Response::new(reqwest::Body::wrap_stream(stream)).into();
    let mut pending = Bytes::new();
    let mut budget = Budget::default();
    let line = timeout(
        Duration::from_secs(1),
        http_text(&mut reply, &mut pending, &mut budget, 1024),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(line.as_str(), "one\n");
    assert_eq!(&pending[..], b"two");
}

fn echo_guard(secret: &str, prefix: &str) -> EchoGuard {
    EchoGuard::new(Some(&AccountCredential {
        prefix: prefix.into(),
        header: "Authorization".into(),
        secret: Zeroizing::new(secret.to_owned()),
    }))
}

#[test]
fn websocket_checks_escaped_fields_and_credentials_split_over_messages() {
    for text in [
        "synthetic-key",
        r#"{"label":"synth\u0065tic-key","label":"ok"}"#,
        r#"{"value":"\u0073\u0079\u006e\u0074\u0068\u0065\u0074\u0069\u0063\u002d\u006b\u0065\u0079"}"#,
    ] {
        for size in 1..=text.len() {
            let mut guard = echo_guard("synthetic-key", "Bearer ");
            guard.check_message("正常的多字节回复🌲").unwrap();
            let error = text
                .as_bytes()
                .chunks(size)
                .try_for_each(|chunk| guard.check_message(std::str::from_utf8(chunk).unwrap()))
                .unwrap_err();
            assert!(matches!(error, PluginError::Denied(_)));
            assert!(!error.to_string().contains("synthetic-key"));
        }
    }
}

#[test]
fn short_placeholders_are_checked_without_matching_every_data_line() {
    let mut guard = echo_guard("a", "");
    for fragment in ["data", r#"{"label":"data"}"#, "普通文字"] {
        guard.check_message(fragment).unwrap();
    }
    for fragments in [
        ["", " a "],
        ["aUtHoRiZaTi", "on: a extra"],
        [r#"log: {"echo":"\u00"#, r#"61"}"#],
    ] {
        let mut guard = echo_guard("a", "");
        guard.check_message(fragments[0]).unwrap();
        assert!(matches!(
            guard.check_message(fragments[1]),
            Err(PluginError::Denied(_))
        ));
    }
    let mut guard = echo_guard("abc", "");
    guard.check_message("a").unwrap();
    assert!(matches!(
        guard.check_message("bc"),
        Err(PluginError::Denied(_))
    ));
    let mut guard = echo_guard("a", "Bearer ");
    guard.check_message("a").unwrap();
    guard.check_message("Bea").unwrap();
    assert!(matches!(
        guard.check_message(r#"rer \u0061"#),
        Err(PluginError::Denied(_))
    ));
}

#[test]
fn incomplete_escaped_text_is_scanned_once_and_does_not_hide_later_echoes() {
    let mut guard = echo_guard("synthetic-key", "Bearer ");
    // 约半 MiB 的未闭合文字，连续转义引号不能从每个引号重新解析全部余串。
    let text = r#"\""#.repeat(256 * 1024);
    guard.check_message(&text).unwrap();
    for piece in [r#"\u00"#, r#"\u0"#, r#"\""#, "普通回复"] {
        guard.check_message(piece).unwrap();
    }
    guard.check_message(r#"{"value":"synthe\u00"#).unwrap();
    assert!(matches!(
        guard.check_message(r#"74ic-key"}"#),
        Err(PluginError::Denied(_))
    ));
    let mut guard = echo_guard("synthetic-key", "Bearer ");
    guard.check_message("\\").unwrap();
    assert!(matches!(
        guard.check_message(r#"\u0073ynthetic-key"#),
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn http_rejects_a_split_or_escaped_credential_before_the_line_reaches_the_guest() {
    for body in [
        "data: synthetic-key\n",
        r#"data: {"result":"synthetic\u002Dkey","result":"other"}"#,
    ] {
        let mut connection = Connection {
            transport: Transport::Http {
                response: response(body.as_bytes().chunks(2).map(|p| p.to_vec()).collect()),
                pending: Bytes::new(),
            },
            guard: echo_guard("synthetic-key", "Bearer "),
        };
        let err = connection
            .read(&mut Budget::default(), 512)
            .await
            .map_err(StreamError::short)
            .unwrap_err();
        assert!(matches!(err, PluginError::Denied(_)));
        assert!(!err.to_string().contains("synthetic-key"));
    }
}

#[tokio::test]
async fn http_checks_sse_data_across_reads_including_incomplete_unicode_escapes() {
    let mut connection = Connection {
        transport: Transport::Http {
            response: response(vec![
                b"data: synthe\\u00\r\n\r\n".to_vec(),
                b": keep-alive\nevent: delta\ndata:74ic-\\u0\n\n".to_vec(),
                b"data: 06bey\n\n".to_vec(),
            ]),
            pending: Bytes::new(),
        },
        guard: echo_guard("synthetic-key", "Bearer "),
    };
    let mut budget = Budget::default();
    for expected in [
        "data: synthe\\u00\r\n\r\n",
        ": keep-alive\nevent: delta\ndata:74ic-\\u0\n\n",
    ] {
        let text = connection.read(&mut budget, 512).await.unwrap().unwrap();
        assert_eq!(text.as_str(), expected);
    }
    assert!(matches!(
        connection
            .read(&mut budget, 512)
            .await
            .map_err(StreamError::short),
        Err(PluginError::Denied(_))
    ));
}

const ID: &str = "test.stream";
const GRANT: &str = "network:feed";
const STATUS: &str = "invoke:task.status";
const STALL: &str = "network:stall";
const SOURCE: &str = r#"
export async function run(op, input, host) {
    const args = JSON.parse(input).input;
    const step = async value => (await host.step({stream:value})).stream;
    const opened = await step({op:'open',request:{route:'feed'}});
    if (args === 'send') await step({op:'send',text:'hello'});
    if (args === 'stall') await host.step({http:{route:'stall'}});
    if (args === 'approval' || args === 'closed') {
        if (args === 'closed') await step({op:'close'});
        const approved = await host.step({host:{operation:'task.status'}});
        return {result:approved.host.result};
    }
    let result = String(opened.status) + ':';
    for (;;) {
        const next = await step({op:'read'});
        if (next.done) break;
        result += next.text;
        if (args === 'first') {
            await step({op:'close'});
            break;
        }
    }
    return {result};
}
"#;

fn module(base: &str, stream: Option<&str>) -> Vec<u8> {
    let mut route =
        json!({"id":"feed","name":"测试传输","method":"GET","endpoint":format!("{base}/feed")});
    if let Some(stream) = stream {
        route["stream"] = json!(stream);
    }
    let manifest = json!({
        "id":ID,"version":"1.0.0","name":"流测试","api":"^2.8","formatVersion":1,
        "runtime":package::RUNTIME_JS,"platforms":[std::env::consts::OS],
        "actions":[{"id":"execute","name":"执行","op":1}],
        "moduleSha256":package::digest(SOURCE.as_bytes()),"bufferBytes":4096,
        "services":{"routes":[route,
            {"id":"stall","name":"等待回应","method":"GET","endpoint":format!("{base}/pending")}],
            "hostOperations":["task.status"]},
        "permissions":{"required":[],"optional":[GRANT, STATUS, STALL]}
    });
    archive_with(manifest, SOURCE.as_bytes().to_vec())
}

async fn install(host: &PluginManager, base: &str, protocol: &str) -> Installed {
    install_with_grants(host, &module(base, Some(protocol)), vec![GRANT.into()])
        .await
        .unwrap()
}

async fn run(host: &PluginManager, item: &Installed, input: &str) -> Result<String> {
    timeout(
        Duration::from_secs(10),
        host.run(
            ID.into(),
            item.revision.clone(),
            "execute".into(),
            input.into(),
            "read".into(),
        ),
    )
    .await
    .unwrap()
    .map(|result| result.output)
}

async fn server() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    (listener, base)
}

#[tokio::test]
async fn network_opt_in_route_and_offline_host_are_all_checked_before_contact() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (listener, base) = server().await;
    let missing = install_with_grants(&host, &module(&base, Some("http")), vec![])
        .await
        .unwrap();
    assert!(matches!(
        run(&host, &missing, "").await,
        Err(PluginError::Denied(_))
    ));
    let old = install_with_grants(&host, &module(&base, None), vec![GRANT.into()])
        .await
        .unwrap();
    assert!(matches!(
        run(&host, &old, "").await,
        Err(PluginError::Denied(_))
    ));
    let offline = OfflineHost::install(&module(&base, Some("websocket")), &[GRANT], |_| {
        panic!("普通 JSON 回包不能伪装为 WebSocket")
    })
    .await
    .unwrap();
    assert!(offline.run("execute", "", "read").await.is_err());
    assert!(timeout(Duration::from_millis(30), listener.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn request_reads_and_explicitly_closes_http_without_waiting_for_server_eof() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (listener, base) = server().await;
    let item = install(&host, &base, "http").await;
    let service = tokio::spawn(async move {
        let router = axum::Router::new().route(
            "/feed",
            axum::routing::get(|| async {
                let frames = futures::stream::iter([Ok::<_, io::Error>("data: 中文\n".to_owned())])
                    .chain(futures::stream::pending());
                axum::body::Body::from_stream(frames)
            }),
        );
        axum::serve(listener, router).await.unwrap();
    });
    assert_eq!(
        run(&host, &item, "first").await.unwrap(),
        "200:data: 中文\n"
    );
    service.abort();
}

#[tokio::test]
async fn websocket_exchanges_text_ignores_ping_and_reads_beyond_the_regular_operation_limit() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (listener, base) = server().await;
    let item = install(&host, &base, "websocket").await;
    let service = tokio::spawn(async move {
        let mut peer = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        assert_eq!(peer.next().await.unwrap().unwrap(), Message::text("hello"));
        peer.send(Message::Ping(Bytes::new())).await.unwrap();
        for _ in 0..40 {
            peer.send(Message::text("好")).await.unwrap();
        }
        peer.close(None).await.unwrap();
        while let Some(Ok(message)) = peer.next().await {
            if message.is_close() {
                break;
            }
        }
    });
    assert_eq!(
        run(&host, &item, "send").await.unwrap(),
        format!("101:{}", "好".repeat(40))
    );
    timeout(Duration::from_secs(2), service)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn malformed_upgrade_or_redirect_does_not_deliver_body_or_headers() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (listener, base) = server().await;
    let item = install(&host, &base, "websocket").await;
    let service = tokio::spawn(async move {
        for status in ["101 Switching Protocols", "302 Found"] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut headers = [0; 4096];
            let _ = socket.read(&mut headers).await.unwrap();
            let invalid = format!(
                "HTTP/1.1 {status}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: private-echo\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n"
            );
            socket.write_all(invalid.as_bytes()).await.unwrap();
        }
    });
    for _ in 0..2 {
        let error = run(&host, &item, "").await.unwrap_err();
        assert!(matches!(error, PluginError::Runtime(_)));
        assert!(!error.to_string().contains("private-echo"));
    }
    service.await.unwrap();
}

#[tokio::test]
async fn stream_lifetime_covers_host_approval_but_stops_guarding_after_close() {
    for closed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let (listener, base) = server().await;
        let item = install_with_grants(
            &host,
            &module(&base, Some("websocket")),
            vec![GRANT.into(), STATUS.into()],
        )
        .await
        .unwrap();
        let queued = std::sync::Arc::new(tokio::sync::Notify::new());
        let notify = queued.clone();
        host.observe_invocations(move || notify.notify_one());
        let input = if closed { "closed" } else { "approval" };
        let client = host.clone();
        let task = tokio::spawn(async move {
            client
                .run(
                    ID.into(),
                    item.revision,
                    "execute".into(),
                    input.into(),
                    "ask".into(),
                )
                .await
                .map(|result| result.output)
        });
        let mut peer = timeout(Duration::from_secs(5), async {
            let peer = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            queued.notified().await;
            peer
        })
        .await
        .unwrap();
        let ticket = host.service_requests().pop().unwrap().ticket.clone();
        // 连接已建立、插件已进入待确认。只推进这次等待，避免影响本机网络握手。
        tokio::time::pause();
        tokio::time::advance(MAX_LIFETIME + Duration::from_secs(1)).await;
        tokio::time::resume();
        if closed {
            host.service_permit(ticket.clone(), "thread".into())
                .await
                .unwrap();
            host.service_reply(&ticket, Some("已确认".into())).unwrap();
        }
        let result = timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        if closed {
            assert_eq!(result.unwrap(), "已确认");
        } else {
            assert!(
                matches!(result, Err(PluginError::Runtime(message)) if message.contains("超时"))
            );
            assert!(host.service_reply(&ticket, Some("已过期".into())).is_err());
        }
        assert!(host.service_requests().is_empty());
        let disconnected = timeout(Duration::from_secs(2), peer.next()).await.unwrap();
        assert!(matches!(
            disconnected,
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
    }
}

#[tokio::test]
async fn another_window_revoking_stream_access_interrupts_a_different_pending_http_call() {
    use tokio::io::AsyncReadExt;
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let (listener, base) = server().await;
    let item = install_with_grants(
        &host,
        &module(&base, Some("websocket")),
        vec![GRANT.into(), STALL.into()],
    )
    .await
    .unwrap();
    let revision = item.revision.clone();
    let task = tokio::spawn(async move { run(&host, &item, "stall").await });
    // 等第二条普通 GET 已发出，确保旧版只在流式步骤内检查时能触发问题。
    let (mut peer, _pending) = timeout(Duration::from_secs(5), async {
        let peer = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        let (mut pending, _) = listener.accept().await.unwrap();
        let mut first = [0u8; 1];
        pending.read_exact(&mut first).await.unwrap();
        assert_eq!(first[0], b'G');
        (peer, pending)
    })
    .await
    .unwrap();
    PluginManager::new(dir.path())
        .change(
            ID.into(),
            revision,
            Change::Permissions,
            vec![STALL.into()],
            "revoke".into(),
        )
        .await
        .unwrap();
    let result = timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result,
        Err(PluginError::Cancelled | PluginError::Conflict)
    ));
    let disconnected = timeout(Duration::from_secs(2), peer.next()).await.unwrap();
    assert!(matches!(
        disconnected,
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
}

#[tokio::test]
async fn cancellation_and_another_process_revoking_access_close_an_idle_socket() {
    for other_process in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let (listener, base) = server().await;
        let item = install(&host, &base, "websocket").await;
        let client = host.clone();
        let revision = item.revision.clone();
        let task = tokio::spawn(async move { run(&client, &item, "send").await });
        let mut peer = timeout(Duration::from_secs(5), async {
            let mut peer = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            assert_eq!(peer.next().await.unwrap().unwrap(), Message::text("hello"));
            peer
        })
        .await
        .unwrap();
        if other_process {
            PluginManager::new(dir.path())
                .change(
                    ID.into(),
                    revision,
                    Change::Permissions,
                    vec![],
                    "revoke".into(),
                )
                .await
                .unwrap();
        } else {
            assert!(host.cancel("read"));
        }
        let answer = timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            answer,
            Err(PluginError::Cancelled | PluginError::Conflict)
        ));
        let disconnected = timeout(Duration::from_secs(2), peer.next()).await.unwrap();
        assert!(matches!(
            disconnected,
            None | Some(Err(_)) | Some(Ok(Message::Close(_)))
        ));
    }
}
