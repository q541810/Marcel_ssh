use super::*;
use crate::plugins::{tests::bundle_with, Change, PluginManager, ServiceChange};
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
    Router,
};
use serde_json::json;
use std::time::Duration;
use tokio::{net::TcpListener, time::timeout};

const ID: &str = "test.workflow";
const KEY: &str = "synthetic-auth-value";
const READ: &str = r#"{"storage":{"op":"get","key":"name"}}"#;
const PUBLIC: &str = r#"{"http":{"route":"public"}}"#;
const PRIVATE: &str = r#"{"http":{"route":"private","body":null}}"#;
const RESULT: &str = r#"{"result":"完成🎉"}"#;

fn credential(value: &str, prefix: &str) -> AccountCredential {
    AccountCredential {
        header: "X-Api-Key".into(),
        prefix: prefix.into(),
        secret: Zeroizing::new(value.into()),
    }
}

#[test]
fn headers_are_checked_and_sensitive_even_when_the_manifest_has_already_passed() {
    let (name, value) = credential(KEY, "Token ").http_header().unwrap();
    assert_eq!(name, "x-api-key");
    assert_eq!(value.to_str().unwrap(), format!("Token {KEY}"));
    assert!(value.is_sensitive());
    assert!(!format!("{value:?}").contains(KEY));
    for value in ["", " ", "x\r\nx", "x y", "中文"] {
        assert!(credential(value, "").http_header().is_err());
    }
    for header in ["Cookie", "host", "X-Forwarded-For", "X-Api-Key\r\n"] {
        let mut key = credential(KEY, "");
        key.header = header.into();
        assert!(key.http_header().is_err());
    }
    assert!(credential(KEY, "Token\n").http_header().is_err());
    assert!(plugin_http_client("http://example.invalid/unsafe").is_err());
    assert!(plugin_http_client("https://example.invalid/api?secret").is_err());
}

