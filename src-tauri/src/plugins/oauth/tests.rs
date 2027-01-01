use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use axum::{
    http::HeaderMap,
    response::Redirect,
    routing::{get, post},
    Json, Router,
};
use parking_lot::Mutex;
use serde_json::json;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
};

use super::*;

struct Server {
    origin: String,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(routes: impl FnOnce(&str) -> Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = routes(&origin);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { origin, task }
    }
    fn spec(&self) -> OAuthSpec {
        OAuthSpec {
            authorization_endpoint: format!("{}/authorize", self.origin),
            token_endpoint: format!("{}/token", self.origin),
            issuer: None,
            client_id: "test public + &".into(),
            scopes: vec!["models".into(), "data:read".into()],
            authorization_params: Form::new(),
            token_params: Form::new(),
        }
    }
}

type Form = BTreeMap<String, String>;

fn form(input: &[u8]) -> Form {
    url::form_urlencoded::parse(input).into_owned().collect()
}

fn browser() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

async fn start(spec: &OAuthSpec) -> (Form, JoinHandle<Result<Tokens>>) {
    let (tx, rx) = oneshot::channel();
    let spec = spec.clone();
    let task = tokio::spawn(async move {
        login(&spec, move |s| {
            tx.send(s).unwrap();
            Ok(())
        })
        .await
    });
    let url = Url::parse(&rx.await.unwrap()).unwrap();
    assert_eq!(url.path(), "/authorize");
    (url.query_pairs().into_owned().collect(), task)
}

#[tokio::test]
async fn browser_pkce_login_then_rotating_refresh() {
    let forms = Arc::new(Mutex::new(Vec::new()));
    let server = Server::start(|_| {
        let recorded = forms.clone();
        Router::new().route("/token", post(move |headers: HeaderMap, body: Bytes| async move {
            assert_eq!(headers[header::CONTENT_TYPE], "application/x-www-form-urlencoded");
            assert!(!headers.contains_key(header::AUTHORIZATION));
            let fields = form(&body);
            let refreshing = fields["grant_type"] == "refresh_token";
            recorded.lock().push(fields);
            if refreshing {
                Json(json!({"access_token":"a2","refresh_token":"r2","token_type":"bearer"}))
            } else {
                Json(json!({"access_token":"a1","refresh_token":"r1 +&","expires_in":45,"token_type":"Bearer"}))
            }
        }))
    }).await;
    let spec = server.spec();
    let (params, task) = start(&spec).await;
    assert_eq!(params["client_id"], spec.client_id);
    assert_eq!(params["response_type"], "code");
    assert_eq!(params["scope"], "models data:read");
    assert_eq!(params["code_challenge_method"], "S256");
    assert!(!params.contains_key("code_verifier"));
    assert_eq!(params["state"].len(), 43);
    let redirect = &params["redirect_uri"];
    let callback = Url::parse(redirect).unwrap();
    assert_eq!(callback.host_str(), Some("127.0.0.1"));
    assert_eq!(callback.path(), "/oauth/callback");
    assert!(callback.port().is_some());
    let state = &params["state"];
    let valid = format!("{redirect}?state={state}&code=PRIVATE%2Bcode%26test");
    let client = browser();
    for request in [
        client.get(format!("{redirect}?code=not-valid&state=bogus")),
        client.get(format!("{valid}&state={state}")),
        client.get(format!("{valid}&code=extra")),
        client.get(format!("{valid}&error=access_denied")),
        client.get(valid.replace("/oauth/callback", "/not-callback")),
        client.get(&valid).header(header::HOST, "bad.invalid"),
        client.post(&valid),
        client.head(&valid),
    ] {
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert!(forms.lock().is_empty());
    let now = chrono::Utc::now().timestamp();
    let response = client.get(valid).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
    let html = response.text().await.unwrap();
    assert!(!html.contains("PRIVATE") && !html.contains(state));
    assert!(html.contains("Marcel SSH"));
    let tokens = task.await.unwrap().unwrap();
    assert_eq!(*tokens.access, "a1");
    assert!((now + 45..=chrono::Utc::now().timestamp() + 45).contains(&tokens.expires_at.unwrap()));
    let renewed = refresh(&spec, tokens.refresh.as_ref().unwrap(), async { Ok(()) })
        .await
        .unwrap();
    assert_eq!(*renewed.access, "a2");
    assert_eq!(*renewed.refresh.unwrap(), "r2");
    assert!(renewed.expires_at.is_none());
    let recorded = forms.lock();
    assert_eq!(recorded.len(), 2);
    let first = &recorded[0];
    assert_eq!(first["client_id"], spec.client_id);
    assert_eq!(first["code"], "PRIVATE+code&test");
    assert_eq!(&first["redirect_uri"], redirect);
    assert_eq!(first["grant_type"], "authorization_code");
    assert_eq!(first["code_verifier"].len(), 43);
    assert_ne!(first["code_verifier"], params["state"]);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(first["code_verifier"].as_bytes())),
        params["code_challenge"]
    );
    assert_eq!(first.len(), 5);
    assert_eq!(
        recorded[1],
        Form::from([
            ("grant_type".into(), "refresh_token".into()),
            ("client_id".into(), spec.client_id),
            ("refresh_token".into(), "r1 +&".into()),
        ])
    );
}

