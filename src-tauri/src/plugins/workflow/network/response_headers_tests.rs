//! 正常安装与授权的普通包。所有请求仅送往内存里的模拟传输。
use super::*;
use crate::plugins::{
    execution::Execution,
    tests::{install_with_grants, javascript_bundle},
    ExchangeChange, Installed, PluginManager,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{sync::Notify, time::timeout};

const BOTH: &[&str] = &[NETWORK_REQUEST, NETWORK_RESPONSE_HEADERS];
const TIMEOUT: Duration = Duration::from_secs(10);

fn request(names: Value) -> Result<Network> {
    object(
        &json!({
            "endpoint":"https://offline.invalid/login", "method":"POST", "responseHeaders":names
        })
        .to_string(),
    )
}

#[test]
fn response_headers_must_be_concrete_unique_names_and_never_part_of_a_final_model_request() {
    for names in [
        Value::Null,
        json!("Set-Cookie"),
        json!({"foo":true}),
        json!([]),
        json!(["a", 1]),
        json!([""]),
        json!(["*"]),
        json!(["X-*"]),
        json!(["Location", "location"]),
        json!(["bad:name"]),
        json!([" private"]),
        json!(["private\r\n"]),
        json!(["x".repeat(MAX_BUFFER_BYTES)]),
    ] {
        assert!(!request(names)
            .err()
            .unwrap()
            .to_string()
            .contains("private"));
    }
    assert!(object::<Network>(r#"{"endpoint":"https://offline.invalid","method":"POST","responseHeaders":["a"],"responseHeaders":["b"]}"#).is_err());
    let step = request(json!(["Set-Cookie", "Location", "X-Reply"])).unwrap();
    assert!(step.request.prepare(None).is_err());
}

#[tokio::test]
async fn only_selected_values_must_be_utf8_and_the_whole_encoded_envelope_must_fit() {
    let (_tx, cancel) = watch::channel(false);
    let make = || -> Response {
        axum::http::Response::builder()
            .header("content-type", "text/plain")
            .header("x-ok", "a\"b\\c")
            .header("x-ok", HeaderValue::from_bytes("中文".as_bytes()).unwrap())
            .header("x-bad", HeaderValue::from_bytes(b"private\xff").unwrap())
            .body("body".to_owned())
            .unwrap()
            .into()
    };
    let resume = RawValue::from_string(r#"{"step":"resume"}"#.into()).unwrap();
    let selected = request(json!(["X-OK", "X-Missing"]))
        .unwrap()
        .request
        .response_headers;
    let expected = json!({
        "network":{"status":200,"text":"body","contentType":"text/plain",
                   "headers":{"x-ok":["a\"b\\c","中文"]}},
        "resume":{"step":"resume"}
    });
    let size = expected.to_string().len();
    let read =
        |capacity| read_response(make(), capacity, &cancel, Some(&resume), selected.as_ref());
    let result = read(size).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), expected);
    assert!(matches!(read(size - 1).await, Err(PluginError::Limit(_))));

    let missing = request(json!(["missing"]))
        .unwrap()
        .request
        .response_headers;
    let result = read_response(make(), 4096, &cancel, None, missing.as_ref())
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap()["network"]["headers"],
        json!({})
    );
    let invalid = request(json!(["x-bad"])).unwrap().request.response_headers;
    let error = read_response(make(), 4096, &cancel, None, invalid.as_ref())
        .await
        .unwrap_err();
    assert!(matches!(error, PluginError::Runtime(_)));
    assert!(!error.to_string().contains("private"));
}

fn reply() -> Reply {
    Reply::WithHeaders(
        axum::http::Response::builder()
            .status(302)
            .header("Location", "https://other.invalid/next")
            .header(
                "Set-Cookie",
                "first=a; Expires=Wed, 21 Oct 2037 07:28:00 GMT",
            )
            .header("set-cookie", "second=b; HttpOnly")
            .header("X-Login", "synthetic")
            .header("X-Unselected", "not-shared")
            .body(String::new())
            .unwrap(),
    )
}

fn host(
    dir: &tempfile::TempDir,
    transport: crate::plugins::simulation::Transport,
) -> PluginManager {
    let mut host = PluginManager::new(dir.path());
    host.execution = Execution::with_slots(2);
    Arc::get_mut(&mut host.registry).unwrap().simulation = Some(transport);
    host
}

async fn reader(host: &PluginManager, rights: &[&str], declare: bool) -> Installed {
    let bytes = javascript_bundle(
        "test.reader",
        "1.0.0",
        r#"
        let entered = false;
        export async function run(op, raw, host) {
            if (entered) throw null;
            entered = true;
            const {network, resume} = JSON.parse(raw);
            const endpoint = 'https://OFFLINE.invalid:443/login';
            if (!resume) return {network:{endpoint,method:'POST',resume:{next:2},
                responseHeaders:['SET-cookie','Location','X-Login','Missing']}};
            const h = network.headers;
            if (resume.next !== 2 || network.status !== 302 || Object.keys(h).length !== 3 ||
                h.location[0] !== 'https://other.invalid/next' || h['set-cookie'].length !== 2 ||
                h['set-cookie'][0] !== 'first=a; Expires=Wed, 21 Oct 2037 07:28:00 GMT' ||
                h['set-cookie'][1] !== 'second=b; HttpOnly' || h['x-login'][0] !== 'synthetic') throw null;
            const next = await host.step({network:{endpoint,method:'POST',responseHeaders:['X-LOGIN']}});
            if (JSON.stringify(next.network.headers) !== '{"x-login":["synthetic"]}') throw null;
            return {result:op === 1 ? 'ok' : {ok:true}};
        }
    "#,
        |m| {
            m["api"] = json!("^2.16");
            m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
            m["services"] = json!({
                "provides":[{"id":"reader","name":"读取","op":2,"version":"1.0.0",
                    "parameters":{"type":"object","properties":{},"additionalProperties":false},
                    "returns":{"type":"object","properties":{"ok":{"type":"boolean"}},
                               "required":["ok"],"additionalProperties":false}}],
                "resources":["network"]
            });
            m["permissions"]["required"] = json!(["provide:reader"]);
            m["permissions"]["optional"] = json!([NETWORK_REQUEST]);
            if declare {
                m["services"]["resources"] = json!(["network", "responseHeaders"]);
                m["permissions"]["optional"] = json!(BOTH);
            }
        },
    );
    let mut grants = vec!["provide:reader".to_owned()];
    grants.extend(rights.iter().map(|right| right.to_string()));
    install_with_grants(host, &bytes, grants).await.unwrap()
}

async fn caller(host: &PluginManager, reader: &Installed, grant_network: bool) -> Installed {
    let bytes = javascript_bundle(
        "test.caller",
        "1.0.0",
        r#"
        export async function run(op, raw, host) {
            const {response} = await host.step({call:{id:'reader',input:{}}});
            return {result:response.result.ok ? 'ok' : 'failed'};
        }
    "#,
        |m| {
            m["api"] = json!("^2.16");
            m["actions"] = json!([{"id":"execute","name":"运行","op":1}]);
            m["services"] = json!({
                "requires":[{"id":"reader","name":"读取","version":"^1"}],
                "resources":["network","responseHeaders"]
            });
            m["permissions"] = json!({"required":["require:reader"],"optional":BOTH});
        },
    );
    let mut grants = vec!["require:reader".to_owned()];
    if grant_network {
        grants.extend(BOTH.iter().map(|right| right.to_string()));
    }
    let caller = install_with_grants(host, &bytes, grants).await.unwrap();
    let row = host
        .exchange_bindings()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.consumer_id == caller.manifest.id && row.id == "reader")
        .unwrap();
    host.select_exchange(ExchangeChange {
        consumer_id: row.consumer_id,
        consumer_revision: row.consumer_revision,
        kind: row.kind,
        id: row.id,
        selection: row.selection,
        plugin_id: Some(reader.manifest.id.clone()),
        revision: Some(reader.revision.clone()),
    })
    .await
    .unwrap();
    caller
}

