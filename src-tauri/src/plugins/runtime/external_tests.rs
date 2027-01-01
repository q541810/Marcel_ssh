use super::*;
use crate::plugins::{
    package::{Services, CODE_EXECUTE, HOST_INFO, JS_COMPAT, JS_EXTERNAL},
    simulation::{OfflineHost, Reply},
    tests::javascript_bundle,
    workflow::MAX_OPERATIONS,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn manifest() -> Manifest {
    let mut m = super::tests::manifest();
    m.runtime = RUNTIME_JS.into();
    m.api = "^2.14".into();
    m.runtime_features = vec![JS_EXTERNAL.into()];
    m.permissions.required.push(CODE_EXECUTE.into());
    m.services = Some(Services::default());
    m.buffer_bytes = 4096;
    m
}

fn guest(source: &str) -> Guest {
    let m = manifest();
    Guest::load(source.as_bytes(), &m, &m.permissions.required, || false).unwrap()
}

#[test]
fn only_granted_runs_get_the_module_entry_and_old_packages_keep_their_host() {
    let m = manifest();
    let source = b"export function run(op,input,host){return typeof host.module}";
    validate(b"throw 'no preview'; export function run(){}", &m).unwrap();
    assert!(matches!(
        Guest::load(source, &m, &[], || false),
        Err(PluginError::Denied(_))
    ));
    let mut offline = Guest::load_offline(source, &m, || false).unwrap();
    for workflow in [true, false] {
        assert_eq!(
            offline.invoke(1, "{}", workflow, || false).unwrap(),
            "undefined"
        );
    }
    let mut legacy = m.clone();
    legacy.api = "^2.7".into();
    legacy.runtime_features.clear();
    legacy.permissions.required.clear();
    let mut old = Guest::load(source, &legacy, &[], || false).unwrap();
    assert_eq!(old.invoke(1, "{}", true, || false).unwrap(), "undefined");
    let mut current = Guest::load(source, &m, &m.permissions.required, || false).unwrap();
    assert_eq!(current.invoke(1, "{}", true, || false).unwrap(), "function");
}

#[test]
fn switching_modules_copies_only_json_and_never_inherits_even_compat_globals() {
    let source = br#"
        import { Buffer } from 'node:buffer';
        globalThis.privateState = 'parent';
        export async function run(op, input, host) {
            const context = {data: {text: input}};
            const privateReply = {x: 1};
            const callbacks = Object.create({ inherited: () => 'no' });
            callbacks.lookup = async (data, suffix) => {
                await Promise.resolve();
                if (data === context.data || data.text !== 'changed' || suffix !== '!') throw null;
                data.text = 'parent changed';
                return privateReply;
            };
            callbacks.constructor = () => 'named';
            const first = await host.module(`
                const initial = typeof privateState;
                globalThis.privateState = 'first';
                export default async function(context, api) {
                    const caps = [initial, typeof host, typeof std, typeof os, typeof process,
                        typeof fetch, typeof require, typeof Buffer, typeof URL, typeof WebSocket,
                        typeof __TAURI__, typeof window, typeof Atomics, typeof SharedArrayBuffer,
                        typeof api.inherited, typeof api.step, typeof api.lookup.constructor('return globalThis')().host];
                    for (const name of ['node:buffer','./plugin.js','./external','https://example.invalid/a.js']) {
                        try { await import(name); throw 'imported' } catch (e) { if (e === 'imported') throw e; }
                    }
                    context.data.text = 'changed';
                    const reply = await api.lookup(context.data, '!');
                    reply.x++;
                    return [caps.every(x => x === 'undefined'), context.data.text, reply.x,
                            Object.getPrototypeOf(api) === null, await api.constructor()];
                }
            `, context, callbacks);
            const second = await host.module(`
                export default async (context, api) => [typeof privateState, typeof api.lookup, context]
            `, first, {});
            return [second, privateState, context.data.text, privateReply.x, typeof Buffer,
                    typeof host.info.platform, typeof host.step];
        }
    "#;
    let mut m = manifest();
    m.runtime_features.push(JS_COMPAT.into());
    m.permissions.required.push(HOST_INFO.into());
    let mut g = Guest::load(source, &m, &m.permissions.required, || false).unwrap();
    for (workflow, step) in [(true, "function"), (false, "undefined")] {
        let result = g.invoke(1, "原文", workflow, || false).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap(),
            json!([
                [
                    "undefined",
                    "undefined",
                    [true, "changed", 2, true, "named"]
                ],
                "parent",
                "原文",
                1,
                "function",
                "string",
                step
            ])
        );
    }
}

