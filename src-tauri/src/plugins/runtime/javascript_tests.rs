use super::*;
use crate::plugins::package::{digest, Services, HOST_INFO};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn manifest() -> Manifest {
    let mut m = super::tests::manifest();
    m.runtime = RUNTIME_JS.to_owned();
    m.api = "^2.7".to_owned();
    m.buffer_bytes = 4096;
    m.permissions.optional.push(HOST_INFO.into());
    m
}

fn load(source: &str, services: bool) -> Guest {
    let mut m = manifest();
    m.services = services.then(Services::default);
    Guest::load(source.as_bytes(), &m, &[], || false).unwrap()
}

#[test]
fn preview_only_compiles_and_errors_do_not_echo_source_or_input() {
    let m = manifest();
    let code = b"throw 'confidential'; export function run(){}";
    validate(code, &m).unwrap();
    let err = Guest::load(code, &m, &[], || false).err().unwrap();
    assert!(!err.to_string().contains("confidential"));
    for code in [
        "import 'node:fs'; export function run(){}",
        "import '../a.js'; export function run(){}",
        "import './missing.js'; export function run(){}",
        "import 'https://example.invalid/x.js'; export function run(){}",
        "export function run() { confidential",
    ] {
        let err = validate(code.as_bytes(), &m).unwrap_err().to_string();
        assert!(!err.contains("confidential") && !err.contains("example.invalid"));
    }
    for code in ["export const run = 1", "export function other(){}"] {
        assert!(Guest::load(code.as_bytes(), &m, &[], || false).is_err());
    }
    let mut guest = load(
        "export async function run(op,input){throw new Error(input)}",
        false,
    );
    assert!(!guest
        .call(1, "正文", || false)
        .unwrap_err()
        .to_string()
        .contains("正文"));
}

#[test]
fn import_depth_counts_the_longest_chain_including_preloaded_dependencies() {
    fn payload(files: Vec<(String, String)>) -> Vec<u8> {
        let mut bytes = vec![];
        for (name, code) in files {
            for field in [name, code] {
                bytes.extend_from_slice(&(field.len() as u32).to_le_bytes());
                bytes.extend_from_slice(field.as_bytes());
            }
        }
        bytes
    }
    // 文件名按序使最深的子模块最先加载，不能仅凭加载回调的当前递归次数判断。
    let chain = |depth: usize| {
        let mut files = vec![("d00.js".into(), "export function run(){return 1}".into())];
        for i in 1..depth {
            let name = if i + 1 == depth {
                "plugin.js".into()
            } else {
                format!("d{i:02}.js")
            };
            files.push((name, format!("export {{run}} from './d{:02}.js'", i - 1)));
        }
        payload(files)
    };
    let m = manifest();
    validate(&chain(JS_MAX_IMPORT_DEPTH), &m).unwrap();
    assert!(validate(&chain(JS_MAX_IMPORT_DEPTH + 1), &m).is_err());
    let cycle = payload(vec![
        ("a.js".into(), "import './plugin.js'".into()),
        (
            "plugin.js".into(),
            "import './a.js';export function run(){}".into(),
        ),
    ]);
    assert!(validate(&cycle, &m).is_err());
    let mut main = String::new();
    let mut flat = vec![];
    for i in 0..(JS_MAX_IMPORT_DEPTH + 10) {
        main.push_str(&format!("import './f{i}.js';"));
        flat.push((format!("f{i}.js"), "export const value=1".into()));
    }
    main.push_str("export function run(){return 'ok'}");
    flat.push(("plugin.js".into(), main));
    let bytes = payload(flat);
    validate(&bytes, &m).unwrap();
    let mut guest = Guest::load(&bytes, &m, &[], || false).unwrap();
    assert_eq!(guest.call(1, "", || false).unwrap(), "ok");
}

#[test]
fn javascript_has_no_native_apis_and_info_requires_a_current_grant() {
    let code = br#"export async function run(op,input,host){
      let imported = true;
      try { await import(input) } catch { imported = false }
      return { imported, info:host.info, caps:[
         typeof host.step,typeof std,typeof os,typeof process,typeof require,
         typeof fetch,typeof WebSocket,typeof XMLHttpRequest,typeof Deno,typeof Bun,
         typeof __TAURI__,typeof window,typeof document,typeof Atomics,typeof SharedArrayBuffer
      ] }
    }"#;
    let m = manifest();
    for granted in [false, true] {
        let grants = if granted {
            vec![HOST_INFO.to_owned()]
        } else {
            vec![]
        };
        let mut guest = Guest::load(code, &m, &grants, || false).unwrap();
        let output = guest.call(1, "node:fs", || false).unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(value["imported"], false);
        assert!(value["caps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item == "undefined"));
        if granted {
            assert_eq!(value["info"]["platform"], std::env::consts::OS);
            assert_eq!(value["info"]["api"], crate::plugins::package::API_VERSION);
        } else {
            assert!(value["info"].is_null());
        }
    }
}

#[test]
fn javascript_receives_unsigned_operation_numbers_for_workflows_and_events() {
    let mut guest = load(
        r#"export async function run(op, input, host) {
            if (!host.step) return op;
            await host.step({storage:{op:'get', key:String(op)}});
            return {result:op};
        }"#,
        true,
    );
    for op in [1, i32::MAX as u32, 1 << 31, 2_854_348_845, u32::MAX] {
        let step = guest.invoke(op, "{}", true, || false).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&step).unwrap()["storage"]["key"],
            op.to_string()
        );
        let result = guest
            .invoke(op, r#"{"storage":{"value":null}}"#, true, || false)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap()["result"],
            op
        );
        assert_eq!(guest.call(op, "", || false).unwrap(), op.to_string());
    }
}

