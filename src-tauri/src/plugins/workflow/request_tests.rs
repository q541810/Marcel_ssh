//! 授权范围和报文构造用内存对象验证，连续两次实际手动调用仅连接临时回环服务。
use super::*;
use crate::plugins::{
    tests::{bundle_with, install_with_grants},
    workflow::{object, tests::script},
    PluginManager,
};
use axum::{
    body::Bytes,
    http::{HeaderMap, Uri},
    routing::post,
    Router,
};
use reqwest::header::{COOKIE, SET_COOKIE};
use serde_json::json;
use tokio::net::TcpListener;
use url::Url;

fn route() -> ServiceRoute {
    serde_json::from_value(json!({
        "id":"primary","name":"表单","endpoint":"https://example.invalid/v1/tasks/",
        "method":"POST","pathKeys":["actor", "task"],"headerKeys":["X-Request-Id"],
        "queryKeys":["filter"],"bodyFormat":"form","cookies":true
    }))
    .unwrap()
}

fn prepare(route: &ServiceRoute, step: &str) -> Result<reqwest::Request> {
    let (request, _) = object::<Http>(step)?.prepare(route, None, None)?;
    request.build().map_err(|_| bad_step())
}

#[test]
fn multipart_path_form_and_query_have_separate_encoding_and_cannot_escape_scope() {
    let route = route();
    let step = json!({
        "route":"primary","path":{"task":"id._-~2","actor":"中文"},
        "headers":{"x-request-ID":"123 456"},
        "query":{"filter":"../abc&target=other"},
        "form":{"label":"一 二+/&x=1"}
    });
    let built = prepare(&route, &step.to_string()).unwrap();
    assert_eq!(built.url().as_str(),
        "https://example.invalid/v1/tasks/%E4%B8%AD%E6%96%87/id._-~2?filter=..%2Fabc%26target%3Dother");
    assert_eq!(built.headers()["x-request-id"], "123 456");
    assert_eq!(
        built.headers()[CONTENT_TYPE],
        "application/x-www-form-urlencoded"
    );
    assert_eq!(
        built.body().unwrap().as_bytes().unwrap(),
        b"label=%E4%B8%80+%E4%BA%8C%2B%2F%26x%3D1"
    );
    for bad in [
        "",
        "..",
        ".",
        "a/b",
        "a\\b",
        "user;other",
        "https://other.invalid",
        "//other.invalid",
        "../a",
        "..%2f",
        "%252e%252e",
        "a?b",
        "a#b",
        ".. ",
        "a\u{0}b",
        "a\u{202e}bc",
    ] {
        let mut changed = step.clone();
        changed["path"]["actor"] = json!(bad);
        assert!(prepare(&route, &changed.to_string()).is_err(), "{bad:?}");
    }
    for invalid in [
        json!({"path":{"task":"only"}}),
        json!({"path":{"task":"only","extra":"x"}}),
        json!({"headers":{"X-Request-Id":"secret\r\nHost: other.invalid"}}),
        json!({"headers":{"X-Request-Id":"a","x-request-id":"b"}}),
        json!({"headers":{"X-Plugin-Safe":"but-undeclared"}}),
        json!({"headers":{"Authorization":"forged"}}),
        json!({"headers":{"X-Request-Id":"a\tb"}}),
        json!({"headers":{"x-request-id":"额外"}}),
        json!({"body":null}),
        json!({"binary":"YQ=="}),
        json!({"stream":"http"}),
    ] {
        let mut changed = step.clone();
        changed
            .as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(prepare(&route, &changed.to_string()).is_err(), "{invalid}");
    }
}

