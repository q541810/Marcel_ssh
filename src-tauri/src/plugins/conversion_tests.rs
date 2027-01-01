use super::*;
use crate::plugins::{
    runtime,
    tests::{archive_with, bundle_with},
    workflow::tests::script,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

fn configure(value: &mut Value, archive: bool) {
    value["api"] = json!("^2.9");
    value["permissions"] = json!({"required":["importer:demo","host.info"],"optional":[]});
    value["services"] = json!({"importers":[{
        "id":"demo","name":"演示格式","extensions":[if archive { "zip" } else { "demo" }],
        "op":7,"archive":archive
    }]});
}

fn javascript(archive: bool, body: &str) -> Package {
    let code = format!(
        r#"let runs = 0;
        export function run(op, raw, host) {{
            const {{format,files}} = JSON.parse(raw);
            if (++runs !== 1 || op !== 7 || format !== "demo" ||
               host.info !== null || 'step' in host ||
               Object.keys(JSON.parse(raw)).sort().join(',') !== "files,format") throw null;
            {body}
        }}"#
    );
    let mut manifest = json!({
        "formatVersion":1,"id":"test.adapter","name":"转换器","version":"1.0.0",
        "platforms":[std::env::consts::OS],"runtime":"javascript","bufferBytes":4096,
        "moduleSha256":package::digest(code.as_bytes())
    });
    configure(&mut manifest, archive);
    package::parse(&archive_with(manifest, code.into_bytes())).unwrap()
}

fn importer(adapter: &Package) -> &Importer {
    &adapter.manifest.services.as_ref().unwrap().importers[0]
}

fn run(adapter: &Package, bytes: &[u8]) -> Result<Vec<u8>> {
    convert(adapter, importer(adapter), bytes, || false)
}

fn page() -> Value {
    json!({
        "formatVersion":1,"id":"demo.page","name":"离线页面","version":"2.0.1",
        "platforms":[std::env::consts::OS],"runtime":"ui","api":"^2.9",
        "permissions":{"required":["ui:overview"],"optional":[]},
        "ui":[{"id":"overview","slot":"app.workspace","label":"概览",
            "view":{"kind":"text","text":"界面"}}]
    })
}

fn executable(runtime: &str) -> Value {
    json!({
        "formatVersion":1,"id":"demo.module","name":"模块","version":"1.0.1",
        "platforms":[std::env::consts::OS],"runtime":runtime,"api":"^2.9",
        "actions":[{"name":"试用","id":"start","op":1}],
        "permissions":{"required":[],"optional":[]},"bufferBytes":4096
    })
}

fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for &(name, data) in entries {
        if name.ends_with('/') {
            archive.add_directory(name, options).unwrap();
        } else {
            archive.start_file(name, options).unwrap();
            archive.write_all(data).unwrap();
        }
    }
    archive.finish().unwrap().into_inner()
}

#[test]
fn single_file_converter_is_offline_and_reproducible_with_independent_permissions() {
    let adapter = javascript(false, "return {manifest: JSON.parse(files.source.text)}");
    let bytes = serde_json::to_vec(&page()).unwrap();
    let first = run(&adapter, &bytes).unwrap();
    assert_eq!(first, run(&adapter, &bytes).unwrap());
    let mut zip = zip::ZipArchive::new(Cursor::new(&first)).unwrap();
    assert_eq!(
        zip.by_index(0).unwrap().last_modified(),
        Some(DateTime::default())
    );
    let child = package::parse(&first).unwrap();
    assert!(child.manifest.is_ui_only());
    assert_ne!(child.manifest.id, "demo.page");
    assert_ne!(child.manifest.id, adapter.manifest.id);
    let manifest = serde_json::to_value(&child.manifest).unwrap();
    assert_eq!(manifest["imported"]["adapterId"], "test.adapter");
    assert_eq!(manifest["imported"]["sourceId"], "demo.page");
    assert_eq!(
        manifest["imported"]["sourceDigest"],
        package::digest(&bytes)
    );
    assert_eq!(child.manifest.permissions.required, ["ui:overview"]);
    child
        .manifest
        .check_grants(&["ui:overview".into()])
        .unwrap();
    assert!(child.manifest.check_grants(&["host.info".into()]).is_err());
}

