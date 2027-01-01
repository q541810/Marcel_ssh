//! 使用测试专用内存模块和动态回环端口验证渠道路由，绝不连接真实供应商。
use super::registry;
use crate::llm::plugin::PluginProvider;
use crate::llm::provider::{LlmMessage, LlmProvider};
use crate::plugins::{test_plugin_bundle, Change, PluginManager, MODEL_PROVIDER};
use axum::{http::HeaderMap, routing::post, Json, Router};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

const ID: &str = "example.provider-go";
fn binding(id: &str) -> String {
    format!("marcel-model-v26-{}-{ID}-{id}", ID.len())
}
fn request() -> String {
    Uuid::new_v4().to_string()
}

// 只在已声明的指定 op 响应。列模型返回静态测试值，原请求由宿主组装，事件直接回显。
fn stub() -> String {
    let models = r#"{"result":{"data":[{"id":"marcel-test"}]}}"#;
    let original = r#"{"useOriginalRequest":true}"#;
    let mut code = String::new();
    let mut cases = String::new();
    for (i, (ops, payload)) in [([11, 21], models), ([12, 22], original)]
        .into_iter()
        .enumerate()
    {
        let at = 8192 + i * 1024;
        let bytes = payload.len();
        code.push_str(&format!(
            "(data (i32.const {at}) {})",
            serde_json::to_string(payload).unwrap()
        ));
        for op in ops {
            cases.push_str(&format!(
                "local.get 0 i32.const {op} i32.eq if i32.const 0 i32.const {at} i32.const {bytes} memory.copy i32.const {bytes} return end "
            ));
        }
    }
    format!(
        r#"{code} (func (export "run") (param i32 i32) (result i32) {cases}
        local.get 0 i32.const 13 i32.eq local.get 0 i32.const 23 i32.eq i32.or
        if local.get 1 return end i32.const -1)"#
    )
}

fn adapter(host: &PluginManager, id: &str) -> PluginProvider {
    let mut reg = registry();
    let alias = binding(id);
    assert!(
        crate::plugins::valid_plugin_id(&alias),
        "旧版必须能保存此渠道"
    );
    reg.channels[0].base_url = format!("https://marcel-plugin.invalid/{alias}");
    let raw = serde_json::to_string(&reg).unwrap();
    let restored: super::LlmRegistry = serde_json::from_str(&raw).unwrap();
    restored.validate().unwrap();
    let config = restored.resolve_default().unwrap().config;
    assert!(config.api_key.is_empty() && config.extra_headers.is_empty());
    PluginProvider::with_host(config, host.clone())
}

async fn send(adapter: &PluginProvider, prompt: &str) -> Result<String, String> {
    let (tx, _rx) = mpsc::unbounded_channel();
    let (reply, _) = adapter
        .execute_stream(&[LlmMessage::user(prompt)], &[], &tx, None, None)
        .await;
    reply.map(|m| m.content).map_err(|e| e.to_string())
}

#[tokio::test]
async fn variants_pin_selection_and_permission_through_list_transform_and_end_of_response() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (sent, mut received) = mpsc::unbounded_channel();
    let single = sent.clone();
    let router = Router::new()
        .route(
            "/one",
            post(
                move |headers: HeaderMap, Json(body): Json<Value>| async move {
                    assert!(!headers.contains_key("authorization"));
                    assert_eq!(body["stream"], true);
                    assert!(body.get("grants").is_none() && body.get("input").is_none());
                    sent.send("one").unwrap();
                    let a =
                        json!({"chunks":[{"choices":[{"delta":{"content":"一"}}]}]}).to_string();
                    if body["messages"][0]["content"] == "断流" {
                        return a;
                    }
                    let b =
                        json!({"chunks":[{"choices":[{"delta":{"content":"号"}}]}],"done":true});
                    format!("{a}\r\n{b}")
                },
            ),
        )
        .route(
            "/two",
            post(move |Json(body): Json<Value>| async move {
                assert_eq!(body["stream"], false);
                assert!(body.get("stream_options").is_none());
                single.send("two").unwrap();
                serde_json::to_string_pretty(&json!({
                    "chunks":[{"choices":[{"delta":{"content":"第二个"}}]}],
                    "done":true
                }))
                .unwrap()
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    let bytes = test_plugin_bundle(ID, "1.0.0", &stub(), |m| {
        m["actions"] = json!([]);
        m["permissions"] =
            json!({"required":[MODEL_PROVIDER],"optional":["network:a","network:b"]});
        m["services"] = json!({
            "routes":[
                {"id":"a","name":"线路一","endpoint":format!("{base}/one"),"method":"POST"},
                {"id":"b","name":"线路二","endpoint":format!("{base}/two"),"method":"POST"}
            ],
            "modelProviders":[
                {"id":"first","name":"一号","route":"a","modelsOp":11,"requestOp":12,"eventOp":13,"streamFormat":"ndjson"},
                {"id":"second","name":"二号","route":"b","modelsOp":21,"requestOp":22,"eventOp":23,"streamFormat":"json"}
            ]
        });
    });
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, request())
        .await
        .unwrap();
    let item = host
        .install(
            async { Ok(bytes) },
            preview.digest,
            None,
            vec![
                MODEL_PROVIDER.into(),
                "network:a".into(),
                "network:b".into(),
            ],
            request(),
        )
        .await
        .unwrap();
    let first = adapter(&host, "first");
    let second = adapter(&host, "second");
    assert!(host.model_identity(ID).await.is_err());
    assert!(host
        .model_identity(&binding("second"))
        .await
        .unwrap()
        .1
        .contains("二号"));
    assert!(adapter(&host, "unknown").list_models().await.is_err());
    assert_eq!(first.list_models().await.unwrap()[0].id, "marcel-test");
    assert_eq!(send(&first, "正常").await.unwrap(), "一号");
    assert_eq!(send(&second, "正常").await.unwrap(), "第二个");
    assert!(send(&first, "断流").await.is_err());
    for expected in ["one", "two", "one"] {
        assert_eq!(received.try_recv().unwrap(), expected);
    }
    host.change(
        ID.into(),
        item.revision,
        Change::Permissions,
        vec![MODEL_PROVIDER.into(), "network:b".into()],
        request(),
    )
    .await
    .unwrap();
    assert!(send(&first, "不能发给另一个供应商").await.is_err());
    assert!(send(&second, "旧修订").await.is_err());
    assert!(adapter(&host, "first").list_models().await.is_err());
    assert!(received.try_recv().is_err());
    assert_eq!(
        send(&adapter(&host, "second"), "新修订").await.unwrap(),
        "第二个"
    );
    assert_eq!(received.try_recv().unwrap(), "two");
    server.abort();
}
