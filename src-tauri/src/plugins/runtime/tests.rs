use super::*;
use crate::plugins::package::HOST_INFO;
use serde_json::json;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

pub(super) fn manifest() -> Manifest {
    serde_json::from_value(json!({
        "formatVersion": 1,
        "id": "sample.abi",
        "name": "插件接口测试",
        "version": "1.0.0",
        "api": "^2",
        "runtime": "wasm32-wasip1",
        "platforms": [std::env::consts::OS],
        "bufferBytes": 128,
        "permissions": {"required": [], "optional": []},
        "actions": [{"id":"echo","name":"回显","op":1}],
        "moduleSha256":"0".repeat(64)
    }))
    .unwrap()
}

fn wasm(imports: &str, body: &str) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module {imports}
            (memory (export "memory") 1)
            (func (export "buf") (result i32) i32.const 0)
            (func (export "run") (param i32 i32) (result i32) {body})
        )"#
    ))
    .unwrap()
}

fn guest(body: &str) -> Guest {
    Guest::load(&wasm("", body), &manifest(), &[], || false).unwrap()
}

#[test]
fn can_move_to_a_worker_and_round_trip_text_across_memory_growth() {
    fn send<T: Send>() {}
    send::<Guest>();
    let mut g = guest("i32.const 1 memory.grow drop local.get 1");
    for input in ["正常🚀\0换行\n", "ERR:这也是正常文本", "", &"a".repeat(128)] {
        assert_eq!(g.call(1, input, || false).unwrap(), input);
    }
    assert_eq!(g.memory_bytes(), 5 * 65536);
    assert!(matches!(
        g.call(1, &"中".repeat(43), || false),
        Err(PluginError::Limit(_))
    ));
}

#[test]
fn does_not_leave_the_previous_exchange_in_the_buffer() {
    let mut g = guest("i32.const 6");
    assert_eq!(g.call(1, "abcd123456", || false).unwrap(), "abcd12");
    assert_eq!(g.call(1, "e", || false).unwrap(), "e\0\0\0\0\0");
}

#[test]
fn malformed_memory_abi_and_unsupported_imports_are_rejected_before_execution() {
    let m = manifest();
    for wat in [
        r#"(module)"#,
        r#"(module (func $init) (start $init))"#,
        r#"(module (memory 1) (memory 1))"#,
        r#"(module (memory (export "memory") 1)
            (func (export "buf") (result i64) i64.const 0)
            (func (export "run") (param i32 i32) (result i32) i32.const 0))"#,
        r#"(module (memory (export "memory") 1)
            (func (export "buf") (result i32) i32.const 0)
            (func (export "run") (param i32) (result i32) i32.const 0))"#,
        r#"(module (memory (export "memory") 1)
            (func (export "_initialize") (param i32))
            (func (export "buf") (result i32) i32.const 0)
            (func (export "run") (param i32 i32) (result i32) i32.const 0))"#,
    ] {
        assert!(validate(&wat::parse_str(wat).unwrap(), &m).is_err());
    }
    for import in [
        r#"(import "wasi_snapshot_preview1" "path_open" (func))"#,
        r#"(import "wasi_snapshot_preview1" "sock_send" (func))"#,
        r#"(import "wasi_snapshot_preview1" "random_get" (global i32))"#,
        r#"(import "wasi_snapshot_preview1" "environ_get" (func (param i64 i32) (result i32)))"#,
        r#"(import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
           (import "wasi_snapshot_preview1" "fd_write" (func (param i32) (result i32)))"#,
        r#"(import "other" "host_info" (func (param i32 i32) (result i32)))"#,
    ] {
        assert!(
            validate(&wasm(import, "i32.const 0"), &m).is_err(),
            "{import}"
        );
    }
    assert!(validate(b"\0asm\x01\x00", &m).is_err());
    assert!(validate(&wasm("(func $init) (start $init)", "i32.const 0"), &m).is_err());
    let forwarded = wat::parse_str(
        r#"(module
        (import "wasi_snapshot_preview1" "args_get" (func $args (param i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "buf") (result i32) i32.const 0)
        (export "run" (func $args)))"#,
    )
    .unwrap();
    assert!(matches!(
        validate(&forwarded, &m),
        Err(PluginError::Invalid(_))
    ));
}