#[test]
fn extension_fields_require_named_values_and_a_matching_transport() {
    for bad in [
        r#"{"route":"primary","path":{}}"#,
        r#"{"route":"primary","path":{"id":"a","id":"b"}}"#,
        r#"{"route":"primary","form":{"item":null}}"#,
        r#"{"route":"primary","form":{"q":"a","q":"b"}}"#,
        r#"{"route":"primary","headers":{"x":"t","x":"v"}}"#,
        r#"{"route":"primary","headers":[]}"#,
        r#"{"route":"primary","binary":null}"#,
    ] {
        assert!(object::<Http>(bad).is_err(), "{bad}");
    }
    let mut binary = route();
    binary.body_format = Some("binary".into());
    binary.path_keys = None;
    let step = r#"{"route":"primary","binary":"AAD/"}"#;
    let built = prepare(&binary, step).unwrap();
    assert_eq!(built.headers()[CONTENT_TYPE], "application/octet-stream");
    assert_eq!(built.body().unwrap().as_bytes().unwrap(), &[0, 0, 255]);
    for bad in [
        r#"{"route":"primary","binary":"bad!"}"#,
        r#"{"route":"primary","body":"AAD/"}"#,
        r#"{"route":"primary","binary":"AAD/","body":null}"#,
        r#"{"route":"primary","binary":"AAD/","form":{}}"#,
    ] {
        assert!(prepare(&binary, bad).is_err(), "{bad}");
    }
    binary.stream = Some("http".into());
    assert!(prepare(&binary, step).is_err());
    assert!(object::<Http>(step)
        .unwrap()
        .prepare(&binary, None, Some("http"))
        .is_err());
    binary.cookies = None;
    assert!(object::<Http>(step)
        .unwrap()
        .prepare(&binary, None, Some("http"))
        .is_ok());
    binary.stream = None;
    binary.body_format = None;
    assert!(prepare(&binary, step).is_err());
}