#[test]
fn wasm_converter_starts_fresh_and_binds_even_unused_source_bytes() {
    let output = json!({"manifest":page()}).to_string();
    let script = script(&[
        output.as_str(),
        r#"{"storage":{"op":"get","key":"hidden"}}"#,
    ]);
    let adapter = package::parse(&bundle_with("test.wasm", "1.0.0", &script, |value| {
        configure(value, false);
    }))
    .unwrap();
    let first = run(&adapter, b"abc").unwrap();
    assert_eq!(first, run(&adapter, b"abc").unwrap());
    let second = run(&adapter, b"def").unwrap();
    assert_ne!(first, second);
    assert_eq!(
        package::parse(&first).unwrap().manifest.id,
        package::parse(&second).unwrap().manifest.id
    );
}

#[test]
fn reference_copies_large_binary_module_without_round_tripping_through_guest() {
    let adapter = javascript(
        false,
        &format!(
            r#"
        if (files.source.size <= 4096 || "text" in files.source || "base64" in files.source) throw null;
        return {{manifest:{},files:{{"plugin.wasm":{{source:"source"}}}}}};
    "#,
            executable(package::RUNTIME_WASM)
        ),
    );
    let code = wat::parse_str(format!(
        r#"
        (module
            (memory (export "memory") 1)
            (func (export "buf") (result i32) i32.const 0)
            (func (export "run") (param i32 i32) (result i32) local.get 1)
            (data (i32.const 8192) "{}"))
    "#,
        "x".repeat(20_000)
    ))
    .unwrap();
    let child = package::parse(&run(&adapter, &code).unwrap()).unwrap();
    assert_eq!(child.wasm, code);
    assert_eq!(child.manifest.module_sha256, package::digest(&code));
    runtime::validate(&child.wasm, &child.manifest).unwrap();
}

#[test]
fn zip_input_maps_nested_sources_and_never_runs_the_child_during_preview() {
    let adapter = javascript(
        true,
        r#"
        const manifest = JSON.parse(files["package/info.json"].text);
        if ("package/" in files || files["package/data"].base64 !== "AP8=") throw null;
        return {manifest, files:{
            "lib/child.mjs":{source:"package/code.mjs"},
            "plugin.js":{text:"export {run} from './lib/child.mjs'"},
        }};
    "#,
    );
    let mut manifest = executable(package::RUNTIME_JS);
    manifest["runtimeFeatures"] = json!(["js.compat"]);
    let bytes = zip(&[
        ("package/", b""),
        ("package/data", &[0, 255]),
        ("package/info.json", &serde_json::to_vec(&manifest).unwrap()),
        ("package/code.mjs", b"throw 1; export function run(){}"),
    ]);
    let first = run(&adapter, &bytes).unwrap();
    assert_eq!(first, run(&adapter, &bytes).unwrap());
    let child = package::parse(&first).unwrap();
    let modules = package::js_sources(&child.wasm, true).unwrap();
    assert_eq!(modules.len(), 2);
    assert_eq!(
        modules["lib/child.mjs"],
        b"throw 1; export function run(){}"
    );
    runtime::validate(&child.wasm, &child.manifest).unwrap();
    assert!(Guest::load(&child.wasm, &child.manifest, &[], || false).is_err());
}

#[test]
fn text_and_base64_budget_includes_utf8_json_escapes_and_metadata() {
    for bytes in ["中文😀\r\n\t\u{1}\"".as_bytes(), &[0u8, 1, 2, 3, 255]] {
        let files = sources(bytes, false, &|| false).unwrap();
        let all = input("demo", &files, 4096, &|| false).unwrap();
        assert_eq!(input("demo", &files, all.len(), &|| false).unwrap(), all);
        let meta = input("demo", &files, all.len() - 1, &|| false).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&meta).unwrap(),
            json!({
                "format":"demo","files":{"source":{"size":bytes.len()}}
            })
        );
        assert!(matches!(
            input("demo", &files, meta.len() - 1, &|| false),
            Err(PluginError::Limit(_))
        ));
    }
    let files = sources(&[0, 255], false, &|| false).unwrap();
    let modules = decode(
        r#"{"manifest":{},"files":{"test":{"base64":"AP8="},"other":{"text":"原文"}}}"#,
        files,
        &|| false,
    )
    .unwrap()
    .1;
    assert_eq!(modules["test"], [0, 255]);
    assert_eq!(modules["other"], "原文".as_bytes());
}

