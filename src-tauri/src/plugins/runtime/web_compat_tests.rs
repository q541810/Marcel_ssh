//! 普通请求由离线宿主驱动完整工作流。流式测试逐帧交付合成回包，
//! 保持 OfflineHost 拒绝真实流式连接的保障。
use super::{Guest, PluginError};
use crate::plugins::{
    package,
    simulation::{OfflineHost, Reply},
    tests::archive_with,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

const LOOKUP: &str = "network:lookup";
const FETCH: &str = r#"
    export async function run() {
      const headers = new Headers([["Content-Type", "application/json; charset=utf-8"]]);
      headers.append("X-Trace-Id", "test");
      const request = new Request("https://example.invalid/test/资料?q=a%2Bb", {
        method:"post", headers, body: JSON.stringify({count:3}),
      });
      const copy = request.clone();
      const result = await fetch(request);
      const response = result.clone();
      const payload = await result.json();
      let reused = false;
      try { await result.text(); reused = true; } catch {}
      return {result: JSON.stringify([
        payload.value, await response.text(), (await copy.json()).count,
        request.bodyUsed, result.ok, result.status, result.bodyUsed, reused,
        result.headers.get("Content-Type"), result.headers.has("Set-Cookie"),
      ])};
    }
"#;

fn manifest(code: &str) -> Value {
    json!({
        "id":"test.web","version":"1.0.0","api":"^2.9","name":"离线网络","formatVersion":1,
        "runtime":"javascript","runtimeFeatures":["js.compat"],"platforms":[std::env::consts::OS],
        "bufferBytes":8192,"moduleSha256":package::digest(code.as_bytes()),
        "actions":[{"id":"execute","name":"执行","op":1}],
        "permissions":{"required":[],"optional":[LOOKUP,"network:feed","network:post",
            "network:form","network:socket","network:second"]},
        "services":{"routes":[
            {"id":"lookup","name":"检查","method":"POST","endpoint":"https://example.invalid/test",
             "pathKeys":["item"],"queryKeys":["q"],"headerKeys":["X-Trace-Id"]},
            {"id":"feed","name":"订阅","method":"GET","endpoint":"https://example.invalid/feed",
             "stream":"http"},
            {"id":"second","name":"同地址","method":"GET","endpoint":"https://example.invalid/feed"},
            {"id":"post","name":"上传","method":"POST","endpoint":"https://example.invalid/post",
             "bodyFormat":"binary"},
            {"id":"form","name":"提交表单","method":"POST","endpoint":"https://example.invalid/form",
             "bodyFormat":"form"},
            {"id":"socket","name":"文本连接","method":"GET","endpoint":"https://example.invalid/socket",
             "stream":"websocket"}
        ]}
    })
}

fn archive(code: &str) -> Vec<u8> {
    archive_with(manifest(code), code.as_bytes().to_vec())
}

fn guest(code: &str) -> Guest {
    let manifest: package::Manifest = serde_json::from_value(manifest(code)).unwrap();
    Guest::load(
        code.as_bytes(),
        &manifest,
        &manifest.permissions.optional,
        || false,
    )
    .unwrap()
}

fn step(guest: &mut Guest, input: Value) -> Value {
    let output = guest.invoke(1, &input.to_string(), true, || false).unwrap();
    serde_json::from_str(&output).unwrap()
}

#[tokio::test]
async fn fetch_reaches_the_authorized_route_via_the_actual_workflow() {
    let host = OfflineHost::install(&archive(FETCH), &[LOOKUP], |request| {
        assert_eq!(request.route, "lookup");
        assert_eq!(request.method, "POST");
        assert_eq!(request.query, [("q".to_owned(), "a+b".to_owned())]);
        assert_eq!(request.body, Some(json!({"count":3})));
        Ok(Reply::Json(201, json!({"value":"已提交"})))
    })
    .await
    .unwrap();
    let result = host.run("execute", "", "web-fetch").await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&result.output).unwrap(),
        json!([
            "已提交",
            r#"{"value":"已提交"}"#,
            3,
            true,
            true,
            201,
            true,
            false,
            "application/json",
            false
        ])
    );
}