#[test]
fn cookies_are_bound_to_route_account_and_path_and_echoes_are_checked_even_after_rotation() {
    let route = route();
    let url = Url::parse("https://example.invalid/v1/tasks/a/1").unwrap();
    let mut jar = Cookies::default();
    let mut headers = HeaderMap::new();
    for raw in [
        "sid=synthetic-original; HttpOnly; Secure; Path=/v1/tasks",
        "view=42; SameSite=Strict",
        "gone=no; Path=/; Max-Age=-1",
        "expired=no; Path=/; Expires=Wed, 21 Oct 2015 07:28:00 GMT",
        "another=no; Path=/; Domain=other.invalid",
        "__Host-bad=no; Path=/; Domain=example.invalid; Secure",
    ] {
        headers.append(SET_COOKIE, HeaderValue::from_static(raw));
    }
    jar.receive(&route, Some("actor1"), &url, &headers).unwrap();
    let value = jar.header(&route, Some("actor1"), &url).unwrap().unwrap();
    assert!(value.is_sensitive());
    assert_eq!(value, "view=42; sid=synthetic-original");
    assert!(jar.header(&route, Some("actor2"), &url).unwrap().is_none());
    assert!(jar.header(&route, None, &url).unwrap().is_none());
    let mut other = route.clone();
    other.id = "another".into();
    assert!(jar.header(&other, Some("actor1"), &url).unwrap().is_none());
    let unrelated = Url::parse("https://example.invalid/v1/tasks-other/1").unwrap();
    assert!(jar
        .header(&route, Some("actor1"), &unrelated)
        .unwrap()
        .is_none());
    headers.clear();
    headers.append(
        SET_COOKIE,
        HeaderValue::from_static("sid=synthetic-rotated; Path=/v1/tasks"),
    );
    headers.append(SET_COOKIE, HeaderValue::from_static("view=; Max-Age=0"));
    jar.receive(&route, Some("actor1"), &url, &headers).unwrap();
    assert_eq!(
        jar.header(&route, Some("actor1"), &url).unwrap().unwrap(),
        "sid=synthetic-rotated"
    );
    for bad in [
        r#"{"echo":"synthetic-original"}"#,
        r#"{"echo":"synthetic-\u0072otated","echo":"masked"}"#,
        r#"{"echo":"view=42"}"#,
        r#"{"echo":"42"}"#,
    ] {
        let error = jar
            .check_body(serde_json::from_str(bad).unwrap())
            .unwrap_err();
        assert!(matches!(error, PluginError::Denied(_)));
        assert!(!error.to_string().contains("synthetic"));
    }
    jar.check_body(serde_json::from_str(r#"{"count":42,"ok":true}"#).unwrap())
        .unwrap();
}

#[test]
fn cookies_never_escape_the_origin_or_survive_bad_or_oversized_values() {
    let secure = route();
    let mut local = route();
    local.endpoint = "http://127.0.0.1:9090/v1/tasks/".into();
    let url = Url::parse(&local.endpoint).unwrap();
    let mut cookies = Cookies::default();
    let mut headers = HeaderMap::new();
    headers.insert(
        SET_COOKIE,
        HeaderValue::from_static("sid=private-synthetic; Secure; Path=/"),
    );
    assert!(cookies.receive(&secure, None, &url, &headers).is_err());
    assert!(cookies.header(&secure, None, &url).is_err());
    cookies.receive(&local, None, &url, &headers).unwrap();
    assert!(cookies.header(&local, None, &url).unwrap().is_none());
    // 不能因这项 Cookie 未被保存为可发送状态而把它的值交回客体。
    let text = br#"{"echo":"private-synthetic"}"#;
    let error = response_input(&local.id, 200, text, None, Some(&cookies)).unwrap_err();
    assert!(matches!(error, PluginError::Denied(_)));
    assert!(!error.to_string().contains("private-synthetic"));
    headers.insert(SET_COOKIE, HeaderValue::from_static("not a valid cookie"));
    assert!(cookies.receive(&local, None, &url, &headers).is_err());
    let mut huge = url.clone();
    huge.set_path(&format!("/v1/tasks/{}/a", "p".repeat(65536)));
    headers.insert(SET_COOKIE, HeaderValue::from_static("sid=short"));
    assert!(matches!(
        cookies.receive(&local, None, &huge, &headers),
        Err(PluginError::Limit(_))
    ));
}

#[tokio::test]
async fn host_sends_cookies_only_within_one_run_and_same_route_and_never_returns_them() {
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::new(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/form", listener.local_addr().unwrap());
    let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let router = Router::new().route(
        "/form/{id}",
        post(move |uri: Uri, headers: HeaderMap, bytes: Bytes| {
            let tx = tx.clone();
            async move {
                tx.send((uri, headers, bytes)).unwrap();
                (
                    [(SET_COOKIE, "sid=testing-session; HttpOnly; Path=/form")],
                    axum::Json(json!({"ok":true})),
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let first = r#"{"http":{"route":"a","path":{"id":"login"},"headers":{"X-Trace-Id":"42"},"form":{"a":"b"}}}"#;
    let same = r#"{"http":{"route":"a","path":{"id":"step"},"form":{"a":"b"}}}"#;
    let other = r#"{"http":{"route":"b","path":{"id":"step"},"form":{"a":"b"}}}"#;
    let done = r#"{"result":"done"}"#;
    let code = script(&[first, same, other, done, first, same, other, done]);
    let grants = ["network:a", "network:b"];
    let bytes = bundle_with("test.routes", "1.0.0", &code, |m| {
        m["permissions"] = json!({"required":grants,"optional":[]});
        let routes = ["a", "b"].map(|id| {
            json!({
                "id":id,"name":id,"method":"POST","endpoint":endpoint,"bodyFormat":"form",
                "cookies":true,"pathKeys":["id"],"headerKeys":["X-Trace-Id"]
            })
        });
        m["services"] = json!({"routes":routes});
    });
    let installed = install_with_grants(&manager, &bytes, grants.map(String::from).into())
        .await
        .unwrap();
    for i in 0..2 {
        let result = manager
            .run(
                installed.manifest.id.clone(),
                installed.revision.clone(),
                "execute".into(),
                String::new(),
                format!("run-{i}"),
            )
            .await
            .unwrap();
        assert_eq!(result.output, "done");
        for (suffix, expected) in [
            ("login", None),
            ("step", Some("sid=testing-session")),
            ("step", None),
        ] {
            let (uri, headers, body) = seen.try_recv().unwrap();
            assert_eq!(uri.path(), format!("/form/{suffix}"));
            assert_eq!(headers.get(COOKIE).map(|x| x.to_str().unwrap()), expected);
            assert_eq!(headers.get("x-trace-id").is_some(), suffix == "login");
            assert_eq!(body.as_ref(), b"a=b");
        }
    }
    assert!(seen.try_recv().is_err());
    server.abort();
}
