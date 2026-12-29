//! 从本机 Go 包走到浏览器回调、两次换票、服务请求、持久化和模型流。
//! 只接入回环测试服务，系统凭据由测试密钥链代替。
use super::registry;
use crate::llm::{
    plugin::PluginProvider,
    provider::{LlmMessage, LlmProvider},
};
use crate::plugins::{Installed, PluginManager, ServiceChange};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use url::Url;
use uuid::Uuid;

const ID: &str = "example.accounts-go";
const ORIGIN: &str = "http://127.0.0.1:18189";

fn request() -> String {
    Uuid::new_v4().to_string()
}

#[derive(Default)]
struct Provider {
    challenges: HashMap<String, (String, String)>,
    refreshes: usize,
    recipients: Vec<String>,
}

type Lab = Arc<Mutex<Provider>>;

async fn token(State(lab): State<Lab>, body: Bytes) -> Json<Value> {
    let args: HashMap<_, _> = url::form_urlencoded::parse(&body).into_owned().collect();
    assert_eq!(args["client_id"], "marcel-public");
    let mut service = lab.lock().unwrap();
    let (label, generation) = match args["grant_type"].as_str() {
        "authorization_code" => {
            let (challenge, uri) = service.challenges.remove(&args["code"]).unwrap();
            assert_eq!(args["redirect_uri"], uri);
            assert_eq!(
                challenge,
                URL_SAFE_NO_PAD.encode(Sha256::digest(args["code_verifier"].as_bytes()))
            );
            (args["code"].clone(), 0)
        }
        "refresh_token" => {
            assert_eq!(
                args["refresh_token"],
                format!("renew-A-{}", service.refreshes)
            );
            service.refreshes += 1;
            ("A".into(), service.refreshes)
        }
        _ => panic!("unexpected grant"),
    };
    Json(json!({
        "access_token":format!("lab-access-{label}-{generation}"),
        "refresh_token":format!("renew-{label}-{generation}"),
        "expires_in":3600,"token_type":"Bearer"
    }))
}

fn recipient(lab: &Lab, headers: &HeaderMap) -> String {
    assert!(!headers.contains_key("authorization"));
    let value = headers["x-api-key"].to_str().unwrap();
    let mut service = lab.lock().unwrap();
    let label = if value == "lab-access-B-0" {
        "B"
    } else {
        assert_eq!(value, format!("lab-access-A-{}", service.refreshes));
        "A"
    };
    service.recipients.push(label.into());
    label.into()
}

async fn quota(State(lab): State<Lab>, headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(body, json!({"region":"west"}));
    let account = recipient(&lab, &headers);
    let remaining = if account == "A" { 42 } else { 84 };
    Json(json!({"account":account, "remaining":remaining}))
}

async fn models(State(lab): State<Lab>, headers: HeaderMap) -> Json<Value> {
    recipient(&lab, &headers);
    Json(json!({"data":[{"id":"marcel-test"}]}))
}