#[tokio::test]
async fn public_options_reach_only_their_declared_login_or_token_step() {
    let forms = Arc::new(Mutex::new(Vec::new()));
    let server = Server::start(|_| {
        let recorded = forms.clone();
        Router::new().route(
            "/token",
            post(move |body: Bytes| async move {
                recorded.lock().push(form(&body));
                Json(json!({"access_token":"test-only","refresh_token":"test+only"}))
            }),
        )
    })
    .await;
    let mut spec = server.spec();
    spec.authorization_params = Form::from([
        ("prompt".into(), "select_account consent".into()),
        ("access_type".into(), "offline".into()),
        ("audience".into(), "urn:test:desktop+手机".into()),
    ]);
    spec.token_params = Form::from([
        ("resource".into(), "https://api.example.org/通用+v1".into()),
        ("tenant".into(), "tenant_2".into()),
    ]);
    let (params, task) = start(&spec).await;
    for (key, value) in &spec.authorization_params {
        assert_eq!(&params[key], value);
    }
    assert!(spec.token_params.keys().all(|k| !params.contains_key(k)));
    let callback = format!(
        "{}?state={}&code=test-code",
        params["redirect_uri"], params["state"]
    );
    assert_eq!(
        browser().get(callback).send().await.unwrap().status(),
        StatusCode::OK
    );
    let tokens = task.await.unwrap().unwrap();
    refresh(&spec, tokens.refresh.as_ref().unwrap(), async { Ok(()) })
        .await
        .unwrap();
    let forms = forms.lock();
    assert_eq!(forms.len(), 2);
    assert_eq!(forms[0]["grant_type"], "authorization_code");
    assert_eq!(forms[0]["code"], "test-code");
    assert_eq!(forms[1]["grant_type"], "refresh_token");
    assert_eq!(forms[1]["refresh_token"], "test+only");
    for fields in forms.iter() {
        assert_eq!(fields["client_id"], spec.client_id);
        for (key, value) in &spec.token_params {
            assert_eq!(&fields[key], value);
        }
        assert!(spec
            .authorization_params
            .keys()
            .all(|k| !fields.contains_key(k)));
    }
}

