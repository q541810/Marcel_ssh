use std::path::Path;

pub(super) enum Fixture {
    Ready,
    Waiting,
    Probe(String),
}

// 由另一份管理器安装，模拟 GUI 修改本机授权、独立 MCP 进程随时读取。
// 真实的 WASM 只回应 list / apply / inject 三个不同操作。
pub(super) async fn select_test_memory(
    dir: &Path,
    external: bool,
    mode: Fixture,
) -> (crate::plugins::PluginManager, crate::plugins::Installed) {
    use crate::plugins::{test_plugin_bundle, PluginManager, ProviderKind};
    use serde_json::json;
    let host = PluginManager::new(dir);
    let list = if matches!(mode, Fixture::Waiting) {
        json!({"wait":{"milliseconds":30000}})
    } else {
        json!({"result":{"items":[{
            "id":"entry","scope":{"scope":"user","key":""},"kind":"fact",
            "title":"插件记录","content":"插件回读","version":2,"inject":"full",
            "source":"mcp","pinned":false
        }],"more":false}})
    }
    .to_string();
    let inject = json!({"result":{"text":"仅由记忆插件注入"}}).to_string();
    let apply = json!({"result":{"ids":["entry"]}}).to_string();
    // 可控回环只用于检查查询与提交之间的竞态。每次转交真实输入，
    // 测试放行后按原 action 返回响应，便于确认没有偷偷提交第二次。
    let prefix = r#"{"http":{"route":"probe","body":"#;
    let code = format!(
        r#"
        (global $action (mut i32) (i32.const 0))
        (data (i32.const 7168) {prefix:?})
        (data (i32.const 7424) "}}}}")
        (data (i32.const 8192) {list:?})
        (data (i32.const 12288) {inject:?})
        (data (i32.const 16384) {apply:?})
        (func (export "run") (param i32) (param $len i32) (result i32)
          i32.const {probe} if
            global.get $action i32.eqz if
              i32.const {action} i32.load8_u global.set $action
              i32.const {n} i32.const 0 local.get $len memory.copy
              i32.const 0 i32.const 7168 i32.const {n} memory.copy
              local.get $len i32.const {n} i32.add i32.const 7424 i32.const 2 memory.copy
              local.get $len i32.const {overhead} i32.add return
            end
            i32.const {action} global.get $action i32.store8
          end
          i32.const {action} i32.load8_u i32.const 108 i32.eq if
            i32.const 0 i32.const 8192 i32.const {l} memory.copy i32.const {l} return end
          i32.const {action} i32.load8_u i32.const 105 i32.eq if
            i32.const 0 i32.const 12288 i32.const {i} memory.copy i32.const {i} return end
          i32.const {action} i32.load8_u i32.const 97 i32.eq if
            i32.const 0 i32.const 16384 i32.const {a} memory.copy i32.const {a} return end
          unreachable)"#,
        action = r#"{"input":{"action":""#.len(),
        probe = u8::from(matches!(mode, Fixture::Probe(_))),
        n = prefix.len(),
        overhead = prefix.len() + 2,
        l = list.len(),
        i = inject.len(),
        a = apply.len(),
    );
    let mut grants = vec!["provider:memory".to_string()];
    if matches!(mode, Fixture::Probe(_)) {
        grants.push("network:probe".into());
    }
    let bytes = test_plugin_bundle("test.external-memory", "1.0.0", &code, |manifest| {
        manifest["api"] = json!("^2.5");
        manifest["actions"] = json!([]);
        manifest["permissions"] = json!({"required":grants, "optional":["memory.external"]});
        manifest["services"] = json!({"providers":[{"kind":"memory","op":1}]});
        if let Fixture::Probe(endpoint) = &mode {
            manifest["services"]["routes"] = json!([{
                "id":"probe","name":"回环","method":"POST","endpoint":endpoint
            }]);
        }
    });
    let preview = host
        .inspect(async { Ok(bytes.clone()) }, "inspect".into())
        .await
        .unwrap();
    if external {
        grants.push("memory.external".into());
    }
    let item = host
        .install(
            async { Ok(bytes) },
            preview.digest,
            None,
            grants,
            "install".into(),
        )
        .await
        .unwrap();
    host.select_provider(ProviderKind::Memory, String::new(), Some((&item).into()))
        .await
        .unwrap();
    (host, item)
}

/// 让被测调用在插件查询旧版本时暂停，测试放行后再验证有无发出 apply。
pub(super) async fn watched_plugin(
    dir: &Path,
) -> (
    tokio::sync::mpsc::UnboundedReceiver<(serde_json::Value, tokio::sync::oneshot::Sender<()>)>,
    tokio::task::JoinHandle<()>,
) {
    use axum::{routing::post, Json, Router};
    use serde_json::{json, Value};
    use tokio::sync::{mpsc, oneshot};

    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/probe", listener.local_addr().unwrap());
    let (tx, steps) = mpsc::unbounded_channel();
    let route = post(move |Json(body): Json<Value>| {
        let (resume, wait) = oneshot::channel::<()>();
        let query = body["input"]["action"] == "list";
        tx.send((body, resume)).unwrap();
        async move {
            if query {
                let _ = wait.await;
            }
            Json(json!({}))
        }
    });
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/probe", route))
            .await
            .unwrap()
    });
    let (_host, _item) = select_test_memory(dir, true, Fixture::Probe(endpoint)).await;
    (steps, server)
}