#[test]
fn async_steps_resume_in_order_and_event_calls_are_direct() {
    let mut guest = load(
        r#"
      let calls=0;
      export async function run(op,input,host) {
        calls++;
        if(op===2) return {calls, event:input, step:typeof host.step};
        const a = await host.step({storage:{op:"get",key:"x"}});
        const b = await host.step({storage:{op:"get",key:a.storage.value}});
        return {result:JSON.parse(input).input+b.storage.value};
      }
    "#,
        true,
    );
    for (input, expected) in [
        (
            json!({"input":"问"}),
            json!({"storage":{"op":"get","key":"x"}}),
        ),
        (
            json!({"storage":{"value":"y"}}),
            json!({"storage":{"op":"get","key":"y"}}),
        ),
        (json!({"storage":{"value":"候"}}), json!({"result":"问候"})),
    ] {
        let wire = guest.invoke(1, &input.to_string(), true, || false).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&wire).unwrap(), expected);
    }
    let event = guest.call(2, "流式事件", || false).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&event).unwrap(),
        json!({"event":"流式事件","calls":2,"step":"undefined"})
    );
    assert!(guest.call(1, "{}", || false).is_err());
}

#[test]
fn no_parallel_or_detached_steps_and_no_unresolvable_wait() {
    for body in [
        "await new Promise(()=>{})",
        "host.step({storage:{op:'get',key:'x'}}); return {result:'ok'}",
        "await Promise.all([host.step({http:{route:'a'}}),host.step({http:{route:'b'}})])",
        "await host.step({call:{id:'a',input:{},resume:null}})",
        "await host.step({tool:{name:'job_list',arguments:{},resume:{}}})",
        "await host.step({result:'ok'})",
    ] {
        let mut guest = load(
            &format!("export async function run(op,input,host){{{body}}}"),
            true,
        );
        assert!(guest.invoke(1, "{}", true, || false).is_err(), "{body}");
    }
}

#[test]
fn program_reuses_no_heap_or_state_between_requests_or_workers() {
    let source = b"let n=0;export function run(op,input){return [++n,input]}";
    let program = Arc::new(
        Program::compile(Package {
            manifest: manifest(),
            wasm: source.to_vec(),
            digest: digest(source),
        })
        .unwrap(),
    );
    let workers: Vec<_> = ["甲", "乙"]
        .into_iter()
        .map(|name| {
            let mut guest = program.instantiate(&[], || false).unwrap();
            std::thread::spawn(move || {
                for i in 1..=2 {
                    assert_eq!(
                        guest.call(1, name, || false).unwrap(),
                        json!([i, name]).to_string()
                    );
                }
                assert!((1..=JS_MAX_HEAP_BYTES).contains(&guest.memory_bytes()));
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
}

#[test]
fn preview_honors_cancellation_and_cached_guests_drop_every_ticket() {
    let code = b"export function run(op,input){return input}";
    let m = manifest();
    assert!(matches!(
        validate_with_cancel(code, &m, || true),
        Err(PluginError::Cancelled)
    ));
    let ticket = Arc::new(AtomicUsize::new(0));
    let probe = || {
        let signal = ticket.clone();
        move || signal.load(Ordering::Relaxed) != 0
    };
    let mut guest = Guest::load(code, &m, &[], probe()).unwrap();
    assert_eq!(Arc::strong_count(&ticket), 1);
    assert_eq!(guest.call(1, "first", probe()).unwrap(), "first");
    assert_eq!(Arc::strong_count(&ticket), 1);
    ticket.store(1, Ordering::Relaxed);
    assert_eq!(guest.call(1, "next", || false).unwrap(), "next");
}

#[test]
fn limits_apply_to_utf8_input_output_and_heap() {
    let mut m = manifest();
    m.buffer_bytes = 4;
    let mut guest = Guest::load(
        b"export function run(op,input){return input+'x'}",
        &m,
        &[],
        || false,
    )
    .unwrap();
    assert_eq!(guest.call(1, "中", || false).unwrap(), "中x");
    for input in ["中a", "中文"] {
        assert!(matches!(
            guest.call(1, input, || false),
            Err(PluginError::Limit(_))
        ));
    }
    for body in [
        "return new ArrayBuffer(64*1024*1024)",
        "return '\\ud800'",
        "return run()",
    ] {
        let mut guest = load(&format!("export function run(){{{body}}}"), false);
        assert!(guest.call(1, "", || false).is_err());
    }
}

#[test]
fn cancellation_interrupts_initialization_sync_code_and_microtasks() {
    for code in [
        "while(true){} export function run(){}",
        "export function run(){for(;;){}}",
        "export async function run(){while(true)await Promise.resolve()}",
        "export function run(){const again=()=>queueMicrotask(again);again();return null}",
    ] {
        let count = Arc::new(AtomicUsize::new(0));
        let cancel = move || count.fetch_add(1, Ordering::Relaxed) > 20;
        let result = Guest::load(code.as_bytes(), &manifest(), &[], cancel.clone())
            .and_then(|mut guest| guest.call(1, "", cancel));
        assert!(
            matches!(result, Err(PluginError::Cancelled)),
            "{code} {result:?}"
        );
    }
}
