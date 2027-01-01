//! 从普通的渠道配置到本机插件的联调，测试不读用户密钥链、不接外部模型。
use super::manager::LlmManager;
use super::registry::{ChannelConfig, LlmRegistry, ModelEntry};

mod variants;

#[cfg(target_os = "windows")]
mod accounts;

fn registry() -> LlmRegistry {
    let mut reg = LlmRegistry::default();
    reg.channels.push(ChannelConfig {
        id: "source".into(),
        name: "本机模型".into(),
        api_protocol: "plugin".into(),
        base_url: "https://marcel-plugin.invalid/example.provider-go".into(),
        ..Default::default()
    });
    reg.models.push(ModelEntry {
        id: "selected".into(),
        channel_id: "source".into(),
        model_name: "marcel-test".into(),
        ..Default::default()
    });
    reg.net_policy.max_retries = 0;
    reg
}

#[tokio::test]
async fn unavailable_host_does_not_reinterpret_models_as_an_http_channel() {
    let reg = registry();
    let resolved = reg.resolve_default().unwrap();
    assert!(resolved.config.api_key.is_empty());
    assert!(resolved.config.extra_headers.is_empty());
    let manager = LlmManager::new(resolved.config).unwrap();
    assert!(manager.list_models().await.is_err());
}

#[cfg(target_os = "windows")]
mod real_go {
    use super::*;
    use crate::llm::provider::{LlmMessage, LlmProvider, ToolDefinition};
    use crate::llm::streaming::StreamEvent;
    use crate::plugins::{Change, PluginManager, MODEL_PROVIDER};
    use axum::{
        body::Body,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::post,
        Json, Router,
    };
    use serde_json::{json, Value};
    use std::convert::Infallible;
    use std::time::Duration;
    use tokio::sync::{mpsc, watch};
    use tokio::time::timeout;
    use uuid::Uuid;

    const KEY: &str = "local-test-bearer-not-a-real-account";
    const ENDPOINT: &str = "http://127.0.0.1:18189/v1/chat/completions";
    const ID: &str = "example.provider-go";
    const DELTA: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"你好🌏\"}}]}\r\n\r\n";

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    // 完整中文请求要覆盖典型的系统提示与工具定义规模。只测“你好”会漏掉
    // 调试版解释器在 32 KiB 请求下耗尽执行预算的回归。
    fn conversation_text() -> String {
        "内容测试🌏".repeat(2048)
    }

