//! 从已安装 JS 包验收 2.16。每轮独占临时目录、内存插件库和审批队列；凭据走测试 vault。
use super::*;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::time::timeout;
use zeroize::Zeroizing;

mod operations;

const WAIT: Duration = Duration::from_secs(10);
const LOCAL: &str = "credentials.local";
const NETWORK: &str = "network.request";
const HEADERS: &str = "network.responseHeaders";

fn devices() -> impl Iterator<Item = usize> {
    [2, 4].into_iter().filter(|n| *n <= execution::SLOTS)
}

fn offline(dir: &tempfile::TempDir, slots: usize) -> PluginManager {
    let mut host = PluginManager::new(dir.path());
    host.execution = execution::Execution::with_slots(slots);
    Arc::get_mut(&mut host.registry).unwrap().simulation =
        Some(Arc::new(|_| panic!("本地操作不得发送网络请求")));
    host
}

fn package(id: &str, version: &str, source: &str, describe: impl FnOnce(&mut Value)) -> Vec<u8> {
    javascript_bundle(id, version, source, |m| {
        m["api"] = json!("^2.16.0");
        m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
        describe(m);
    })
}

async fn grant(host: &PluginManager, item: &Installed, grants: Vec<String>) -> Installed {
    host.change(
        item.manifest.id.clone(),
        item.revision.clone(),
        Change::Permissions,
        grants,
        request(),
    )
    .await
    .unwrap()
    .unwrap()
}

const CREDENTIAL: &str = r#"
export async function run(op, raw, host) {
    const command = JSON.parse(JSON.parse(raw).input);
    const reply = await host.step({credential:{key:'session', ...command}});
    return {result:JSON.stringify(reply)};
}
"#;

fn wallet(id: &str, version: &str) -> Vec<u8> {
    package(id, version, CREDENTIAL, |m| {
        m["permissions"]["optional"] = json!([LOCAL]);
        m["services"] = json!({"resources":["credentials"]});
    })
}

async fn credential(host: &PluginManager, item: &Installed, command: Value) -> Result<Value> {
    let text = run(host, item, &command.to_string()).await?;
    Ok(serde_json::from_str(&text).unwrap())
}

#[tokio::test]
async fn same_key_is_private_to_the_package_and_reload_is_not_replacement() {
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        let bytes = wallet("offline.first", "1.0.0");
        let first = install_with_grants(&host, &bytes, vec![LOCAL.into()])
            .await
            .unwrap();
        let other =
            install_with_grants(&host, &wallet("offline.other", "1.0.0"), vec![LOCAL.into()])
                .await
                .unwrap();
        let missing = json!({"credential":{"found":false}});
        let found = json!({"credential":{"found":true}});
        let get = json!({"op":"get"});
        let set = json!({"op":"set","value":"模拟甲\n🌏"});
        assert_eq!(credential(&host, &first, set).await.unwrap(), found);
        assert_eq!(
            credential(&host, &other, get.clone()).await.unwrap(),
            missing
        );
        let set = json!({"op":"set","scope":"plugin","value":"模拟乙"});
        assert_eq!(credential(&host, &other, set).await.unwrap(), found);
        let reloaded = host
            .reload(
                async { Ok(bytes) },
                first.manifest.id.clone(),
                first.revision.clone(),
                first.digest.clone(),
                first.grants.clone(),
                request(),
            )
            .await
            .unwrap();
        assert_ne!(reloaded.revision, first.revision);
        assert_eq!(reloaded.digest, first.digest);
        let read = json!({"op":"get","scope":"plugin"});
        assert_eq!(
            credential(&host, &reloaded, read).await.unwrap(),
            json!({"credential":{"found":true,"value":"模拟甲\n🌏"}})
        );
        assert_eq!(
            credential(&host, &other, get.clone()).await.unwrap(),
            json!({"credential":{"found":true,"value":"模拟乙"}})
        );
        let replacement =
            install_with_grants(&host, &wallet("offline.first", "1.0.1"), vec![LOCAL.into()])
                .await
                .unwrap();
        assert_ne!(replacement.digest, reloaded.digest);
        assert!(credential(&host, &reloaded, get.clone()).await.is_err());
        assert_eq!(
            credential(&host, &replacement, get.clone()).await.unwrap(),
            missing
        );
        let remove = json!({"op":"remove"});
        assert_eq!(
            credential(&host, &other, remove.clone()).await.unwrap(),
            found
        );
        assert_eq!(
            credential(&host, &other, get.clone()).await.unwrap(),
            missing
        );
        assert_eq!(
            credential(&host, &other, remove.clone()).await.unwrap(),
            missing
        );

        let set = json!({"op":"set","value":"模拟丙"});
        assert_eq!(credential(&host, &other, set.clone()).await.unwrap(), found);
        let revoked = grant(&host, &other, vec![]).await;
        assert!(credential(&host, &other, get.clone()).await.is_err());
        for command in [get, set, remove] {
            assert!(matches!(
                credential(&host, &revoked, command).await,
                Err(PluginError::Denied(_))
            ));
        }
        change(&host, &revoked, Change::Remove).await.unwrap();
    }
}

