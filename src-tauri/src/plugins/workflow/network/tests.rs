use super::*;
use crate::plugins::{
    registry::Registry,
    simulation::{OfflineHost, Reply},
    tests::bundle_with,
    workflow::tests::script,
};
use serde_json::json;

#[path = "response_headers_tests.rs"]
mod response_headers;

fn prepare(value: Value) -> Result<(String, Method, RequestBuilder)> {
    object::<Network>(&value.to_string())?
        .request
        .prepare(Some(http::REQUEST_TIMEOUT))
}

#[test]
fn only_workflow_steps_set_a_deadline_on_the_response_body() {
    let step = json!({"endpoint":"https://stream.invalid/api", "method":"POST"});
    let model = object::<Network>(&step.to_string())
        .unwrap()
        .request
        .prepare(None)
        .unwrap()
        .2;
    assert_eq!(model.build().unwrap().timeout(), None);
    let ordinary = prepare(step).unwrap().2.build().unwrap();
    assert_eq!(ordinary.timeout(), Some(&http::REQUEST_TIMEOUT));
}

#[test]
fn only_one_named_request_with_strict_string_fields_is_accepted() {
    for value in [
        r#"["https://example.invalid","GET"]"#,
        r#"{"endpoint":"https://example.invalid","method":"GET","method":"POST"}"#,
        r#"{"endpoint":"https://example.invalid","method":"GET","useAccount":true}"#,
        r#"{"endpoint":"https://example.invalid","method":"GET","query":{"a":"1","a":"2"}}"#,
        r#"{"endpoint":"https://example.invalid","method":"GET","headers":{"k":"1","k":"2"}}"#,
        r#"{"endpoint":"https://example.invalid","method":"GET","query":{"bad":true}}"#,
        r#"{"endpoint":"https://example.invalid","method":"GET","headers":null}"#,
        r#"{"endpoint":"https://example.invalid","method":"GET","query":[]}"#,
        r#"{"endpoint":"https://example.invalid","method":"POST","text":null}"#,
    ] {
        assert!(serde_json::from_str::<Network>(value).is_err());
    }
}

#[test]
fn target_method_and_payload_are_rejected_before_requesting_access() {
    for endpoint in [
        "http://example.invalid/",
        "http://localhost/",
        "https://user@example.invalid/",
        "https://example.invalid/../other",
        "https://example.invalid/?q=hidden",
        "https://example.invalid/#hidden",
        "file:///hidden",
    ] {
        let error = prepare(json!({"endpoint":endpoint,"method":"POST"}))
            .err()
            .unwrap();
        assert!(!error.to_string().contains("hidden"));
    }
    for bad in [
        json!({"method":"TRACE"}),
        json!({"method":"CONNECT"}),
        json!({"method":"get"}),
        json!({"method":"GET","body":null}),
        json!({"method":"POST","resume":{}}),
        json!({"method":"HEAD","text":""}),
        json!({"method":"POST","body":null,"text":""}),
    ] {
        let mut request = bad;
        request["endpoint"] = json!("https://example.invalid/");
        assert!(prepare(request).is_err());
    }
}

#[test]
fn control_headers_aliases_and_duplicate_names_cannot_change_the_approved_request() {
    for name in [
        "Host",
        "Connection",
        "TE",
        "Transfer-Encoding",
        "Content-Length",
        "Upgrade",
        "Proxy-Authorization",
        "proxy_connection",
        "HTTP2-Settings",
        "Trailer",
        "Expect",
        "Keep-Alive",
        "X-HTTP-Method-Override",
        "X_Forwarded_Host",
        "X-Original-URL",
        "Forwarded",
        "Sec-WebSocket-Key",
        "X-Real-IP",
        "Origin",
        "Referer",
        "bad:name",
    ] {
        let error = prepare(json!({
            "endpoint":"https://example.invalid/hidden", "method":"POST",
            "headers":{(name):"private-value"}
        }))
        .err()
        .unwrap();
        assert!(matches!(error, PluginError::Denied(_)), "{name}");
        assert!(!error.to_string().contains("private-value"));
        assert!(!error.to_string().contains("hidden"));
    }
    for headers in [
        json!({"Authorization":"test", "authorization":"test2"}),
        json!({"Authorization":"test\r\nHost: other"}),
        json!({"X-Plugin":"trailing "}),
    ] {
        assert!(prepare(json!({
            "endpoint":"https://example.invalid/", "method":"POST", "headers":headers
        }))
        .is_err());
    }
}