    async fn chat(
        State(sent): State<mpsc::UnboundedSender<()>>,
        headers: HeaderMap,
        Json(request): Json<Value>,
    ) -> Result<Body, StatusCode> {
        assert_eq!(
            headers.get("authorization").unwrap(),
            &format!("Bearer {KEY}")
        );
        assert_eq!(request["model"], "marcel-test");
        assert_eq!(request["stream"], true);
        assert_eq!(request["stream_options"]["include_usage"], true);
        assert!(!request.to_string().contains(KEY));
        sent.send(()).unwrap();
        let input = request["messages"][0]["content"].as_str().unwrap();
        if input == "等待" {
            return Ok(Body::from_stream(futures::stream::pending::<
                Result<String, Infallible>,
            >()));
        }
        if input == "意外断流" {
            return Ok(Body::from(DELTA));
        }
        if input == "工具" {
            assert_eq!(request["tools"][0]["function"]["name"], "demo");
            let first = json!({"choices":[{"delta":{"tool_calls":[{
                "index":0, "id":"call-1", "type":"function",
                "function":{"name":"demo","arguments":"{\"city\":"}
            }]}}]});
            let last = json!({"choices":[{"delta":{"tool_calls":[{
                "index":0,"function":{"arguments":"\"北京\"}"}
            }]},"finish_reason":"tool_calls"}]});
            return Ok(Body::from(format!(
                "data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n"
            )));
        }
        assert!(input == conversation_text());
        let usage = json!({"choices":[{"delta":{},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}});
        let sse = format!(": ping\n\n{DELTA}data: {usage}\n\ndata: [DONE]\r\n\r\n");
        let parts = sse
            .into_bytes()
            .chunks(3)
            .map(|bytes| Ok::<_, Infallible>(bytes.to_vec()))
            .collect::<Vec<_>>();
        Ok(Body::from_stream(futures::stream::iter(parts)))
    }

    fn manager() -> LlmManager {
        LlmManager::new(registry().resolve_default().unwrap().config).unwrap()
    }

    struct AttachedHost;
    impl Drop for AttachedHost {
        fn drop(&mut self) {
            super::super::bind_plugin_host(None);
        }
    }

    // 仅显式运行。只有自己成功绑定回环端口、确认测试包目标后，才允许发送测试正文。
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    #[ignore = "先构建 provider-go 的回环测试包，见 examples/plugins/README.md"]
    async fn model_channel_go_plugin_over_loopback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:18189")
            .await
            .unwrap();
        let (sent, mut requests) = mpsc::unbounded_channel();
        let router = Router::new()
            .route("/v1/chat/completions", post(chat))
            .with_state(sent);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scratch/v2-p2/provider-go-custom.marcel-plugin");
        let bytes = std::fs::read(path).expect("请先构建 Go 回环测试包");
        let dir = tempfile::tempdir().unwrap();
        let host = PluginManager::new(dir.path());
        let preview = host
            .inspect(async { Ok(bytes.clone()) }, id())
            .await
            .unwrap();
        assert_eq!(preview.manifest.id, ID);
        assert_eq!(
            preview.manifest.model_provider.as_ref().unwrap().endpoint,
            ENDPOINT
        );
        let item = host
            .install(
                async { Ok(bytes) },
                preview.digest,
                None,
                vec![MODEL_PROVIDER.into()],
                id(),
            )
            .await
            .unwrap();
        let config = registry().resolve_default().unwrap().config;
        let adapter = super::super::plugin::PluginProvider::with_host(config, host.clone());
        assert_eq!(adapter.list_models().await.unwrap()[0].id, "marcel-test");
        super::super::bind_plugin_host(Some(host.clone()));
        let _attached = AttachedHost;
        let missing = manager();
        assert_eq!(missing.list_models().await.unwrap()[0].id, "marcel-test");
        let text = [LlmMessage::user(conversation_text())];
        assert!(missing.send_message(&text, &[], None).await.is_err());
        assert!(requests.try_recv().is_err());

        // cfg(test) 的模拟槽记住密钥，但旧列表、旧请求和设置不会得到它。
        let saved = host
            .set_model_key(ID.into(), item.revision, Some(KEY.into()))
            .await
            .unwrap();
        assert!(saved.has_model_key);
        assert!(!serde_json::to_string(&host.list().await.unwrap())
            .unwrap()
            .contains(KEY));
        assert!(missing.send_message(&text, &[], None).await.is_err());
        assert!(requests.try_recv().is_err());

        let current = manager();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let answer = current.stream_chat(&text, &[], &tx, None).await.unwrap();
        assert_eq!(answer.content, "你好🌏");
        let mut total = 0;
        while let Ok(event) = rx.try_recv() {
            if let StreamEvent::Usage { usage } = event {
                total = usage.total_tokens;
            }
        }
        assert_eq!(total, 18);
        requests.try_recv().unwrap();
        // 正文恰好填满缓冲区时，加上请求外壳就超出容量。不可截断后发送。
        let large = LlmMessage::user("a".repeat(crate::plugins::MAX_BUFFER_BYTES));
        assert!(current.send_message(&[large], &[], None).await.is_err());
        assert!(requests.try_recv().is_err());

        let tools = [ToolDefinition {
            name: "demo".into(),
            description: "示例".into(),
            parameters: json!({"type":"object"}),
        }];
        let tool_answer = current
            .send_message(&[LlmMessage::user("工具")], &tools, None)
            .await
            .unwrap();
        let calls = tool_answer.tool_calls.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call-1");
        assert_eq!(calls[0].name, "demo");
        assert_eq!(calls[0].arguments, json!({"city":"北京"}));
        requests.try_recv().unwrap();
        assert!(current
            .send_message(&[LlmMessage::user("意外断流")], &[], None)
            .await
            .is_err());
        requests.try_recv().unwrap();

        // 两个并行请求：取消一个不得影响另一个。停用后原修订全部失效。
        let (stop, mut cancel) = watch::channel(false);
        let slow = |llm: LlmManager| {
            tokio::spawn(async move {
                llm.send_message(&[LlmMessage::user("等待")], &[], None)
                    .await
            })
        };
        let other = slow(current.clone());
        let first = {
            let llm = current.clone();
            tokio::spawn(async move {
                llm.send_message(&[LlmMessage::user("等待")], &[], Some(&mut cancel))
                    .await
            })
        };
        for _ in 0..2 {
            timeout(Duration::from_secs(20), requests.recv())
                .await
                .unwrap()
                .unwrap();
        }
        stop.send(true).unwrap();
        let result = timeout(Duration::from_secs(3), first)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Err(crate::error::AppError::Cancelled(_))));
        assert!(!other.is_finished());
        host.change(ID.into(), saved.revision, Change::Disable, vec![], id())
            .await
            .unwrap();
        let revoked = timeout(Duration::from_secs(3), other)
            .await
            .unwrap()
            .unwrap();
        assert!(revoked.is_err());
        assert!(current.send_message(&text, &[], None).await.is_err());
        assert!(manager().list_models().await.is_err());
        assert!(requests.try_recv().is_err());
        host.shutdown();
        server.abort();
    }
}