async fn chat(
    State(lab): State<Lab>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let account = recipient(&lab, &headers);
    assert_eq!(body["model"], "marcel-test");
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
    for private in [
        "settings",
        "accountId",
        "grants",
        "input",
        "useOriginalRequest",
    ] {
        assert!(
            body.get(private).is_none(),
            "请求不应包含宿主字段 {private}"
        );
    }
    let content = body["messages"][0]["content"].as_str().unwrap();
    if content.starts_with("中文") {
        assert!(content == "中文🌏".repeat(90 * 1024));
    }
    let encoded = body.to_string();
    assert!(!encoded.contains("lab-access"));
    assert!(!encoded.contains("renew-"));
    if body["messages"][0]["content"] == "拒绝" {
        return (
            StatusCode::UNAUTHORIZED,
            "upstream-private-diagnostic".to_owned(),
        );
    }
    let text = json!({"choices":[{"delta":{"content":format!("你好，{account} 🌏")}}]});
    let end = json!({"choices":[{"delta":{},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":5,"completion_tokens":4,"total_tokens":9}});
    (
        StatusCode::OK,
        format!("data: {text}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
    )
}

async fn login(host: &PluginManager, item: &Installed, lab: Lab, label: &'static str) -> Installed {
    let (sent, received) = tokio::sync::oneshot::channel();
    // 模拟外部浏览器只返回授权码。真实 token endpoint 必须校验同一个 PKCE 验证串。
    let pending = host.login(
        ID.into(),
        item.revision.clone(),
        label.into(),
        request(),
        move |address| {
            let url = Url::parse(&address).unwrap();
            assert_eq!(url.origin().ascii_serialization(), ORIGIN);
            assert_eq!(url.path(), "/authorize");
            let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(params["code_challenge_method"], "S256");
            assert_eq!(params["scope"], "models");
            let mut redirect = Url::parse(&params["redirect_uri"]).unwrap();
            assert_eq!(redirect.host_str(), Some("127.0.0.1"));
            assert_eq!(redirect.path(), "/oauth/callback");
            lab.lock().unwrap().challenges.insert(
                label.into(),
                (params["code_challenge"].clone(), redirect.to_string()),
            );
            redirect
                .query_pairs_mut()
                .append_pair("code", label)
                .append_pair("state", &params["state"]);
            sent.send(redirect).unwrap();
            Ok(())
        },
    );
    let browser = async {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .get(received.await.unwrap())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        tokio::join!(pending, browser)
    })
    .await
    .unwrap();
    result.unwrap()
}

fn adapter(host: &PluginManager) -> PluginProvider {
    let mut reg = registry();
    reg.channels[0].base_url = format!("https://marcel-plugin.invalid/{ID}");
    PluginProvider::with_host(reg.resolve_default().unwrap().config, host.clone())
}

async fn action(host: &PluginManager, item: &Installed, action: &str) -> String {
    let result = host
        .run(
            ID.into(),
            item.revision.clone(),
            action.into(),
            "".into(),
            request(),
        )
        .await
        .unwrap();
    eprintln!(
        "{action} {:.0} ms, {} KiB",
        result.elapsed_ms,
        result.memory_bytes / 1024
    );
    result.output
}

async fn send(provider: &PluginProvider, text: &str) -> Result<String, String> {
    let (tx, _rx) = mpsc::unbounded_channel();
    let (result, _) = provider
        .execute_stream(&[LlmMessage::user(text)], &[], &tx, None, None)
        .await;
    result.map(|m| m.content).map_err(|error| error.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "先构建 accounts-go 的回环包，见 examples/plugins/README.md"]
async fn accounts_go_over_loopback() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:18189")
        .await
        .unwrap();
    let lab: Lab = Default::default();
    let router = Router::new()
        .route("/token", post(token))
        .route("/models", get(models))
        .route("/quota", post(quota))
        .route("/v1/chat/completions", post(chat))
        .with_state(lab.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let bytes = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scratch/v2-p3/accounts-go.marcel-plugin"),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, request())
        .await
        .unwrap();
    // 仅运行指向已绑定回环地址的包，不对开发者的真实服务发起请求。
    assert_eq!(preview.manifest.id, ID);
    let services = preview.manifest.services.as_ref().unwrap();
    let oauth = services.accounts.as_ref().unwrap().oauth.as_ref().unwrap();
    assert_eq!(oauth.authorization_endpoint, format!("{ORIGIN}/authorize"));
    assert_eq!(oauth.token_endpoint, format!("{ORIGIN}/token"));
    for route in &services.routes {
        assert_eq!(route.endpoint, format!("{ORIGIN}/{}", route.id));
    }
    assert_eq!(
        preview.manifest.model_provider.as_ref().unwrap().endpoint,
        format!("{ORIGIN}/v1/chat/completions")
    );
    let grants = preview
        .manifest
        .permissions
        .required
        .into_iter()
        .chain(preview.manifest.permissions.optional)
        .collect();
    let item = host
        .install(async { Ok(bytes) }, preview.digest, None, grants, request())
        .await
        .unwrap();
    assert!(adapter(&host).list_models().await.is_err());
    assert!(lab.lock().unwrap().recipients.is_empty());

    let a = login(&host, &item, lab.clone(), "A").await;
    let account_id = a.services.as_ref().unwrap().active_account.clone().unwrap();
    let a = host
        .configure(
            ID.into(),
            a.revision,
            ServiceChange::Settings {
                values: json!({"region":"west","details":true,"nickname":"冰"})
                    .as_object()
                    .unwrap()
                    .clone(),
            },
            request(),
        )
        .await
        .unwrap();
    let initial = adapter(&host);
    assert_eq!(initial.list_models().await.unwrap()[0].id, "marcel-test");
    assert_eq!(
        action(&host, &a, "quota").await,
        "冰，剩余额度 42（west，累计查询 1 次）"
    );
    let start = std::time::Instant::now();
    assert_eq!(
        send(&initial, &"中文🌏".repeat(90 * 1024)).await.unwrap(),
        "你好，A 🌏"
    );
    eprintln!("900 KiB chat over loopback: {:.1?}", start.elapsed());
    let b = login(&host, &a, lab.clone(), "B").await;
    assert!(initial.list_models().await.is_err());
    assert!(!action(&host, &b, "history").await.contains("42"));
    assert!(action(&host, &b, "quota").await.contains("84"));
    assert_eq!(send(&adapter(&host), "B").await.unwrap(), "你好，B 🌏");
    assert_eq!(lab.lock().unwrap().recipients, ["A", "A", "A", "B", "B"]);
    drop(initial);
    drop(host);

    // 重启后保留账号、设置和各自的 KV，切回 A 只读到 A 的历史。
    let host = PluginManager::new(dir.path());
    let existing = host.list().await.unwrap().pop().unwrap();
    assert_eq!(existing.services.as_ref().unwrap().accounts.len(), 2);
    assert!(action(&host, &existing, "history").await.contains("84"));
    let switched = host
        .configure(
            ID.into(),
            existing.revision,
            ServiceChange::SelectAccount { account_id },
            request(),
        )
        .await
        .unwrap();
    assert_eq!(
        action(&host, &switched, "history").await,
        "冰，上次剩余额度 42（west，累计查询 1 次）"
    );
    let active = adapter(&host);
    for expected in 1..=2 {
        // 401 不改用 B、不马上重放。在下一次调用前换票。第二次必须使用上一轮的新刷新令牌。
        let error = send(&active, "拒绝").await.unwrap_err();
        assert!(!error.contains("upstream-private-diagnostic"));
        assert_eq!(lab.lock().unwrap().refreshes, expected - 1);
        assert_eq!(send(&active, "继续").await.unwrap(), "你好，A 🌏");
        assert_eq!(lab.lock().unwrap().refreshes, expected);
    }
    let list = serde_json::to_string(&host.list().await.unwrap()).unwrap();
    assert!(!list.contains("lab-access-"));
    assert!(!list.contains("renew-"));
    let last = host
        .configure(
            ID.into(),
            switched.revision,
            ServiceChange::ClearData,
            request(),
        )
        .await
        .unwrap();
    assert!(!last.services.as_ref().unwrap().has_data);
    assert!(!action(&host, &last, "history").await.contains("42"));
    server.abort();
}