#[test]
fn zip_reuses_the_first_source_allocation_and_only_copies_repeated_references() {
    let bytes = zip(&[("file", b"demo")]);
    let files = sources(&bytes, true, &|| false).unwrap();
    let original = files["file"].as_ptr();
    let (_, modules) = decode(
        r#"{"manifest":{},"files":{"a":{"source":"file"},"b":{"source":"file"}}}"#,
        files,
        &|| false,
    )
    .unwrap();
    assert_eq!(original, modules["a"].as_ptr());
    assert_ne!(original, modules["b"].as_ptr());
    assert_eq!(modules["a"], modules["b"]);
}

#[test]
fn zip_rejects_ambiguous_and_non_portable_paths_and_links() {
    for name in [
        "../a", "/a", "d//a", "d/./a", "d/../a", "C:/a", "d\\a", "a\nb",
    ] {
        assert!(
            sources(&zip(&[(name, b"x")]), true, &|| false).is_err(),
            "{name:?}"
        );
    }
    for archive in [
        zip(&[("a", b"hi"), ("a/sub", b"data")]),
        zip(&[("a/", b""), ("a", b"hi")]),
        zip(&[("empty/", b"")]),
    ] {
        assert!(sources(&archive, true, &|| false).is_err());
    }
    let mut link = ZipWriter::new(Cursor::new(Vec::new()));
    link.add_symlink("module", "../path", SimpleFileOptions::default())
        .unwrap();
    assert!(sources(&link.finish().unwrap().into_inner(), true, &|| false).is_err());
    let mut divergent = zip(&[("code", b"x")]);
    divergent[30] = b'y';
    assert!(sources(&divergent, true, &|| false).is_err());
    let mut duplicate = zip(&[("item1", b"x"), ("item2", b"y")]);
    for _ in 0..2 {
        let pos = duplicate
            .windows(5)
            .position(|name| name == b"item2")
            .unwrap();
        duplicate[pos + 4] = b'1';
    }
    assert!(sources(&duplicate, true, &|| false).is_err());
}

#[test]
fn rejects_zip_crc_wrong_lengths_and_entries_over_the_budget() {
    let archive = zip(&[("data", b"abcd")]);
    let mut corrupted = archive.clone();
    corrupted[34] ^= 1;
    assert!(sources(&corrupted, true, &|| false).is_err());
    for size in [0, 1, 5, (MAX_PACKAGE_BYTES + 1) as u32] {
        let mut bad = archive.clone();
        let central = bad.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        bad[22..26].copy_from_slice(&size.to_le_bytes());
        bad[central + 24..central + 28].copy_from_slice(&size.to_le_bytes());
        assert!(sources(&bad, true, &|| false).is_err());
    }
    let large = vec![0u8; MAX_PACKAGE_BYTES + 1];
    assert!(matches!(
        sources(&large, false, &|| false),
        Err(PluginError::Limit(_))
    ));
    let files = sources(&large[..MAX_PACKAGE_BYTES / 2 + 1], false, &|| false).unwrap();
    assert!(matches!(
        decode(
            r#"{"manifest":{},"files":{"a":{"source":"source"},"b":{"source":"source"}}}"#,
            files,
            &|| false,
        ),
        Err(PluginError::Limit(_))
    ));
}

