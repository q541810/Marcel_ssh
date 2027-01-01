use super::*;
use crate::plugins::package::{Services, HOST_INFO};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

fn manifest() -> Manifest {
    let mut m = super::tests::manifest();
    m.runtime = RUNTIME_JS.into();
    m.api = "^2.9".into();
    m.runtime_features = vec!["js.compat".into()];
    m.buffer_bytes = 4096;
    m
}

fn sources(files: &[(&str, &str)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for &(path, code) in files {
        for part in [path, code] {
            bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
            bytes.extend_from_slice(part.as_bytes());
        }
    }
    bytes
}

#[test]
fn aliases_resolve_to_one_module_and_dynamic_import_cannot_reopen_the_table() {
    let bytes = sources(&[
        (
            "plugin.js",
            r#"
            import {increment} from './src/deep/a.mjs';
            import {count} from './shared/count.js';
            import {TextEncoder} from 'node:util';
            export async function run(op,input) {
              increment();
              try { await import(input); return "unexpected"; } catch {}
              return [count(),typeof TextEncoder];
            }
            "#,
        ),
        (
            "src/deep/a.mjs",
            "export {increment} from '../../shared/./count.js'",
        ),
        (
            "shared/count.js",
            "let n=0; export const count=()=>n, increment=()=>++n",
        ),
        ("src/not-used.js", "throw new Error('unreachable')"),
    ]);
    let m = manifest();
    validate(&bytes, &m).unwrap();
    let mut guest = Guest::load(&bytes, &m, &[], || false).unwrap();
    for (i, dynamic) in ["./shared/count.js", "./src/not-used.js", "node:util"]
        .iter()
        .enumerate()
    {
        let result = guest.call(1, dynamic, || false).unwrap();
        assert_eq!(result, json!([i + 1, "function"]).to_string());
    }
}

#[test]
fn missing_escaped_absolute_and_external_paths_never_resolve() {
    let m = manifest();
    for path in [
        "../../file.js",
        ".././../file.js",
        "../%2e/../file.js",
        "../secret:host/../file.js",
        "/file.js",
        "file.js",
        "../FILE.js",
        "file:///private",
        "https://example.invalid/file.js",
        "../missing.mjs",
        "..//file.js",
        "./.hidden/../../file.js",
        r"..\\file.js",
        "../node:buffer",
        "../marcel",
        "node:module",
        "node:process",
    ] {
        let side = format!("import {path:?}; export function run(){{}}");
        let bytes = sources(&[
            ("plugin.js", "export {run} from './lib/main.mjs'"),
            ("lib/main.mjs", &side),
            ("file.js", "export const x=42"),
        ]);
        let error = validate(&bytes, &m).unwrap_err().to_string();
        assert!(!error.contains(path), "{path}");
        assert!(Guest::load(&bytes, &m, &[], || false).is_err(), "{path}");
    }
}

#[test]
fn aliases_do_not_bypass_cycle_checks_or_unlock_legacy_imports() {
    let bytes = sources(&[
        ("plugin.js", "export {run} from './a/b.mjs'"),
        (
            "a/b.mjs",
            "import '../a/../plugin.js'; export function run(){}",
        ),
    ]);
    assert!(validate(&bytes, &manifest()).is_err());
    let mut legacy = manifest();
    legacy.runtime_features.clear();
    let nested = sources(&[
        ("plugin.js", "export {run} from './lib/main.js'"),
        ("lib/main.js", "export function run(){}"),
    ]);
    validate(&nested, &manifest()).unwrap();
    assert!(validate(&nested, &legacy).is_err());
    let builtin = b"import {Buffer} from 'node:buffer'; export function run(){}";
    assert!(matches!(
        validate(builtin, &legacy),
        Err(PluginError::Incompatible(_))
    ));
    assert!(Guest::load(builtin, &legacy, &[], || false).is_err());
}

#[test]
fn preview_never_evaluates_compat_dependencies_and_activation_checks_named_exports() {
    let m = manifest();
    let bytes = sources(&[
        (
            "plugin.js",
            "import './lib/start.mjs'; export function run(){}",
        ),
        (
            "lib/start.mjs",
            "import 'node:url'; throw new Error('private text')",
        ),
    ]);
    validate(&bytes, &m).unwrap();
    let error = Guest::load(&bytes, &m, &[], || false)
        .err()
        .unwrap()
        .to_string();
    assert!(!error.contains("private"));
    let missing = b"import {readFileSync} from 'node:fs'; export function run(){}";
    let error = Guest::load(missing, &m, &[], || false)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("导出"));
    assert!(!error.contains("readFileSync"));
}