#[test]
fn host_information_needs_a_declaration_and_a_device_grant() {
    let import = r#"(import "marcel_v1" "host_info" (func $info (param i32 i32) (result i32)))"#;
    let code = wasm(
        import,
        r#"
        i32.const 0 local.get 0 call $info local.tee 1
        i32.const 0 i32.lt_s
        if
            i32.const 0 i32.const 45 i32.store8
            i32.const 1 i32.const 48 local.get 1 i32.sub i32.store8
            i32.const 2 return
        end local.get 1"#,
    );
    let mut m = manifest();
    assert!(matches!(validate(&code, &m), Err(PluginError::Denied(_))));
    let grants = [HOST_INFO.to_owned()];
    m.permissions.optional = grants.to_vec();
    validate(&code, &m).unwrap();
    let mut denied = Guest::load(&code, &m, &[], || false).unwrap();
    let mut granted = Guest::load(&code, &m, &grants, || false).unwrap();
    assert_eq!(denied.call(128, "", || false).unwrap(), "-1");
    assert_eq!(granted.call(1, "", || false).unwrap(), "-2");
    let info = granted.call(128, "", || false).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&info).unwrap(),
        json!({
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "app": env!("CARGO_PKG_VERSION"),
            "api": crate::plugins::package::API_VERSION,
        })
    );
    assert_eq!(denied.call(128, "", || false).unwrap(), "-1");

    m.permissions.required = std::mem::take(&mut m.permissions.optional);
    validate(&code, &m).unwrap();
    assert!(matches!(
        Guest::load(&code, &m, &[], || false),
        Err(PluginError::Denied(_))
    ));
}