#[tokio::test]
async fn selected_account_and_plugin_have_independent_values_for_the_same_key() {
    let id = "offline.scoped";
    let bytes = package(id, "1.0.0", CREDENTIAL, |m| {
        m["permissions"] = json!({"required":[LOCAL,ACCOUNT_USE],"optional":["network:offline"]});
        m["services"] = json!({
            "resources":["credentials"], "accounts":{},
            "routes":[{"id":"offline","name":"未授权","useAccount":true,
                       "method":"GET","endpoint":"https://offline.invalid/unused"}]
        });
    });
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let host = offline(&dir, slots);
        let item = install_with_grants(&host, &bytes, vec![LOCAL.into(), ACCOUNT_USE.into()])
            .await
            .unwrap();
        let set = json!({"op":"set","value":"插件"});
        let found = json!({"credential":{"found":true}});
        assert_eq!(credential(&host, &item, set).await.unwrap(), found);
        let get = json!({"op":"get","scope":"account"});
        assert!(matches!(
            credential(&host, &item, get.clone()).await,
            Err(PluginError::Denied(_))
        ));
        let add = |label: &str| ServiceChange::AddKey {
            label: label.into(),
            key: Zeroizing::new(format!("offline-only-{label}")),
        };
        let first = host
            .configure(id.into(), item.revision, add("A"), request())
            .await
            .unwrap();
        let account_id = first
            .services
            .as_ref()
            .unwrap()
            .active_account
            .clone()
            .unwrap();
        let set = json!({"op":"set","scope":"account","value":"账号甲"});
        assert_eq!(credential(&host, &first, set).await.unwrap(), found);
        let second = host
            .configure(id.into(), first.revision, add("B"), request())
            .await
            .unwrap();
        assert_eq!(
            credential(&host, &second, get.clone()).await.unwrap(),
            json!({"credential":{"found":false}})
        );
        assert_eq!(
            credential(&host, &second, json!({"op":"get"}))
                .await
                .unwrap(),
            json!({"credential":{"found":true,"value":"插件"}})
        );
        let switch = ServiceChange::SelectAccount { account_id };
        let active = host
            .configure(id.into(), second.revision, switch, request())
            .await
            .unwrap();
        assert_eq!(
            credential(&host, &active, get).await.unwrap(),
            json!({"credential":{"found":true,"value":"账号甲"}})
        );
        change(&host, &active, Change::Remove).await.unwrap();
    }
}

const LOGIN: &str = r#"
export async function run(op, raw, host) {
    const request = {method:'POST', endpoint:'https://offline.invalid/login'};
    const key = 'login';
    if (JSON.parse(raw).input === 'login') {
        const {network} = await host.step({network:{...request,
            responseHeaders:['X-Session','SET-cookie','X-Missing']}});
        const {credential} = await host.step({credential:{op:'set',key,value:network.headers['x-session'][0]}});
        return {result:JSON.stringify({network,credential})};
    }
    const {credential} = await host.step({credential:{op:'get',key}});
    const {network} = await host.step({network:request});
    return {result:JSON.stringify({network,credential})};
}
"#;

#[tokio::test]
async fn ordinary_network_selects_only_named_headers_and_can_save_one_between_runs() {
    let bytes = package("offline.login", "1.0.0", LOGIN, |m| {
        m["permissions"]["optional"] = json!([NETWORK, HEADERS, LOCAL]);
        m["services"] = json!({"resources":["network","responseHeaders","credentials"]});
    });
    for slots in devices() {
        let dir = tempfile::tempdir().unwrap();
        let mut host = offline(&dir, slots);
        let sent = Arc::new(AtomicUsize::new(0));
        let calls = sent.clone();
        Arc::get_mut(&mut host.registry).unwrap().simulation = Some(Arc::new(move |req| {
            assert_eq!((req.route, req.method), ("$network", "POST"));
            calls.fetch_add(1, Ordering::Relaxed);
            let response = axum::http::Response::builder()
                .header("X-Session", "offline-42")
                .header("Set-Cookie", "a=1; Expires=Wed, 21 Oct 2037 07:28:00 GMT")
                .header("set-cookie", "b=2")
                .header("X-Other", "not-requested")
                .body("ok".to_owned())
                .unwrap();
            Ok(simulation::Reply::WithHeaders(response))
        }));
        host.observe_resources(|| panic!("缺一项网络授权也不得发起审批"));
        let mut item = install(&host, &bytes).await.unwrap();
        for permission in [NETWORK, HEADERS] {
            item = grant(&host, &item, vec![LOCAL.into(), permission.into()]).await;
            assert!(matches!(
                timeout(WAIT, run(&host, &item, "login")).await.unwrap(),
                Err(PluginError::Denied(_))
            ));
        }
        assert_eq!(sent.load(Ordering::Relaxed), 0);
        host.observe_resources(|| {});
        let all = vec![NETWORK.into(), HEADERS.into(), LOCAL.into()];
        let item = grant(&host, &item, all).await;
        let (text, ()) = timeout(WAIT, async {
            tokio::try_join!(run(&host, &item, "login"), async {
                loop {
                    if let Some(req) = host.resource_requests().pop() {
                        assert_eq!(req.plugin_id, item.manifest.id);
                        assert_eq!(req.revision, item.revision);
                        assert_eq!(req.origin, "https://offline.invalid");
                        assert_eq!(req.method, "POST");
                        assert_eq!(sent.load(Ordering::Relaxed), 0);
                        break host.resource_reply(&req.ticket, "session").await;
                    }
                    tokio::task::yield_now().await;
                }
            })
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            json!({
                "network":{"status":200,"text":"ok","headers":{
                    "x-session":["offline-42"],
                    "set-cookie":["a=1; Expires=Wed, 21 Oct 2037 07:28:00 GMT","b=2"]
                }},
                "credential":{"found":true}
            })
        );
        let text = timeout(WAIT, run(&host, &item, "resume"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            json!({"network":{"status":200,"text":"ok"},
                   "credential":{"found":true,"value":"offline-42"}})
        );
        assert_eq!(sent.load(Ordering::Relaxed), 2);
        assert!(host.resource_requests().is_empty());
        change(&host, &item, Change::Remove).await.unwrap();
    }
}