#[tokio::test]
async fn denied_or_cancelled_fetch_does_not_retry_or_fall_back_to_the_network() {
    let denied = OfflineHost::install(&archive(FETCH), &[], |_| panic!("未授权"))
        .await
        .unwrap();
    assert!(matches!(
        denied.run("execute", "", "denied").await,
        Err(PluginError::Denied(_))
    ));
    let ready = Arc::new(Notify::new());
    let started = ready.clone();
    let host = OfflineHost::install(&archive(FETCH), &[LOOKUP], move |_| {
        started.notify_one();
        Ok(Reply::WaitForCancellation)
    })
    .await
    .unwrap();
    let cancel = async {
        ready.notified().await;
        assert!(host.cancel("stop-fetch"));
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(host.run("execute", "", "stop-fetch"), cancel)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(PluginError::Cancelled)));
}

#[test]
fn request_wire_contains_only_the_route_and_declared_values() {
    let mut guest = guest(
        r#"
      export async function run() {
        await fetch("route:lookup/%E5%9B%BE?q=a+b", {method:"POST", body:"null",headers:{"X-TRACE-ID":"ok"}});
        await fetch("route:post", {method:"POST", body:new Uint8Array([1,2,3,4]).subarray(1,3)});
        const params = new URLSearchParams([["x","中 文"],["y","a+b"]]);
        const result = await fetch("route:form", {method:"POST", body:params});
        return {result:[result.status, result.body === null]};
      }
    "#,
    );
    assert_eq!(
        step(&mut guest, json!({})),
        json!({"http":{"route":"lookup","query":{"q":"a b"},"path":{"item":"图"},
            "headers":{"x-trace-id":"ok"},"body":null}})
    );
    let reply = json!({"response":{"status":204,"body":null}});
    assert_eq!(
        step(&mut guest, reply.clone()),
        json!({"http":{"route":"post","binary":"AgM="}})
    );
    assert_eq!(
        step(&mut guest, reply.clone()),
        json!({"http":{"route":"form","form":{"x":"中 文","y":"a+b"}}})
    );
    assert_eq!(step(&mut guest, reply), json!({"result":[204,true]}));
}

#[test]
fn unsupported_requests_never_emit_steps_or_escape_to_a_bare_endpoint() {
    let mut guest = guest(
        r#"
      export async function run() {
        const url = "route:lookup/a";
        const post = {method:"POST", body:"{}"};
        for (const args of [
          ["https://other.invalid/anything"],
          ["https://example.invalid/feed"],
          ["https://example.invalid/test/a/b", post],
          ["route:socket"], ["route:unknown"], ["route:lookup/a"],
          ["route:lookup/%2e%2e", post], ["route:lookup/%2f", post],
          ["route:lookup/a?q=one&q=two", post],
          [url, {...post, headers:{Authorization:"not-a-key"}}],
          [url, {...post, headers:{"X-Trace-Id":"bad\r\nvalue"}}],
          [url, {...post, headers:{"Content-Type":"text/plain"}}],
          [url, {...post, signal:AbortSignal.abort()}],
          ["route:form", {...post,body:"a=1&a=2"}],
        ]) {
          try { await fetch(...args); } catch { continue; }
          throw Error("unexpectedly accepted");
        }
        return {result:"rejected"};
      }
    "#,
    );
    assert_eq!(step(&mut guest, json!({})), json!({"result":"rejected"}));
}