#[test]
fn wasi_keeps_environment_empty_and_rejects_overflowing_access() {
    let imports = r#"
        (import "wasi_snapshot_preview1" "args_sizes_get" (func $args (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "environ_sizes_get" (func $env (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "random_get" (func $random (param i32 i32) (result i32)))
        (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
    "#;
    let load = |body: &str| Guest::load(&wasm(imports, body), &manifest(), &[], || false).unwrap();
    let mut g = load("i32.const 0 i32.const 4 call $args drop i32.const 8 i32.const 12 call $env drop i32.const 16");
    assert_eq!(
        g.call(1, "1234567890abcdef", || false).unwrap(),
        "\0".repeat(16)
    );
    for body in [
        "i32.const -1 i32.const 4 call $env",
        "i32.const -1 i32.const 32 call $random",
        "i32.const 2 i32.const -1 i32.const 1 i32.const 0 call $write",
        "i32.const 2 i32.const 0 i32.const 1 i32.const 0 call $write",
        "i32.const 0 call $exit i32.const 0",
    ] {
        assert!(load(body).call(1, "12345678", || false).is_err());
    }
}

#[test]
fn validates_without_running_and_checks_pointer_after_initialization() {
    for ptr in ["unreachable", "i32.const -1", "i32.const 65535"] {
        let code = wat::parse_str(format!(
            r#"(module (memory (export "memory") 1)
            (func (export "buf") (result i32) {ptr})
            (func (export "run") (param i32 i32) (result i32) i32.const 0))"#
        ))
        .unwrap();
        validate(&code, &manifest()).unwrap();
        assert!(Guest::load(&code, &manifest(), &[], || false).is_err());
    }
}

#[test]
fn broken_guests_do_not_poison_another_instance() {
    let mut good = guest("local.get 1");
    for body in [
        "unreachable",
        "i32.const -1",
        "i32.const 129",
        "i32.const 0 i32.const 255 i32.store8 i32.const 1",
        "i32.const 65536 i32.load",
    ] {
        assert!(guest(body).call(1, "本地", || false).is_err());
        assert_eq!(good.call(1, "继续", || false).unwrap(), "继续");
    }
}

#[test]
fn recursive_guest_stops_at_the_interpreter_stack_limit() {
    let module = wasm("(func $f call $f)", "call $f i32.const 0");
    let mut g = Guest::load(&module, &manifest(), &[], || false).unwrap();
    assert!(matches!(
        g.call(1, "", || false),
        Err(PluginError::Limit(_))
    ));
}

#[test]
fn bounds_compiler_allocations_before_translating_function_bodies() {
    for body in [
        format!("(local {}) i32.const 0", "i32 ".repeat(8193)),
        format!(
            "{} {} i32.const 0",
            "block ".repeat(2049),
            "end ".repeat(2049)
        ),
    ] {
        let bytes = wasm("", &body);
        assert!(matches!(
            validate(&bytes, &manifest()),
            Err(PluginError::Limit(_))
        ));
    }
}

#[test]
fn a_large_growth_can_resume_when_one_slice_runs_out_of_fuel() {
    // 增长 511 页需 523264 燃料，超过单段但在 32 MiB 内。
    let mut g = guest("i32.const 511 memory.grow drop local.get 1");
    assert_eq!(g.call(1, "通过", || false).unwrap(), "通过");
    assert_eq!(g.memory_bytes(), 32 * 1024 * 1024);
}

#[test]
fn messages_suppress_untrusted_import_names_and_guest_text() {
    let code = wasm(r#"(import "私有名称" "机密" (func))"#, "i32.const 0");
    let err = validate(&code, &manifest()).unwrap_err();
    assert!(!format!("{err:?}").contains("机密"));
    let err = guest("unreachable")
        .call(1, "敏感正文", || false)
        .unwrap_err();
    assert!(!format!("{err:?}").contains("敏感正文"));
}

#[test]
fn caps_declared_and_growing_memory_and_function_tables() {
    for module in ["(module (memory 513))", "(module (table 65537 funcref))"] {
        assert!(matches!(
            validate(&wat::parse_str(module).unwrap(), &manifest()),
            Err(PluginError::Limit(_))
        ));
    }
    for (declaration, body) in [
        ("", "i32.const 512 memory.grow drop i32.const 0"),
        (
            "(table 1 funcref)",
            "ref.null func i32.const 65536 table.grow drop i32.const 0",
        ),
    ] {
        let mut g = Guest::load(&wasm(declaration, body), &manifest(), &[], || false).unwrap();
        assert!(matches!(
            g.call(1, "", || false),
            Err(PluginError::Limit(_))
        ));
    }
}

#[test]
fn every_guest_entry_is_interruptible_even_when_it_never_returns() {
    for entry in ["_initialize", "buf", "run"] {
        let code = |f: &str| if entry == f { "(loop br 0)" } else { "" };
        let module = wat::parse_str(format!(
            r#"(module
            (memory (export "memory") 1)
            (func (export "_initialize") {})
            (func (export "buf") (result i32) {} i32.const 0)
            (func (export "run") (param i32 i32) (result i32) {} i32.const 0)
        )"#,
            code("_initialize"),
            code("buf"),
            code("run")
        ))
        .unwrap();
        let checks = Arc::new(AtomicUsize::new(0));
        let cancel = move || checks.fetch_add(1, Ordering::Relaxed) >= 10;
        let result = Guest::load(&module, &manifest(), &[], cancel.clone())
            .and_then(|mut g| g.call(1, "", cancel));
        assert!(
            matches!(result, Err(PluginError::Cancelled)),
            "{entry} {result:?}"
        );
    }
}

#[test]
fn time_limit_stops_a_guest_even_without_manual_cancellation() {
    let Guest(Instance::Wasm(mut g)) = guest("(loop br 0) i32.const 0") else {
        unreachable!()
    };
    let deadline = Instant::now() + Duration::from_millis(10);
    assert!(matches!(
        execute(&mut g.store, g.run, (1, 0), &|| false, deadline),
        Err(PluginError::Limit(_))
    ));
}