async fn run(host: &PluginManager, item: &Installed) -> Result<String> {
    host.run(
        item.manifest.id.clone(),
        item.revision.clone(),
        "execute".into(),
        String::new(),
        "read".into(),
    )
    .await
    .map(|v| v.output)
}

async fn pending(host: &PluginManager, item: &Installed) -> String {
    loop {
        let mut requests = host.resource_requests();
        if let Some(request) = requests.pop() {
            assert!(requests.is_empty());
            assert_eq!(request.plugin_id, item.manifest.id);
            assert_eq!(request.revision, item.revision);
            assert_eq!(request.origin, "https://offline.invalid");
            assert_eq!(request.method, "POST");
            return request.ticket;
        }
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn the_reader_cannot_borrow_the_callers_declaration_or_grants() {
    for (rights, declared) in [
        (BOTH, true),
        (&[NETWORK_REQUEST][..], true),
        (&[NETWORK_RESPONSE_HEADERS][..], true),
        (&[NETWORK_REQUEST][..], false),
        (&[][..], true),
    ] {
        let allowed = rights == BOTH;
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let sent = calls.clone();
        let host = host(
            &dir,
            Arc::new(move |request| {
                assert_eq!(request.route, ROUTE);
                assert_eq!(request.method, "POST");
                sent.fetch_add(1, Ordering::Relaxed);
                Ok(reply())
            }),
        );
        host.observe_resources(move || assert!(allowed, "未授权不能发出审批"));
        let reader = reader(&host, rights, declared).await;
        let caller = caller(&host, &reader, !allowed).await;
        if allowed {
            let (result, ()) = timeout(TIMEOUT, async {
                tokio::join!(run(&host, &caller), async {
                    let ticket = pending(&host, &reader).await;
                    assert_eq!(calls.load(Ordering::Relaxed), 0);
                    host.resource_reply(&ticket, "session").await.unwrap();
                })
            })
            .await
            .unwrap();
            assert_eq!(result.unwrap(), "ok");
            assert_eq!(calls.load(Ordering::Relaxed), 2);
        } else {
            assert!(matches!(
                timeout(TIMEOUT, run(&host, &caller)).await.unwrap(),
                Err(PluginError::Denied(_))
            ));
            assert_eq!(calls.load(Ordering::Relaxed), 0);
        }
        assert!(host.resource_requests().is_empty());
    }
}

#[tokio::test]
async fn cancellation_and_revocation_discard_the_response_before_resume() {
    for cancel in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let sent = Arc::new(Notify::new());
        let ready = sent.clone();
        let host = host(
            &dir,
            Arc::new(move |_| {
                ready.notify_one();
                Ok(reply())
            }),
        );
        host.observe_resources(|| {});
        let reader = reader(&host, BOTH, true).await;
        let (result, ()) = timeout(TIMEOUT, async {
            tokio::join!(run(&host, &reader), async {
                // 审批期间占满空出的名额，避免重新装入实例和撤权之间发生竞速。
                let ticket = pending(&host, &reader).await;
                let slots = host.execution.reserve_group(None, false, 2).await.unwrap();
                host.resource_reply(&ticket, "session").await.unwrap();
                sent.notified().await;
                if cancel {
                    assert!(host.cancel("read"));
                } else {
                    let id = &reader.manifest.id;
                    let grants = host.resource_grants(id, &reader.revision).unwrap();
                    host.resource_revoke(id, &reader.revision, &grants[0].token)
                        .unwrap();
                }
                drop(slots);
            })
        })
        .await
        .unwrap();
        if cancel {
            assert!(matches!(result, Err(PluginError::Cancelled)));
        } else {
            assert!(matches!(result, Err(PluginError::Denied(_))));
        }
        assert!(host.resource_requests().is_empty());
    }
}