#[tokio::test]
async fn unexpected_oauth_params_abort_before_open_or_refresh_claim() {
    let server = Server::start(|_| Router::new()).await;
    let mut spec = server.spec();
    spec.authorization_params
        .insert("state".into(), "test".into());
    assert!(login(&spec, |_| panic!("unexpected browser"))
        .await
        .is_err());
    spec.authorization_params.clear();
    spec.token_params
        .insert("refresh_token".into(), "test".into());
    assert!(
        refresh(&spec, "test-only", async { panic!("unexpected claim") })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn login_attempts_are_independent_and_cancellation_closes_the_listener() {
    let server = Server::start(|_| Router::new()).await;
    let (a, first) = start(&server.spec()).await;
    let (b, second) = start(&server.spec()).await;
    assert_ne!(a["redirect_uri"], b["redirect_uri"]);
    assert_ne!(a["state"], b["state"]);
    assert_ne!(a["code_challenge"], b["code_challenge"]);
    let client = browser();
    let callback = |state: &str| {
        format!(
            "{}?error=access_denied&error_description=PRIVATE&state={state}",
            b["redirect_uri"]
        )
    };
    assert_eq!(
        client
            .get(callback(&a["state"]))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    first.abort();
    assert!(first.await.is_err_and(|e| e.is_cancelled()));
    let url = Url::parse(&a["redirect_uri"]).unwrap();
    assert!(TcpStream::connect(("127.0.0.1", url.port().unwrap()))
        .await
        .is_err());
    let page = client
        .get(callback(&b["state"]))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!page.contains("PRIVATE"));
    assert!(matches!(second.await.unwrap(), Err(PluginError::Denied(s)) if !s.contains("PRIVATE")));
}

#[tokio::test(start_paused = true)]
async fn browser_timeout_and_open_failure_do_not_leave_a_listener() {
    let server = Server::start(|_| Router::new()).await;
    let mut spec = server.spec();
    spec.scopes.clear();
    let (params, job) = start(&spec).await;
    assert!(!params.contains_key("scope"));
    tokio::time::advance(Duration::from_secs(301)).await;
    assert!(matches!(job.await.unwrap(), Err(PluginError::Runtime(s)) if s.contains("超时")));
    let url = Url::parse(&params["redirect_uri"]).unwrap();
    assert!(TcpStream::connect(("127.0.0.1", url.port().unwrap()))
        .await
        .is_err());
    let mut opened = None;
    let err = login(&spec, |s| {
        opened = Some(
            Url::parse(&s)
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect::<Form>(),
        );
        Err(failure("PRIVATE"))
    })
    .await
    .err()
    .unwrap();
    assert!(!err.to_string().contains("PRIVATE"));
    let url = Url::parse(&opened.unwrap()["redirect_uri"]).unwrap();
    assert!(TcpStream::connect(("127.0.0.1", url.port().unwrap()))
        .await
        .is_err());
}

#[tokio::test]
async fn cross_origin_authorization_and_refresh_require_matching_discovery() {
    let hits = Arc::new(AtomicUsize::new(0));
    let token_server = Server::start(|_| {
        let hits = hits.clone();
        Router::new().route(
            "/token",
            post(move || async move {
                hits.fetch_add(1, Ordering::Relaxed);
                Json(json!({"access_token":"accepted"}))
            }),
        )
    })
    .await;
    let endpoint = token_server.spec().token_endpoint;
    let lookups = Arc::new(AtomicUsize::new(0));
    let auth_server = Server::start(|origin| {
        let document = json!({
            "issuer":origin,
            "authorization_endpoint":format!("{origin}/authorize"),
            "token_endpoint":endpoint,
            "authorization_response_iss_parameter_supported":true,
        });
        let lookups = lookups.clone();
        Router::new().route(
            "/.well-known/openid-configuration",
            get(move || async move {
                lookups.fetch_add(1, Ordering::Relaxed);
                Json(document)
            }),
        )
    })
    .await;
    let mut spec = auth_server.spec();
    spec.token_endpoint = endpoint;
    for issuer in ["", "&iss=https%3A%2F%2Fother.invalid"] {
        let (params, job) = start(&spec).await;
        let callback = format!(
            "{}?state={}&code=test{issuer}",
            params["redirect_uri"], params["state"]
        );
        browser().get(callback).send().await.unwrap();
        assert!(matches!(job.await.unwrap(), Err(PluginError::Runtime(_))));
    }
    assert_eq!(hits.load(Ordering::Relaxed), 0);
    let (params, job) = start(&spec).await;
    let callback = format!(
        "{}?state={}&code=test&iss={}",
        params["redirect_uri"], params["state"], auth_server.origin
    );
    browser().get(callback).send().await.unwrap();
    assert_eq!(*job.await.unwrap().unwrap().access, "accepted");
    let tokens = refresh(&spec, "refresh", async { Ok(()) }).await.unwrap();
    assert_eq!(*tokens.access, "accepted");
    assert!(tokens.refresh.is_none());
    assert_eq!(hits.load(Ordering::Relaxed), 2);
    assert_eq!(lookups.load(Ordering::Relaxed), 4);
    let stale = refresh(&spec, "stale", async {
        assert_eq!(lookups.load(Ordering::Relaxed), 5);
        Err(PluginError::Conflict)
    })
    .await;
    assert!(matches!(stale, Err(PluginError::Conflict)));
    assert_eq!(hits.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn issuer_matches_exact_tenant_and_uses_specified_discovery_paths() {
    let tokens = Server::start(|_| {
        Router::new().route(
            "/token",
            post(|| async { Json(json!({"access_token":"accepted"})) }),
        )
    })
    .await;
    let mut spec = tokens.spec();
    for value in ["", "/"] {
        let (_, issuer) = verify_endpoints(&spec).await.unwrap();
        assert!(!issuer.required);
        assert!(issuer.matches(&format!("{}{value}", tokens.origin)));
        assert!(!issuer.matches(&format!("{}/different", tokens.origin)));
    }
    spec.issuer = Some(format!("{}/tenant/", tokens.origin));
    for suffix in ["", "/tenant", "/tenant/"] {
        let (params, job) = start(&spec).await;
        let mut callback = Url::parse(&params["redirect_uri"]).unwrap();
        callback
            .query_pairs_mut()
            .append_pair("state", &params["state"])
            .append_pair("code", "test");
        if !suffix.is_empty() {
            callback
                .query_pairs_mut()
                .append_pair("iss", &format!("{}{suffix}", tokens.origin));
        }
        browser().get(callback).send().await.unwrap();
        assert_eq!(job.await.unwrap().is_ok(), suffix == "/tenant/");
    }
    spec.issuer = Some("https://example.invalid".into());
    assert!(verify_endpoints(&spec).await.is_err());
    spec.issuer = Some(format!("{}/tenant?wrong=1", tokens.origin));
    assert!(verify_endpoints(&spec).await.is_err());

    let endpoint = tokens.spec().token_endpoint;
    for route in [
        "/.well-known/oauth-authorization-server/tenant",
        "/tenant/.well-known/openid-configuration",
    ] {
        let auth = Server::start(|origin| {
            let document = json!({
                "issuer":format!("{origin}/tenant/"),
                "authorization_endpoint":format!("{origin}/authorize"),
                "token_endpoint":endpoint,
            });
            Router::new().route(route, get(move || async move { Json(document) }))
        })
        .await;
        let mut spec = auth.spec();
        spec.token_endpoint = endpoint.clone();
        spec.issuer = Some(format!("{}/tenant/", auth.origin));
        let (_, issuer) = verify_endpoints(&spec).await.unwrap();
        assert_eq!(issuer.id, spec.issuer.as_deref().unwrap());
        spec.issuer = Some(format!("{}/tenant", auth.origin));
        assert!(verify_endpoints(&spec).await.is_err());
    }
}

#[tokio::test]
async fn mismatched_metadata_and_redirects_cannot_receive_credentials() {
    let hits = Arc::new(AtomicUsize::new(0));
    let receiver = Server::start(|_| {
        let hits = hits.clone();
        Router::new().fallback(move || async move {
            hits.fetch_add(1, Ordering::Relaxed);
            Json(json!({"access_token":"PRIVATE"}))
        })
    })
    .await;
    let target = receiver.spec().token_endpoint;
    for field in ["issuer", "authorization_endpoint", "token_endpoint"] {
        let auth_server = Server::start(|origin| {
            let mut document = json!({
                "issuer":origin,
                "authorization_endpoint":format!("{origin}/authorize"),
                "token_endpoint":target,
            });
            document[field] = json!("https://other.invalid");
            Router::new().route(
                "/.well-known/oauth-authorization-server",
                get(move || async move { Json(document) }),
            )
        })
        .await;
        let mut spec = auth_server.spec();
        spec.token_endpoint = target.clone();
        let result = login(&spec, |_| panic!("未核实端点不应该打开浏览器")).await;
        assert!(matches!(result, Err(PluginError::Runtime(_))));
        assert!(matches!(
            refresh(&spec, "PRIVATE", async { Ok(()) }).await,
            Err(PluginError::Runtime(_))
        ));
    }
    let redirects = Server::start(|_| {
        let target = target.clone();
        Router::new().fallback(move || async move { Redirect::temporary(&target) })
    })
    .await;
    let mut spec = redirects.spec();
    assert!(matches!(
        refresh(&spec, "PRIVATE", async { Ok(()) }).await,
        Err(PluginError::Runtime(_))
    ));
    spec.token_endpoint = target;
    assert!(matches!(
        refresh(&spec, "PRIVATE", async { Ok(()) }).await,
        Err(PluginError::Runtime(_))
    ));
    assert_eq!(hits.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn token_response_is_bounded_and_does_not_surface_provider_errors() {
    let server = Server::start(|_| {
        Router::new().route(
            "/token",
            post(|| async { Json(json!({"access_token":"x".repeat(MAX_RESPONSE)})) }),
        )
    })
    .await;
    assert!(
        matches!(refresh(&server.spec(), "r", async { Ok(()) }).await, Err(PluginError::Runtime(s)) if s.contains("过大"))
    );
    for (status, body, revoked) in [
        (
            400,
            r#"{"error":"invalid_grant","error_description":"PRIVATE"}"#,
            true,
        ),
        (401, r#"{"error":"invalid_grant"}"#, true),
        (
            400,
            r#"{"error":"invalid_client","access_token":"PRIVATE"}"#,
            false,
        ),
        (503, r#"{"error":"invalid_grant"}"#, false),
        (400, "PRIVATE", false),
        (200, "PRIVATE", false),
        (
            200,
            r#"{"access_token":"PRIVATE","error":"invalid_grant"}"#,
            false,
        ),
        (
            200,
            r#"{"access_token":"PRIVATE","access_token":"again"}"#,
            false,
        ),
        (200, r#"{"access_token":"PRIVATE\nline"}"#, false),
        (
            200,
            r#"{"access_token":"PRIVATE","refresh_token":" "}"#,
            false,
        ),
        (
            200,
            r#"{"access_token":"PRIVATE","token_type":"DPoP"}"#,
            false,
        ),
        (200, r#"{"access_token":"PRIVATE","expires_in":0}"#, false),
        (
            200,
            r#"{"access_token":"PRIVATE","expires_in":18446744073709551615}"#,
            false,
        ),
    ] {
        let err = parse_tokens(StatusCode::from_u16(status).unwrap(), body.as_bytes())
            .err()
            .unwrap();
        assert_eq!(matches!(err, PluginError::Denied(_)), revoked);
        assert!(!err.to_string().contains("PRIVATE"));
    }
}