#[test]
fn http_stream_reads_only_on_demand_then_closes_on_early_return() {
    let mut guest = guest(
        r#"
      export async function run(op,input,host) {
        const response = await fetch("route:feed");
        await host.step({http:{route:"second"}});
        const decoder = new TextDecoder();
        let text = "";
        for await (const chunk of response.body) {
          text += decoder.decode(chunk, {stream:true});
          if (text.endsWith("尾")) break;
        }
        return {result:[text,response.body.locked,response.bodyUsed]};
      }
    "#,
    );
    assert_eq!(
        step(&mut guest, json!({})),
        json!({"stream":{"op":"open","request":{"route":"feed"}}})
    );
    assert_eq!(
        step(&mut guest, json!({"stream":{"status":200,"done":false}})),
        json!({"http":{"route":"second"}})
    );
    assert_eq!(
        step(
            &mut guest,
            json!({"response":{"route":"second","status":200,"body":null}})
        ),
        json!({"stream":{"op":"read"}})
    );
    assert_eq!(
        step(
            &mut guest,
            json!({"stream":{"done":false,"text":"进度 🌿\r\n"}})
        ),
        json!({"stream":{"op":"read"}})
    );
    assert_eq!(
        step(&mut guest, json!({"stream":{"done":false,"text":"尾"}})),
        json!({"stream":{"op":"close"}})
    );
    assert_eq!(
        step(&mut guest, json!({"stream":{"done":true}})),
        json!({"result":["进度 🌿\r\n尾",false,true]})
    );
}

#[test]
fn stream_eof_cancel_and_abort_each_finish_once() {
    let mut guest = guest(
        r#"
      export async function run(op,input) {
        const mode = JSON.parse(input).mode;
        const ctrl = new AbortController();
        const response = await fetch("route:feed",{signal:ctrl.signal});
        const reader = response.body.getReader();
        if (mode === "abort") ctrl.abort();
        if (mode === "cancel") await reader.cancel();
        try { return {result:(await reader.read()).done}; }
        catch(e) { return {result:e.name}; }
        finally { reader.releaseLock(); }
      }
    "#,
    );
    for (mode, operation, result) in [
        ("finish", "read", json!(true)),
        ("cancel", "close", json!(true)),
        ("abort", "close", json!("AbortError")),
    ] {
        assert_eq!(
            step(&mut guest, json!({"mode":mode})),
            json!({"stream":{"op":"open","request":{"route":"feed"}}})
        );
        assert_eq!(
            step(&mut guest, json!({"stream":{"status":200,"done":false}})),
            json!({"stream":{"op":operation}})
        );
        assert_eq!(
            step(&mut guest, json!({"stream":{"done":true}})),
            json!({"result":result})
        );
    }
}

#[test]
fn captured_global_fetch_cannot_reuse_a_previous_step_during_an_event() {
    let mut guest = guest(
        r#"
      const send = fetch;
      export async function run() {
        try { await send("route:second"); } catch { return "unavailable"; }
        return {result:true};
      }
    "#,
    );
    assert_eq!(
        step(&mut guest, json!({})),
        json!({"http":{"route":"second"}})
    );
    assert_eq!(
        step(&mut guest, json!({"response":{"status":200,"body":null}})),
        json!({"result":true})
    );
    assert_eq!(guest.call(2, "{}", || false).unwrap(), "unavailable");
}

#[test]
fn cancel_during_pull_discards_late_data_and_does_not_close_twice_on_eof() {
    let mut guest = guest(
        r#"
      export async function run() {
        const response = await fetch("route:feed");
        const reader = response.body.getReader();
        const read = reader.read();
        // 让 pull 开始，再取消同一读者。
        await Promise.resolve();
        await reader.cancel();
        return {result:await read};
      }
    "#,
    );
    for eof in [false, true] {
        assert_eq!(
            step(&mut guest, json!({})),
            json!({"stream":{"op":"open","request":{"route":"feed"}}})
        );
        assert_eq!(
            step(&mut guest, json!({"stream":{"status":200,"done":false}})),
            json!({"stream":{"op":"read"}})
        );
        if !eof {
            assert_eq!(
                step(
                    &mut guest,
                    json!({"stream":{"done":false,"text":"取消后迟到的正文"}})
                ),
                json!({"stream":{"op":"close"}})
            );
        }
        assert_eq!(
            step(&mut guest, json!({"stream":{"done":true}})),
            json!({"result":{"done":true}})
        );
    }
}