#[test]
fn compat_builtins_share_the_guest_api_without_node_or_native_access() {
    let code = br#"
        import buffer, {Buffer} from 'node:buffer';
        import {TextEncoder, TextDecoder} from 'node:util';
        import {URL, URLSearchParams} from 'node:url';
        import {ReadableStream} from 'node:stream/web';
        export function run(op, input) {
          return [Buffer===buffer.Buffer,
            Buffer===globalThis.Buffer, TextEncoder===globalThis.TextEncoder,
            TextDecoder===globalThis.TextDecoder, URL===globalThis.URL,
            URLSearchParams===globalThis.URLSearchParams,
            typeof ReadableStream, typeof process, typeof require, typeof __TAURI__];
        }
    "#;
    let m = manifest();
    validate(code, &m).unwrap();
    let mut guest = Guest::load(code, &m, &[], || false).unwrap();
    let result = guest.call(1, "", || false).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap(),
        json!([
            true,
            true,
            true,
            true,
            true,
            true,
            "function",
            "undefined",
            "undefined",
            "undefined"
        ])
    );
}

#[test]
fn offline_guest_cannot_use_required_info_or_workflow_even_if_called_as_a_service() {
    let mut m = manifest();
    m.permissions.required.push(HOST_INFO.into());
    m.services = Some(Services::default());
    let source = b"export function run(op,input,h){return [h.info,typeof h.step]}";
    assert!(Guest::load(source, &m, &[], || false).is_err());
    let mut guest = Guest::load_offline(source, &m, || false).unwrap();
    for workflow in [false, true] {
        let result = guest.invoke(1, "", workflow, || false).unwrap();
        assert_eq!(result, json!([null, "undefined"]).to_string());
    }
    assert!(matches!(
        Guest::load_offline(source, &m, || true),
        Err(PluginError::Cancelled)
    ));

    let mut wasm = super::tests::manifest();
    wasm.permissions.required.push(HOST_INFO.into());
    let code = wat::parse_str(
        r#"(module
        (import "marcel_v1" "host_info" (func $info (param i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "buf") (result i32) i32.const 0)
        (func (export "run") (param i32 i32) (result i32)
            i32.const 0 i32.const 128 call $info
            i32.const -1 i32.ne if unreachable end
            i32.const 0))"#,
    )
    .unwrap();
    let mut guest = Guest::load_offline(&code, &wasm, || false).unwrap();
    assert_eq!(guest.call(1, "", || false).unwrap(), "");
}

#[test]
fn native_compat_callbacks_do_not_retain_cancellation_tickets() {
    let m = manifest();
    let source = b"export function run(){return typeof URL}";
    let signal = Arc::new(AtomicBool::new(false));
    let probe = || {
        let signal = signal.clone();
        move || signal.load(std::sync::atomic::Ordering::Relaxed)
    };
    let mut guest = Guest::load(source, &m, &[], probe()).unwrap();
    assert_eq!(Arc::strong_count(&signal), 1);
    assert_eq!(guest.call(1, "", probe()).unwrap(), "function");
    assert_eq!(Arc::strong_count(&signal), 1);
    signal.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(guest.call(1, "", || false).unwrap(), "function");
}