#[test]
fn reflection_protection_handles_escapes_repeated_fields_and_short_placeholder_keys() {
    let key = credential(KEY, "");
    for body in [
        r#"{"nested":["synthetic-auth-value"]}"#,
        r#"{"synthetic-\u0061uth-value":"ignored"}"#,
        r#"{"duplicate":"synthetic-\u0061uth-value","duplicate":"hidden"}"#,
    ] {
        let err = key
            .check_body(serde_json::from_str(body).unwrap())
            .unwrap_err();
        assert!(matches!(err, PluginError::Denied(_)));
        assert!(!err.to_string().contains(KEY));
    }
    assert!(key.echoed_json(&json!({"nested":[{"s":KEY}]})));
    assert!(!key.echoed_json(&json!({"ok":"normal"})));
    let short = credential("a", "");
    let raw = serde_json::from_str(r#"{"data":[{"id":"alpha"}]}"#).unwrap();
    assert!(short.check_body(raw).is_ok());
    for body in [
        r#"{"k":"\u0061"}"#,
        r#"{"k":"x-api-key: a"}"#,
        r#"{"k":["a"]}"#,
    ] {
        assert!(short
            .check_body(serde_json::from_str(body).unwrap())
            .is_err());
    }
    let bearer = credential("x", "Bearer ");
    assert!(bearer.echoed_json(&json!(["Bearer x"])));
    assert!(!bearer.echoed_json(&json!(["x"])));
    let normal = serde_json::from_str(r#"{"meta":"\u4e2d","content":"x"}"#).unwrap();
    assert!(bearer.check_body(normal).is_ok());
    let reflected = serde_json::from_str(r#"{"content":"Bearer \u0078"}"#).unwrap();
    assert!(bearer.check_body(reflected).is_err());
}

#[test]
fn only_one_named_operation_is_accepted_and_routes_cannot_rewrite_the_request() {
    for bad in [
        r#"{"result":"done","result":"other"}"#,
        r#"{"result":"done","storage":{"op":"get","key":"x"}}"#,
        r#"{"http":{"route":"x"},"result":"done"}"#,
        r#"{"unknown":{}}"#,
        r#"{}"#,
        r#"["result","ok"]"#,
    ] {
        assert!(object::<Step>(bad).is_err(), "{bad}");
    }
    for bad in [
        r#"["public",null]"#,
        r#"{"route":"public","route":"other"}"#,
        r#"{"route":"public","endpoint":"http://127.0.0.1:1"}"#,
        r#"{"route":"public","headers":{}}"#,
        r#"{"route":"public","method":"POST"}"#,
        r#"{"route":"public","useAccount":true}"#,
        r#"{"route":"public","body":null,"body":{}}"#,
        r#"{"route":"public","query":null}"#,
        r#"{"route":"public","query":[]}"#,
        r#"{"route":"public","query":{"q":false}}"#,
        r#"{"route":"public","query":{"q":"a","q":"b"}}"#,
        r#"{"route":"public","query":{"q":"a","q":{}}}"#,
    ] {
        assert!(object::<http::Http>(bad).is_err(), "{bad}");
    }
    for bad in [
        r#"["get","x"]"#,
        r#"{"op":"get","key":"x","value":null}"#,
        r#"{"op":"set","key":"x"}"#,
        r#"{"op":"set","key":"x","value":null}"#,
        r#"{"op":"delete","key":"x","account":"other"}"#,
    ] {
        assert!(object::<Storage>(bad).is_err(), "{bad}");
    }
}

// 每次 run 取下一步脚本，最后一步循环，便于测试无限请求。只有同一实例能
// 走到第二步，且下一次手动运行必须再从第一步开始。
pub(in crate::plugins) fn script(outputs: &[&str]) -> String {
    use std::fmt::Write;
    let mut data = String::new();
    let mut code = String::new();
    let mut offset = 8192;
    for (index, output) in outputs.iter().enumerate() {
        let quoted = serde_json::to_string(output).unwrap();
        let size = output.len();
        let next = (index + 1).min(outputs.len() - 1);
        writeln!(data, "(data (i32.const {offset}) {quoted})").unwrap();
        writeln!(
            code,
            "global.get $step i32.const {index} i32.eq if
            i32.const {next} global.set $step
            i32.const 0 i32.const {offset} i32.const {size} memory.copy
            i32.const {size} return end"
        )
        .unwrap();
        offset += size;
    }
    format!(
        "{data}
        (global $step (mut i32) (i32.const 0))
        (func (export \"run\") (param i32 i32) (result i32) {code} i32.const -1)"
    )
}

async fn install(
    manager: &PluginManager,
    base: &str,
    outputs: &[&str],
    grants: &[&str],
) -> Installed {
    let bytes = bundle_with(ID, "1.0.0", &script(outputs), |m| {
        m["api"] = json!("^2.2");
        m["permissions"] = json!({
            "required":["account.use","model.provider"],
            "optional":["network:public","network:private","storage.local"]
        });
        m["services"] = json!({
            "accounts":{"header":"X-Api-Key","prefix":""},
            "settings":[{"id":"nickname","label":"昵称","kind":"text","default":"🙂"}],
            "routes":[
                {"id":"public","name":"公开","endpoint":format!("{base}/public"),"method":"GET"},
                {"id":"private","name":"查询","endpoint":format!("{base}/private"),
                    "method":"POST","useAccount":true}
            ]
        });
        m["modelProvider"] = json!({"endpoint":format!("{base}/chat"),"auth":"account",
            "modelsOp":2,"requestOp":3,"eventOp":4});
    });
    let preview = manager
        .inspect(async { Ok(bytes.clone()) }, "preview".into())
        .await
        .unwrap();
    let grants = ["account.use", "model.provider"]
        .into_iter()
        .chain(grants.iter().copied())
        .map(str::to_string)
        .collect();
    manager
        .install(
            async { Ok(bytes) },
            preview.digest,
            preview.current.map(|old| old.revision),
            grants,
            "install".into(),
        )
        .await
        .unwrap()
}

async fn run(manager: &PluginManager, item: &Installed) -> Result<String> {
    manager
        .run(
            ID.into(),
            item.revision.clone(),
            "execute".into(),
            "你好".into(),
            "run".into(),
        )
        .await
        .map(|result| result.output)
}

async fn add_account(manager: &PluginManager, item: &Installed) -> Installed {
    manager
        .configure(
            ID.into(),
            item.revision.clone(),
            ServiceChange::AddKey {
                label: "个人".into(),
                key: Zeroizing::new(KEY.into()),
            },
            "add".into(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn initial_input_has_only_declared_state_and_account_required_before_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(&manager, "https://example.invalid", &[RESULT], &[]).await;
    let workflow = Workflow::new(manager.registry.clone(), &item).unwrap();
    let manual: Value = serde_json::from_str(&workflow.start(1, "你好", true).unwrap()).unwrap();
    assert_eq!(
        manual,
        json!({
            "input":"你好","settings":{"nickname":"🙂"},"accountId":null,"grants":item.grants
        })
    );
    assert!(workflow.start(2, "{}", false).is_ok());
    assert!(matches!(
        workflow.start(2, &"x".repeat(4097), false),
        Err(PluginError::Limit(_))
    ));
    assert!(matches!(
        workflow.start(3, "{}", false),
        Err(PluginError::Denied(_))
    ));
    let item = add_account(&manager, &item).await;
    let workflow = Workflow::new(manager.registry.clone(), &item).unwrap();
    let input = workflow
        .start(3, r#"{"n":123456789012345678901234567890}"#, false)
        .unwrap();
    assert!(input.contains("123456789012345678901234567890"));
    assert!(input.contains(item.services.unwrap().active_account.as_deref().unwrap()));
    assert!(!input.contains(KEY) && !input.contains("个人"));
}

#[tokio::test]
async fn model_result_is_an_object_but_events_keep_the_original_stream_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let outputs = [
        r#"{"result":{"stream":true,"id":123456789012345678901234567890}}"#,
        r#"{"done":true}"#,
    ];
    let item = install(&manager, "https://example.invalid", &outputs, &[]).await;
    assert!(run(&manager, &item).await.is_err(), "手动操作只返回文本");
    let mut missing = manager.start_model(ID, Some(&item.revision)).await.unwrap();
    assert!(matches!(
        missing.request("{}").await,
        Err(PluginError::Denied(_))
    ));
    let item = add_account(&manager, &item).await;
    let mut session = manager.start_model(ID, Some(&item.revision)).await.unwrap();
    assert_eq!(
        session.request("{}").await.unwrap(),
        r#"{"stream":true,"id":123456789012345678901234567890}"#
    );
    assert_eq!(session.event("[DONE]").await.unwrap(), outputs[1]);
    let item = install(&manager, "https://example.invalid", &[RESULT], &[]).await;
    let mut session = manager.start_model(ID, Some(&item.revision)).await.unwrap();
    assert!(session.models().await.is_err(), "列模型须返回对象");
}

#[tokio::test]
async fn reuse_only_forwards_the_original_chat_object_even_after_a_storage_step() {
    const REUSE: &str = r#"{"useOriginalRequest":true}"#;
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let item = install(
        &manager,
        "https://example.invalid",
        &[READ, REUSE, r#"{"done":true}"#],
        &["storage.local"],
    )
    .await;
    let item = add_account(&manager, &item).await;
    let body = r#"{ "model":"x","messages":[{"content":"中文 🌏\""}],"n":123456789012345678901 }"#;
    let mut session = manager.start_model(ID, Some(&item.revision)).await.unwrap();
    assert_eq!(session.request(body).await.unwrap(), body);
    assert_eq!(session.event("[DONE]").await.unwrap(), r#"{"done":true}"#);
    drop(session);
    assert!(run(&manager, &item).await.is_err());
    let mut session = manager.start_model(ID, Some(&item.revision)).await.unwrap();
    assert!(session.models().await.is_err());
    for bad in [
        r#"{"useOriginalRequest":false}"#,
        r#"{"useOriginalRequest":"true"}"#,
        r#"{"useOriginalRequest":true,"result":{}}"#,
        r#"{"useOriginalRequest":true,"useOriginalRequest":true}"#,
    ] {
        let item = install(&manager, "https://example.invalid", &[bad], &[]).await;
        let item = add_account(&manager, &item).await;
        let mut session = manager.start_model(ID, Some(&item.revision)).await.unwrap();
        assert!(
            matches!(session.request(body).await, Err(PluginError::Runtime(_))),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn denied_operations_never_reach_a_socket_or_persistent_storage() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    for op in [
        PUBLIC,
        PRIVATE,
        r#"{"http":{"route":"unknown"}}"#,
        r#"{"storage":{"op":"set","key":"name","value":"x"}}"#,
    ] {
        let item = install(&manager, &url, &[op], &[]).await;
        assert!(matches!(
            run(&manager, &item).await,
            Err(PluginError::Denied(_))
        ));
    }
    for op in [
        r#"{"http":{"route":"public","body":null}}"#,
        r#"{"http":{"route":"private"}}"#,
    ] {
        let item = install(
            &manager,
            &url,
            &[op],
            &["network:public", "network:private"],
        )
        .await;
        assert!(matches!(
            run(&manager, &item).await,
            Err(PluginError::Runtime(_))
        ));
    }
    assert!(timeout(Duration::from_millis(50), server.accept())
        .await
        .is_err());
    assert!(
        !manager.list().await.unwrap()[0]
            .services
            .as_ref()
            .unwrap()
            .has_data
    );
}

#[tokio::test]
async fn step_budget_accepts_the_last_result_but_stops_a_repeating_guest() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let mut outputs = vec![READ; MAX_OPERATIONS];
    let url = "https://example.invalid";
    let item = install(&manager, url, &outputs, &[STORAGE_LOCAL]).await;
    assert!(matches!(
        run(&manager, &item).await,
        Err(PluginError::Limit(_))
    ));
    outputs.push(RESULT);
    let item = install(&manager, url, &outputs, &[STORAGE_LOCAL]).await;
    assert_eq!(run(&manager, &item).await.unwrap(), "完成🎉");
    assert_eq!(manager.counts(), (0, 0));
}

#[tokio::test]
async fn service_query_values_are_encoded_once_and_never_rewrite_the_declared_route() {
    use axum::http::Uri;
    use std::collections::HashMap;
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/public", listener.local_addr().unwrap());
    let (tx, mut received) = tokio::sync::mpsc::unbounded_channel();
    let router = Router::new().route(
        "/public",
        get(move |uri: Uri| async move {
            let query: HashMap<String, String> =
                url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                    .into_owned()
                    .collect();
            tx.send(query).unwrap();
            axum::Json(json!({"ok":true}))
        }),
    );
    let service = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let step = json!({"http":{"route":"public","query":{
        "cursor":"a&other=2?token=3#frag", "词":"中文 + /../%20 🦀"
    }}});
    let bytes = bundle_with(ID, "1.0.0", &script(&[&step.to_string(), RESULT]), |m| {
        m["permissions"] = json!({"required":[],"optional":["network:public"]});
        m["services"] = json!({"routes":[{
            "id":"public","name":"检索","endpoint":endpoint,"method":"GET","queryKeys":["cursor","词"]
        }]});
    });
    let item =
        crate::plugins::tests::install_with_grants(&manager, &bytes, vec!["network:public".into()])
            .await
            .unwrap();
    let workflow = Workflow::new(manager.registry.clone(), &item).unwrap();
    let (_keep, rx) = watch::channel(false);
    let bad = r#"{"route":"public","query":{"private":"value"}}"#;
    assert!(matches!(
        workflow.http(object(bad).unwrap(), &rx, None).await,
        Err(PluginError::Denied(_))
    ));
    assert_eq!(run(&manager, &item).await.unwrap(), "完成🎉");
    let sent = received.try_recv().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent["cursor"], "a&other=2?token=3#frag");
    assert_eq!(sent["词"], "中文 + /../%20 🦀");
    assert!(received.try_recv().is_err());
    service.abort();
}

#[tokio::test]
async fn an_independent_window_revoking_permission_prevents_the_next_http_step() {
    let dir = tempfile::tempdir().unwrap();
    let first = PluginManager::new(dir.path());
    let second = PluginManager::new(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let item = install(
        &first,
        &base,
        &[PUBLIC, PUBLIC, RESULT],
        &["network:public"],
    )
    .await;
    let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let wait = release.clone();
    let router = Router::new().route(
        "/public",
        get(move || {
            let wait = wait.clone();
            let sent = sent.clone();
            async move {
                sent.send(()).unwrap();
                wait.notified().await;
                axum::Json(json!({"ok": true}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let revision = item.revision.clone();
    let task = tokio::spawn(async move { run(&first, &item).await });
    timeout(Duration::from_secs(5), requests.recv())
        .await
        .unwrap()
        .unwrap();
    second
        .change(
            ID.into(),
            revision,
            Change::Permissions,
            vec!["account.use".into(), "model.provider".into()],
            "revoke".into(),
        )
        .await
        .unwrap();
    release.notify_one();
    assert!(matches!(
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap(),
        Err(PluginError::Conflict)
    ));
    assert!(requests.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn route_authentication_is_scoped_and_only_successful_json_reaches_the_guest() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let router = Router::new()
        .route(
            "/public",
            get(|headers: HeaderMap| async move {
                assert!(
                    !headers.contains_key("x-api-key") && !headers.contains_key("authorization")
                );
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/private",
            post(|headers: HeaderMap, body: String| async move {
                assert_eq!(headers["x-api-key"], KEY);
                assert!(!headers.contains_key("authorization"));
                assert_eq!(headers["content-type"], "application/json");
                match body.as_str() {
                    "null" => {
                        let parts = r#"{"value":"你🎉"}"#
                            .as_bytes()
                            .chunks(2)
                            .map(|part| Ok::<_, std::io::Error>(part.to_owned()));
                        Body::from_stream(futures::stream::iter(parts)).into_response()
                    }
                    "1" => Redirect::temporary("/public").into_response(),
                    "2" => (StatusCode::BAD_REQUEST, KEY).into_response(),
                    "3" => format!(r#"{{"nested":["{KEY}"]}}"#).into_response(),
                    "4" => "no json".into_response(),
                    "5" => "a".repeat(4097).into_response(),
                    "6" => (StatusCode::UNAUTHORIZED, KEY).into_response(),
                    "7" => {
                        let parts = [vec![b' '; 2048], vec![b'a'; 2049]];
                        Body::from_stream(futures::stream::iter(parts.map(Ok::<_, std::io::Error>)))
                            .into_response()
                    }
                    _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                }
            }),
        );
    let task = tokio::spawn(async move { axum::serve(server, router).await.unwrap() });
    let item = install(
        &manager,
        &base,
        &[PUBLIC, PRIVATE, READ, RESULT],
        &["network:public", "network:private", STORAGE_LOCAL],
    )
    .await;
    assert!(matches!(
        run(&manager, &item).await,
        Err(PluginError::Denied(_))
    ));
    let item = add_account(&manager, &item).await;
    assert_eq!(run(&manager, &item).await.unwrap(), "完成🎉");
    let workflow = Workflow::new(manager.registry.clone(), &item).unwrap();
    let (_keep, rx) = watch::channel(false);
    let private = r#"{"route":"private","body":null}"#;
    let result = workflow
        .http(object(private).unwrap(), &rx, None)
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(
        parsed,
        json!({"response":{"route":"private","status":200,"body":{"value":"你🎉"}}})
    );
    let public = workflow
        .http(object(r#"{"route":"public"}"#).unwrap(), &rx, None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&public).unwrap(),
        json!({"response":{"route":"public","status":204,"body":null}})
    );
    for (body, reason) in [
        (1, "307"),
        (2, "400"),
        (3, "鉴权"),
        (4, "JSON"),
        (5, "缓冲区"),
        (7, "缓冲区"),
        (6, "401"),
    ] {
        let step = private.replace("null", &body.to_string());
        let err = workflow
            .http(object(&step).unwrap(), &rx, None)
            .await
            .unwrap_err();
        let message = err.to_string();
        assert!(message.contains(reason), "{message}");
        assert!(!message.contains(KEY) && !message.contains(&base));
    }
    let updated = manager.list().await.unwrap().remove(0);
    assert!(updated.services.as_ref().unwrap().accounts[0].needs_login);
    assert!(Workflow::new(manager.registry.clone(), &updated)
        .unwrap()
        .start(3, "{}", false)
        .is_err());
    task.abort();
}

#[tokio::test]
async fn cancellation_and_revocation_interrupt_an_unanswered_request_before_the_next_write() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let store = r#"{"storage":{"op":"set","key":"name","value":"not written"}}"#;
    let item = install(
        &manager,
        &base,
        &[PUBLIC, store, RESULT],
        &["network:public", STORAGE_LOCAL],
    )
    .await;
    for revoke in [false, true] {
        let m = manager.clone();
        let entry = item.clone();
        let request = tokio::spawn(async move { run(&m, &entry).await });
        let (_socket, _) = timeout(Duration::from_secs(5), server.accept())
            .await
            .unwrap()
            .unwrap();
        if revoke {
            manager
                .change(
                    ID.into(),
                    item.revision.clone(),
                    Change::Disable,
                    vec![],
                    "disable".into(),
                )
                .await
                .unwrap();
        } else {
            assert!(manager.cancel("run"));
        }
        let result = timeout(Duration::from_secs(3), request)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Err(PluginError::Cancelled)));
        assert_eq!(manager.counts(), (0, 0));
    }
    let fresh = install(
        &manager,
        &base,
        &[PUBLIC, store, RESULT],
        &["network:public", STORAGE_LOCAL],
    )
    .await;
    assert!(!fresh.services.unwrap().has_data);
}

// 令牌刷新时，另一份 Marcel 选择了「不使用」。不能等到回包才拒绝，
// /private 一旦收到请求可能已经产生了费用。
#[tokio::test]
async fn provider_switched_during_refresh_cannot_send_json_or_file_requests() {
    use crate::plugins::{accounts::AccountEdit, oauth::Tokens, ExtensionCall, ProviderKind};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let transfer = r#"{"transfer":{"route":"private","body":null,"output":{"name":"reply.txt"}}}"#;
    for step in [PRIVATE, transfer] {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(dir.path());
        let other = PluginManager::new(dir.path());
        let kind = ProviderKind::ImageGeneration;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let router = Router::new()
            .route(
                "/token",
                post(move || async move {
                    let selected = other.provider_binding(kind).await.unwrap();
                    assert_eq!(selected.plugin_id.as_deref(), Some(ID));
                    other
                        .select_provider(kind, selected.selection, None)
                        .await
                        .unwrap();
                    json!({"access_token":"synthetic-rotated","expires_in":3600}).to_string()
                }),
            )
            .route(
                "/private",
                post(move || async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    "{}"
                }),
            );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let code = script(&[step, r#"{"result":{"text":"ok"}}"#]);
        let grants = [
            "account.use",
            "network:private",
            "provider:imageGeneration",
            "files.write",
        ];
        let package = bundle_with(ID, "1.0.0", &code, |m| {
            m["api"] = json!("^2.3");
            m["permissions"] = json!({"required":grants,"optional":[]});
            m["services"] = json!({
                "accounts":{"oauth":{
                    "authorizationEndpoint":format!("{base}/authorize"),
                    "tokenEndpoint":format!("{base}/token"),
                    "clientId":"public-client","scopes":["draw"]
                }},
                "routes":[{"id":"private","name":"生成","endpoint":format!("{base}/private"),
                    "method":"POST","useAccount":true}],
                "providers":[{"kind":"imageGeneration","op":2}]
            });
        });
        let digest = crate::plugins::package::digest(&package);
        let item = manager
            .install(
                async { Ok(package) },
                digest,
                None,
                grants.into_iter().map(str::to_owned).collect(),
                "install".into(),
            )
            .await
            .unwrap();
        let ticket = manager.execution.start("login".into(), None).unwrap();
        let signed = manager
            .registry
            .edit_account(
                ID,
                &item.revision,
                ticket,
                AccountEdit::Login {
                    label: "测试".into(),
                    tokens: Tokens {
                        access: Zeroizing::new(KEY.into()),
                        refresh: Some(Zeroizing::new("synthetic-refresh".into())),
                        expires_at: Some(1),
                    },
                },
            )
            .unwrap();

        // 用户主动重选后使用已刷新的令牌，只有新的调用能到达端点。
        for first in [true, false] {
            let current = manager.provider_binding(kind).await.unwrap();
            assert!(current.plugin_id.is_none());
            let selected = manager
                .select_provider(kind, current.selection, Some((&signed).into()))
                .await
                .unwrap()
                .into_iter()
                .find(|binding| binding.kind == kind)
                .unwrap();
            let result = timeout(
                Duration::from_secs(10),
                manager.invoke_extension(
                    &selected.target().unwrap(),
                    ExtensionCall::Provider(kind),
                    json!({"prompt":"test"}),
                    Default::default(),
                ),
            )
            .await
            .unwrap();
            if first {
                assert!(matches!(result, Err(PluginError::Conflict)), "{step}");
                assert_eq!(calls.load(Ordering::SeqCst), 0, "{step}");
            } else {
                assert_eq!(result.unwrap().result["text"], "ok");
                assert_eq!(calls.load(Ordering::SeqCst), 1);
            }
        }
        task.abort();
        let _ = task.await;
    }
}