#[test]
fn response_consumes_split_utf8_and_rejects_locked_and_used_streams() {
    let mut guest = guest(
        r#"
      export async function run() {
        const original = new TextEncoder().encode("🌊\n再见");
        const res = new Response(new ReadableStream({start(ctrl){
          for(const byte of original) ctrl.enqueue(Uint8Array.of(byte));
          ctrl.close();
        }}));
        const reader = res.body.getReader();
        let rejected = 0;
        try { await res.text(); } catch { rejected++; }
        reader.releaseLock();
        const result = await res.text();
        try { await res.arrayBuffer(); } catch { rejected++; }
        return {result:[result,rejected,res.bodyUsed]};
      }
    "#,
    );
    assert_eq!(
        step(&mut guest, json!({})),
        json!({"result":["🌊\n再见",2,true]})
    );
}

#[test]
fn abort_then_reopen_without_draining_or_letting_stale_readers_touch_the_new_stream() {
    let mut guest = guest(
        r#"
      export async function run(op, input, host) {
        const mode = JSON.parse(input).mode;
        const controller = new AbortController();
        const old = (await fetch("route:feed", {signal:controller.signal})).body.getReader();
        if (mode === "manual-close") await host.step({stream:{op:"close"}});
        else controller.abort();
        let response;
        if (mode === "manual-open") await host.step({stream:{op:"open", request:{route:"feed"}}});
        else response = await fetch("route:feed");
        let previous;
        try { previous = (await old.read()).done; } catch(e) { previous = e.name; }
        const fresh = response ? await response.text() : (await host.step({stream:{op:"read"}})).stream.text;
        return {result:[previous, fresh]};
      }
    "#,
    );
    let open = json!({"stream":{"op":"open","request":{"route":"feed"}}});
    let opened = json!({"stream":{"status":200,"done":false}});
    let read = json!({"stream":{"op":"read"}});
    let closed = json!({"stream":{"done":true}});
    for mode in ["fetch", "manual-close", "manual-open"] {
        assert_eq!(step(&mut guest, json!({"mode":mode})), open);
        assert_eq!(
            step(&mut guest, opened.clone()),
            json!({"stream":{"op":"close"}})
        );
        assert_eq!(step(&mut guest, closed.clone()), open);
        assert_eq!(step(&mut guest, opened.clone()), read);
        let mut result = step(&mut guest, json!({"stream":{"done":false,"text":"新流"}}));
        if mode != "manual-open" {
            assert_eq!(result, read);
            result = step(&mut guest, closed.clone());
        }
        let previous = if mode == "manual-close" {
            json!(true)
        } else {
            json!("AbortError")
        };
        assert_eq!(result, json!({"result":[previous,"新流"]}));
    }
}

#[test]
fn fetch_transfers_a_post_body_once_even_with_init_and_clone_is_explicit() {
    let mut guest = guest(
        r#"
      export async function run(op, input) {
        const mode = JSON.parse(input).mode;
        const request = new Request("route:lookup/a", {method:"POST", body:"1"});
        const copy = request.clone();
        if (request.bodyUsed) throw Error("clone consumed its source");
        const init = {
          empty: {}, signal: {signal:new AbortController().signal}, replacement: {body:"2"}
        }[mode];
        await fetch(request, init);
        if (mode === "replacement") return {result:[request.bodyUsed, await request.json()]};
        try {
          await fetch(request);
          throw Error("body sent twice");
        } catch(e) {
          return {result:[e.name, request.bodyUsed, request.body.locked, await copy.json()]};
        }
      }
    "#,
    );
    for mode in ["plain", "empty", "signal", "replacement"] {
        let replacement = mode == "replacement";
        let body = if replacement { 2 } else { 1 };
        assert_eq!(
            step(&mut guest, json!({"mode":mode})),
            json!({"http":{"route":"lookup","path":{"item":"a"},"body":body}})
        );
        let expected = if replacement {
            json!([false, 1])
        } else {
            json!(["TypeError", true, true, 1])
        };
        // 下一步必须直接结束，不能再交给宿主一条 POST 请求。
        assert_eq!(
            step(&mut guest, json!({"response":{"status":200,"body":true}})),
            json!({"result":expected})
        );
    }
}