#[test]
fn callbacks_can_delegate_to_another_module_and_resume_after_multiple_real_steps() {
    let mut g = guest(
        r#"
        export async function run(op, input, host) {
            const text = await host.module(`
                export default async (ctx, api) => (await api.wrap(ctx)) + (await api.finish())
            `, JSON.parse(input).input, {
                wrap: item => host.module(`
                    export default async (item, api) => (await api.get(item)).storage.value
                `, item, {get: key => host.step({storage:{op:'get',key}})}),
                finish: async () => (await host.step({storage:{op:'get',key:'last'}})).storage.value
            });
            return {result:text};
        }
    "#,
    );
    for (input, expected) in [
        (
            json!({"input":"first"}),
            json!({"storage":{"op":"get","key":"first"}}),
        ),
        (
            json!({"storage":{"value":"a"}}),
            json!({"storage":{"op":"get","key":"last"}}),
        ),
        (json!({"storage":{"value":"b"}}), json!({"result":"ab"})),
    ] {
        let wire = g.invoke(1, &input.to_string(), true, || false).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&wire).unwrap(), expected);
    }
}

#[test]
fn source_and_callback_exceptions_are_redacted_and_recoverable() {
    let mut g = guest(
        r#"
        export async function run(op, input, host) {
            try { await host.module(input, null, {}); return 'unexpected'; }
            catch (e) {
                const message = await host.module(`
                    export default async (_, api) => {
                        try { await api.private(); } catch (e) { return e.message; }
                    }
                `, null, { private: async () => { throw new Error('private parent'); } });
                return [e.message, message];
            }
        }
    "#,
    );
    for source in [
        "import './plugin.js'; export default () => 'unexpected'",
        "import 'node:fs'; export default () => 'unexpected'",
        "export default 'private'",
        "export default function private(",
        "throw 'private'; export default () => null",
        "export default async () => { throw Error('private') }",
        "export default () => new Promise(()=>{})",
        "export default () => { let cycle={}; cycle.x=cycle; return cycle }",
        "export default () => undefined",
    ] {
        let wire = g.invoke(1, source, true, || false).unwrap();
        assert_eq!(
            wire,
            json!(["External module failed", "Module API call failed"]).to_string()
        );
    }
}

#[test]
fn detached_parallel_and_released_steps_cannot_escape_the_bridge() {
    for body in [
        "host.module('export default () => 1',null,{}); return 1",
        "return Promise.all([host.module('export default () => 1'),host.module('export default () => 2')])",
        "return host.module('export default (c,api) => {api.x(); return 1}',null,{x:()=>1})",
        "return host.module('export default (c,api) => Promise.all([api.x(),api.x()])',null,{x:()=>1})",
        "return host.module('export default (c,api) => api.x()',null,{x:()=>{host.step({wait:{milliseconds:1}});return 1}})",
        "return host.module('export default (c,api) => api.x()',null,{x:()=>host.step({wrap:{id:'a',service:'b',input:{},resume:{}}})})",
        "return host.module('export default () => 1', null, {notCallable:42})",
        "return host.module('export default () => 1', 1n, {})",
    ] {
        let mut g = guest(&format!("export async function run(op,input,host){{{body}}}"));
        assert!(g.invoke(1, "{}", true, || false).is_err(), "{body}");
    }
}