#[test]
fn approval_uses_the_sent_origin_and_method_not_path_or_encoded_query() {
    let (origin, method, request) = prepare(json!({
        "endpoint":"https://EXAMPLE.invalid:443/private", "method":"PATCH",
        "headers":{"Authorization":"plugin-only", "X-Token":"guest", "Content-Type":"application/custom"},
        "query":{"a?&":"中文 +/#&q=2"}, "text":"a=1&b=2"
    })).unwrap();
    let request = request.build().unwrap();
    assert_eq!(origin, "https://example.invalid");
    assert_eq!(request.url().origin().ascii_serialization(), origin);
    assert_eq!(request.url().path(), "/private");
    assert_eq!(
        request.url().query_pairs().into_owned().collect::<Vec<_>>(),
        [("a?&".to_owned(), "中文 +/#&q=2".to_owned())]
    );
    assert_eq!(request.method(), &method);
    assert_eq!(method, Method::PATCH);
    assert_eq!(request.timeout(), Some(&http::REQUEST_TIMEOUT));
    assert_eq!(request.headers()[CONTENT_TYPE], "application/custom");
    assert!(request.headers()["authorization"].is_sensitive());
    assert!(request.headers()["x-token"].is_sensitive());
    assert!(!request.headers().contains_key("cookie"));
    assert_eq!(request.body().unwrap().as_bytes().unwrap(), b"a=1&b=2");

    let (origin, _, request) = prepare(json!({
        "endpoint":"http://[::1]:8080/login", "method":"POST", "body":null
    }))
    .unwrap();
    let request = request.build().unwrap();
    assert_eq!(origin, "http://[::1]:8080");
    assert_eq!(request.headers().len(), 1);
    assert_eq!(request.headers()[CONTENT_TYPE], "application/json");
    assert_eq!(request.body().unwrap().as_bytes().unwrap(), b"null");
}

#[tokio::test]
async fn network_step_needs_an_actual_grant_even_in_the_offline_host() {
    let code = script(&[r#"{"network":{"method":"GET","endpoint":"https://example.invalid/"}}"#]);
    let bytes = bundle_with("test.network", "1.0.0", &code, |m| {
        m["api"] = json!("^2.14");
        m["permissions"] = json!({"required":[], "optional":[NETWORK_REQUEST]});
        m["services"] = json!({"resources":["network"]});
    });
    let host = OfflineHost::install(&bytes, &[], |_| panic!("未授权请求不得发包"))
        .await
        .unwrap();
    assert!(matches!(
        host.run("execute", "", "denied").await,
        Err(PluginError::Denied(_))
    ));
}

#[tokio::test]
async fn offline_transport_is_used_once_even_for_non_success_status_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut registry = Registry::new(dir.path());
    let (stop, cancel) = watch::channel(false);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    registry.simulation = Some(Arc::new(move |request| {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(request.route, "$network");
        assert_eq!(request.method, "POST");
        assert_eq!(request.body, Some(json!({"n":7})));
        assert_eq!(request.query, [("q".to_owned(), "a+b".to_owned())]);
        Ok(Reply::Json(401, json!({"login":true})))
    }));
    let request = || {
        prepare(json!({
            "endpoint":"https://offline.example.invalid/never-send", "method":"POST",
            "query":{"q":"a+b"}, "body":{"n":7}
        }))
        .unwrap()
        .2
    };
    let response = http::send_request(&registry, ROUTE, request(), &cancel, http::network_error)
        .await
        .unwrap();
    let delivered = read_response(response, 4096, &cancel, None, None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&delivered).unwrap(),
        json!({
            "network":{"status":401,"text":"{\"login\":true}"}
        })
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    registry.simulation = Some(Arc::new(|_| Err(PluginError::Conflict)));
    assert!(matches!(
        http::send_request(&registry, ROUTE, request(), &cancel, http::network_error).await,
        Err(PluginError::Conflict)
    ));
    stop.send(true).unwrap();
    assert!(matches!(
        read_response(
            axum::http::Response::new("ok".to_owned()).into(),
            4096,
            &cancel,
            None,
            None
        )
        .await,
        Err(PluginError::Cancelled)
    ));
}

#[tokio::test]
async fn only_utf8_and_content_type_fit_for_the_guest_are_delivered() {
    let (_tx, cancel) = watch::channel(false);
    let make = |bytes: Vec<u8>| -> Response {
        axum::http::Response::builder()
            .status(302)
            .header("content-type", "text/plain")
            .header("set-cookie", "hidden")
            .header("location", "https://other.invalid/")
            .body(bytes)
            .unwrap()
            .into()
    };
    let text = "中文\u{0001}";
    let expected = json!({"network":{"status":302,"text":text,"contentType":"text/plain"}});
    let size = expected.to_string().len();
    let reply = read_response(make(text.as_bytes().to_vec()), size, &cancel, None, None)
        .await
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&reply).unwrap(), expected);
    for bytes in [text.as_bytes().to_vec(), vec![b'x'; size + 1]] {
        assert!(matches!(
            read_response(make(bytes), size - 1, &cancel, None, None).await,
            Err(PluginError::Limit(_))
        ));
    }
    let error = read_response(make(b"hidden\xff".to_vec()), 4096, &cancel, None, None)
        .await
        .unwrap_err();
    assert!(!error.to_string().contains("hidden"));
}
