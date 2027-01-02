//! 仅供 Rust 单测的离线宿主。用真实管理器读包、检查授权、执行步骤和取消；
//! 只有 SQLite 改为内存库、HTTP 发送改为测试回调。没有连接真实服务的后备路径。
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;

use super::{
    tests::install_with_grants, ExtensionCall, ExtensionContext, ExtensionOutput, ExtensionTarget,
    PluginError, PluginManager, Result, RunResult,
};

pub(crate) struct OfflineHost {
    host: PluginManager,
    target: ExtensionTarget,
    _dir: tempfile::TempDir,
}

/// 只把测试需要匹配的字段交给脚本，不开放请求头、账号、文件对象或服务地址。
pub(crate) struct Request<'a> {
    pub route: &'a str,
    pub method: &'a str,
    pub query: Vec<(String, String)>,
    pub body: Option<Value>,
    pub text: Option<String>,
}

pub(crate) enum Reply {
    Json(u16, Value),
    Text(u16, String),
    WithHeaders(axum::http::Response<String>),
    WaitForCancellation,
}

pub(super) type Transport = Arc<dyn Fn(Request<'_>) -> Result<Reply> + Send + Sync>;

impl OfflineHost {
    pub(crate) async fn install(
        archive: &[u8],
        grants: &[&str],
        transport: impl Fn(Request<'_>) -> Result<Reply> + Send + Sync + 'static,
    ) -> Result<Self> {
        let dir = tempfile::tempdir().map_err(|_| PluginError::Storage)?;
        let mut host = PluginManager::new(dir.path());
        let db = Arc::get_mut(&mut host.registry).ok_or(PluginError::Conflict)?;
        db.simulation = Some(Arc::new(transport));
        let grants = grants.iter().map(|g| g.to_string()).collect();
        let item = install_with_grants(&host, archive, grants).await?;
        Ok(Self {
            host,
            target: (&item).into(),
            _dir: dir,
        })
    }

    pub(crate) async fn run(
        &self,
        action: &str,
        input: &str,
        request_id: &str,
    ) -> Result<RunResult> {
        self.host
            .run(
                self.target.id.clone(),
                self.target.revision.clone(),
                action.into(),
                input.into(),
                request_id.into(),
            )
            .await
    }

    pub(crate) async fn extension(
        &self,
        call: ExtensionCall<'_>,
        input: Value,
    ) -> Result<ExtensionOutput> {
        self.host
            .invoke_extension(&self.target, call, input, ExtensionContext::default())
            .await
    }

    pub(crate) fn cancel(&self, request_id: &str) -> bool {
        self.host.cancel(request_id)
    }
}

pub(super) async fn respond(
    transport: &Transport,
    route: &str,
    request: reqwest::RequestBuilder,
    cancel: &watch::Receiver<bool>,
) -> Result<reqwest::Response> {
    let bad = super::workflow::bad_step;
    let request = request.build().map_err(|_| bad())?;
    let bytes = request
        .body()
        .map(|body| body.as_bytes().ok_or_else(bad))
        .transpose()?;
    // 只有按需网络允许原始文本；不能让固定 JSON 路由的测试误接受错误正文。
    let (body, text) = match bytes {
        Some(bytes)
            if route == "$network"
                && request
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .is_some_and(|value| !value.as_bytes().starts_with(b"application/json")) =>
        {
            (
                None,
                Some(std::str::from_utf8(bytes).map_err(|_| bad())?.to_owned()),
            )
        }
        Some(bytes) => (
            Some(serde_json::from_slice(bytes).map_err(|_| bad())?),
            None,
        ),
        None => (None, None),
    };
    let reply = transport(Request {
        route,
        method: request.method().as_str(),
        query: request.url().query_pairs().into_owned().collect(),
        body,
        text,
    })?;
    let (status, text) = match reply {
        Reply::Json(status, body) => (status, body.to_string()),
        Reply::Text(status, body) => (status, body),
        Reply::WithHeaders(response) => return Ok(response.into()),
        Reply::WaitForCancellation => {
            let mut stop = cancel.clone();
            let _ = stop.wait_for(|value| *value).await;
            return Err(PluginError::Cancelled);
        }
    };
    let response = axum::http::Response::builder()
        .status(status)
        .body(text)
        .map_err(|_| bad())?;
    Ok(response.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{
        package,
        tests::{archive_with, bundle_with},
        workflow::tests::script,
        STORAGE_LOCAL,
    };
    use serde_json::json;
    use tokio::sync::Notify;

    const GRANTS: &[&str] = &["network:lookup", STORAGE_LOCAL, "automation:ready"];

    fn services(m: &mut Value) {
        m["api"] = json!("^2.7");
        m["permissions"] = json!({"required":[], "optional":GRANTS});
        m["services"] = json!({
            "routes":[{"id":"lookup","name":"检查","method":"POST","queryKeys":["q"],
                       "endpoint":"https://offline.example.invalid/never-send"}],
            "automations":[{"id":"ready","name":"测试","op":2,"event":"connected"}]
        });
    }

    fn wasm() -> Vec<u8> {
        let code = script(&[
            r#"{"http":{"route":"lookup","query":{"q":"a+b"},"body":{"n":7}}}"#,
            r#"{"storage":{"op":"set","key":"memo","value":"done"}}"#,
            r#"{"result":"done"}"#,
        ]);
        bundle_with("test.wasm", "1.0.0", &code, services)
    }

    fn javascript() -> Vec<u8> {
        let source = br#"
            export async function run(op, input, host) {
                if (op === 2) return {result: {}};
                const first = JSON.parse(input).input;
                if (first === 'read') {
                    const reply = await host.step({storage: {op:'get',key:'memo'}});
                    return {result: reply.storage.value ?? 'empty'};
                }
                const reply = await host.step({http: {route:'lookup',query:{q:'a+b'},body:{n:7}}});
                const value = reply.response.body.answer;
                await host.step({storage:{op:'set',key:'memo',value}});
                return {result:value};
            }
        "#;
        let mut manifest = json!({
            "id":"test.js","version":"1.0.0","name":"测试","formatVersion":1,
            "runtime":package::RUNTIME_JS,"platforms":[std::env::consts::OS],
            "actions":[{"id":"execute","name":"执行","op":1}],
            "moduleSha256":package::digest(source),"bufferBytes":4096,
        });
        services(&mut manifest);
        archive_with(manifest, source.to_vec())
    }

    fn reply(request: Request<'_>) -> Result<Reply> {
        assert_eq!(request.route, "lookup");
        assert_eq!(request.method, "POST");
        assert_eq!(request.query, [("q".to_owned(), "a+b".to_owned())]);
        assert_eq!(request.body, Some(json!({"n":7})));
        Ok(Reply::Json(200, json!({"answer":"done"})))
    }

    #[tokio::test]
    async fn both_runtimes_run_real_steps_but_only_use_isolated_data() {
        for bytes in [wasm(), javascript()] {
            let host = OfflineHost::install(&bytes, GRANTS, reply).await.unwrap();
            let result = host.run("execute", "lookup", "session").await.unwrap();
            assert_eq!(result.output, "done");
            assert!(result.memory_bytes > 0);
            let report = host
                .host
                .diagnostics(host.target.id.clone(), host.target.revision.clone(), false)
                .await
                .unwrap();
            let report = serde_json::to_value(report).unwrap();
            assert_eq!(report["records"].as_array().unwrap().len(), 1);
            assert!(
                report["records"][0]["peakBytes"].as_u64().unwrap() >= result.memory_bytes as u64
            );
        }
        let host = OfflineHost::install(&javascript(), GRANTS, reply)
            .await
            .unwrap();
        assert_eq!(
            host.run("execute", "read", "a").await.unwrap().output,
            "empty"
        );
        host.run("execute", "lookup", "b").await.unwrap();
        assert_eq!(
            host.run("execute", "read", "c").await.unwrap().output,
            "done"
        );
        let output = host
            .extension(
                ExtensionCall::Automation("ready"),
                json!({"event":"connected"}),
            )
            .await
            .unwrap();
        assert_eq!(output.result, json!({}));
        let report = host
            .host
            .diagnostics(host.target.id.clone(), host.target.revision.clone(), false)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(report).unwrap()["records"][0]["outcome"],
            "已返回"
        );
    }

    #[tokio::test]
    async fn denied_steps_do_not_reach_the_mock_and_service_errors_stay_redacted() {
        for bytes in [wasm(), javascript()] {
            let denied = OfflineHost::install(&bytes, &[], |_| panic!("未授权步骤不应送出"))
                .await
                .unwrap();
            assert!(matches!(
                denied.run("execute", "lookup", "a").await,
                Err(PluginError::Denied(_))
            ));
            let failed = OfflineHost::install(&bytes, GRANTS, |_| {
                Ok(Reply::Json(429, json!({"error":"private-body"})))
            })
            .await
            .unwrap();
            let error = failed.run("execute", "lookup", "a").await.unwrap_err();
            assert!(matches!(error, PluginError::Runtime(_)));
            let message = error.to_string();
            assert!(message.contains("429") && !message.contains("private-body"));
        }
    }

    #[tokio::test]
    async fn cancellation_while_waiting_never_falls_back_to_real_http_and_can_retry() {
        for bytes in [wasm(), javascript()] {
            let ready = Arc::new(Notify::new());
            let started = ready.clone();
            let attempts = std::sync::atomic::AtomicUsize::new(0);
            let host = OfflineHost::install(&bytes, GRANTS, move |request| {
                if attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                    started.notify_one();
                    Ok(Reply::WaitForCancellation)
                } else {
                    reply(request)
                }
            })
            .await
            .unwrap();
            let cancel = async {
                ready.notified().await;
                assert!(host.cancel("stop"));
            };
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                tokio::join!(host.run("execute", "lookup", "stop"), cancel)
            })
            .await
            .unwrap();
            assert!(matches!(result, Err(PluginError::Cancelled)));
            assert_eq!(
                host.run("execute", "lookup", "again").await.unwrap().output,
                "done"
            );
        }
    }
}