#[test]
fn module_and_parent_share_one_heap_and_all_json_crossings_are_bounded() {
    for body in [
        "return host.module('export default () => 0'+' '.repeat(4096))",
        "return host.module('export default () => 0','文'.repeat(1500))",
        "return host.module('export default () => 0',null,{['a'.repeat(4096)]:()=>0})",
        "return host.module(`export default (c,api) => api.x('a'.repeat(4096))`,null,{x:()=>0})",
        "return host.module(`export default (c,api) => api.x()`,null,{x:()=>'a'.repeat(4096)})",
        "await host.module(`export default () => 'a'.repeat(4096)`); return 0",
    ] {
        let mut g = guest(&format!(
            "export async function run(op,input,host){{{body}}}"
        ));
        assert!(
            matches!(
                g.invoke(1, "{}", true, || false),
                Err(PluginError::Limit(_))
            ),
            "{body}"
        );
    }
    let mut g = guest(
        r#"
        export async function run(op,input,host) {
            const bytes = new ArrayBuffer(18 * 1024 * 1024);
            const value = await host.module('export default () => new ArrayBuffer(18 * 1024 * 1024).byteLength');
            return bytes.byteLength + value;
        }
    "#,
    );
    assert!(g.invoke(1, "{}", true, || false).is_err());
}

#[test]
fn external_loops_observe_deadline_and_cancellation_after_a_step() {
    let mut g = guest("export function run(op,input,host){return host.module('export default () => {while(true){}}')}");
    assert!(matches!(
        g.invoke(1, "{}", true, || false),
        Err(PluginError::Limit(_))
    ));
    let mut g = guest(
        r#"
        export function run(op,input,host) {
            return host.module('export default async (c,api) => {await api.x(); for(;;) await 1}',
                null,{x:()=>host.step({wait:{milliseconds:1}})});
        }
    "#,
    );
    assert_eq!(
        g.invoke(1, "{}", true, || false).unwrap(),
        r#"{"wait":{"milliseconds":1}}"#
    );
    let checks = AtomicUsize::new(0);
    let result = g.invoke(1, r#"{"wait":true}"#, true, move || {
        checks.fetch_add(1, Ordering::Relaxed) > 20
    });
    assert!(matches!(result, Err(PluginError::Cancelled)));
}

#[tokio::test]
async fn real_workflow_charges_and_authorizes_module_requests_without_network_access() {
    let source = r#"
        export async function run(op,input,host) {
            const total = Number(JSON.parse(input).input);
            const value = await host.module(`
                export default async function(n, api) {
                    let answer = '';
                    for (let i = 0; i < n; i++) answer = await api.lookup(i);
                    return answer;
                }
            `, total, {lookup: async n => {
                const {response} = await host.step({http:{route:'lookup',body:{n}}});
                return response.body.answer;
            }});
            return {result:value};
        }
    "#;
    let bytes = javascript_bundle("test.module", "1.0.0", source, |m| {
        m["api"] = json!("^2.14");
        m["runtimeFeatures"] = json!([JS_EXTERNAL]);
        m["permissions"] = json!({"required":[CODE_EXECUTE],"optional":["network:lookup"]});
        m["actions"] = json!([{"id":"run","name":"执行","op":1}]);
        m["services"] = json!({"routes":[{"id":"lookup","name":"查询","method":"POST",
            "endpoint":"https://offline.example.invalid/never-send"}]});
    });
    let denied = OfflineHost::install(&bytes, &[CODE_EXECUTE], |_| panic!("未授权不能发包"))
        .await
        .unwrap();
    assert!(matches!(
        denied.run("run", "1", "denied").await,
        Err(PluginError::Denied(_))
    ));
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let host = OfflineHost::install(&bytes, &[CODE_EXECUTE, "network:lookup"], move |request| {
        let index = calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.route, "lookup");
        assert_eq!(request.method, "POST");
        assert_eq!(request.body, Some(json!({"n":index % MAX_OPERATIONS})));
        Ok(Reply::Json(
            200,
            json!({"answer":format!("response {index}")}),
        ))
    })
    .await
    .unwrap();
    let run = host
        .run("run", &MAX_OPERATIONS.to_string(), "allowed")
        .await
        .unwrap();
    assert_eq!(run.output, format!("response {}", MAX_OPERATIONS - 1));
    let extra = host
        .run("run", &(MAX_OPERATIONS + 1).to_string(), "limit")
        .await;
    assert!(matches!(extra, Err(PluginError::Limit(_))));
    assert_eq!(count.load(Ordering::Relaxed), 2 * MAX_OPERATIONS);
}