#[test]
fn only_structured_non_ambiguous_output_is_accepted() {
    let files = sources(b"sample", false, &|| false).unwrap();
    for response in [
        r#"{"manifest":{},"storage":{"op":"get","key":"private"}}"#,
        r#"{"manifest":{},"http":{"route":"private"}}"#,
        r#"{"manifest":{},"grants":["host.info"]}"#,
        r#"{"manifest":{"imported":null}}"#,
        r#"{"manifest":{"moduleSha256":"spoof"}}"#,
        r#"{"manifest":{"id":"a","id":"b"}}"#,
        r#"{"manifest":{},"files":{"a":{"text":""},"a":{"text":"x"}}}"#,
        r#"{"manifest":{}} {}"#,
        r#"{"manifest":[]}"#,
        r#"{"manifest":{},"files":null}"#,
        r#"{"manifest":{},"files":{"manifest.json":{"text":"x"}}}"#,
        r#"{"manifest":{},"files":{"../evil.js":{"text":"x"}}}"#,
        r#"{"manifest":{},"files":{"x":{"text":"x","source":"source"}}}"#,
        r#"{"manifest":{},"files":{"x":{"base64":"!!!"}}}"#,
        r#"{"manifest":{},"files":{"x":{"source":"private"}}}"#,
    ] {
        let error = decode(response, files.clone(), &|| false).unwrap_err();
        assert!(!error.to_string().contains("private"));
    }
    let adapter = javascript(false, r#"return {storage:{op:"get",key:"private"}}"#);
    assert!(matches!(
        run(&adapter, b"input"),
        Err(PluginError::Invalid(_))
    ));
    let adapter = javascript(false, r#"return host.step({http:{route:"private"}})"#);
    assert!(matches!(
        run(&adapter, b"input"),
        Err(PluginError::Runtime(_))
    ));
}

#[test]
fn generated_package_cannot_hide_extra_files_or_skip_normal_manifest_checks() {
    let adapter = javascript(false, "return JSON.parse(files.source.text)");
    let mut oversized = page();
    oversized["description"] = json!("x".repeat(MAX_MANIFEST_BYTES));
    assert!(matches!(
        pack(oversized, Modules::new(), &|| false),
        Err(PluginError::Limit(_))
    ));
    for output in [
        json!({"manifest":page(),"files":{"plugin.js":{"text":"extra"}}}),
        json!({"manifest":executable(package::RUNTIME_JS),"files":{"main.js":{"text":"wrong"}}}),
        json!({"manifest":executable(package::RUNTIME_WASM),
            "files":{"plugin.wasm":{"text":"a"},"extra":{"text":"b"}}}),
    ] {
        assert!(run(&adapter, &serde_json::to_vec(&output).unwrap()).is_err());
    }
    let mut other = page();
    other["platforms"] = json!([if cfg!(target_os = "android") {
        "windows"
    } else {
        "android"
    }]);
    let output = json!({"manifest":other});
    let result =
        run(&adapter, &serde_json::to_vec(&output).unwrap()).and_then(|b| package::parse(&b));
    assert!(matches!(result, Err(PluginError::Incompatible(_))));
}

#[test]
fn cancellation_before_conversion_inside_guest_and_while_packing_is_observed() {
    let adapter = javascript(false, "while(true){}");
    let archive = zip(&[("a", b"1"), ("b", b"2")]);
    let calls = AtomicUsize::new(0);
    let result = sources(&archive, true, &|| {
        calls.fetch_add(1, Ordering::Relaxed) > 0
    });
    assert!(matches!(result, Err(PluginError::Cancelled)));
    let spec = importer(&adapter);
    let mut wrong = spec.clone();
    wrong.op += 1;
    assert!(matches!(
        convert(&adapter, &wrong, b"x", || false),
        Err(PluginError::Conflict)
    ));
    assert!(matches!(
        convert(&adapter, spec, b"x", || true),
        Err(PluginError::Cancelled)
    ));
    let calls = AtomicUsize::new(0);
    let result = convert(&adapter, spec, b"x", move || {
        calls.fetch_add(1, Ordering::Relaxed) > 100
    });
    assert!(matches!(result, Err(PluginError::Cancelled)));
    let calls = AtomicUsize::new(0);
    let result = pack(page(), BTreeMap::new(), &|| {
        calls.fetch_add(1, Ordering::Relaxed) > 0
    });
    assert!(matches!(result, Err(PluginError::Cancelled)));
}
