use std::io::Cursor;

use serde_json::{json, Value};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use super::tests::{archive, manifest, zip};
use super::*;

fn page() -> Value {
    json!({
        "formatVersion":1, "id":"demo.page", "version":"1.0.0", "name":"离线页",
        "runtime":"ui", "api":"^2.4", "platforms":[Device::CURRENT.platform],
        "permissions":{"required":["ui:overview"],"optional":[]},
        "ui":[{"id":"overview", "slot":"app.workspace", "label":"概览",
            "view":{"kind":"text","text":"无需模块"}}]
    })
}

fn single(m: &Value) -> Vec<u8> {
    zip(
        &[("manifest.json", m.to_string().as_bytes())],
        CompressionMethod::Deflated,
    )
}

fn rejected(bytes: &[u8]) {
    assert!(parse(bytes).is_err());
    assert!(read_ui_manifest(bytes).is_err());
}

#[test]
fn ui_archive_roundtrips_without_wasm_and_preserves_permissions() {
    for method in [CompressionMethod::Stored, CompressionMethod::Deflated] {
        let bytes = zip(&[("manifest.json", page().to_string().as_bytes())], method);
        let pkg = parse(&bytes).unwrap();
        assert_eq!(pkg.digest, digest(&bytes));
        assert!(pkg.wasm.is_empty());
        let m = pkg.manifest;
        assert_eq!(read_ui_manifest(&bytes).unwrap(), m);
        assert!(m.is_ui_only() && m.actions.is_empty());
        assert!(m.module_sha256.is_empty() && m.buffer_bytes == 0);
        assert!(m.check_grants(&[]).is_err());
        assert!(m.check_grants(&["ui:overview".into()]).is_ok());
        let stored = serde_json::to_string(&m).unwrap();
        let loaded: Manifest = serde_json::from_str(&stored).unwrap();
        assert_eq!(loaded, m);
        loaded.check().unwrap();
    }
    let mut web = page();
    web["actions"] = json!([]);
    web["ui"][0].as_object_mut().unwrap().remove("view");
    web["ui"][0]["web"] =
        json!({"html":"<button>离线工作台</button>", "script":"function render() {return '本机'}"});
    assert!(parse(&single(&web)).is_ok());
    web["ui"][0]["web"]["actions"] = json!(["hidden"]);
    rejected(&single(&web));
}

#[test]
fn ui_archives_forbid_wasm_declarations_capabilities_and_stale_values() {
    for (key, value) in [
        ("bufferBytes", json!(0)),
        ("bufferBytes", json!(16)),
        ("moduleSha256", json!("")),
        ("moduleSha256", json!("a".repeat(64))),
        ("ui", json!([])),
        ("services", json!({})),
        ("actions", json!([{"id":"run","name":"执行","op":1}])),
        (
            "modelProvider",
            json!({"endpoint":"https://example.com","auth":"none","modelsOp":2,"requestOp":3,"eventOp":4}),
        ),
    ] {
        let mut m = page();
        m[key] = value;
        rejected(&single(&m));
    }
    for key in [
        "host.info",
        "host:draft.read",
        "network:target",
        "tool:run",
        "files.read",
        "future.unavailable",
    ] {
        let mut m = page();
        m["permissions"]["optional"] = json!([key]);
        rejected(&single(&m));
    }
    let mut hidden = page();
    hidden["ui"][0]["view"] = json!({"kind":"button","label":"执行","action":"run"});
    rejected(&single(&hidden));
    let mut stored = read_ui_manifest(&single(&page())).unwrap();
    stored.module_sha256 = "a".repeat(64);
    assert!(stored.check().is_err());
    stored.module_sha256.clear();
    stored.buffer_bytes = 1;
    assert!(stored.check().is_err());
}

#[test]
fn platform_selection_requires_host_ui_support_even_with_wide_api() {
    let mut m = read_ui_manifest(&single(&page())).unwrap();
    m.api = "^2".into();
    m.platforms = vec!["android".into()];
    let phone = Device {
        platform: "android",
        ..Device::CURRENT
    };
    let releases = [Release {
        manifest: &m,
        withdrawn: false,
    }];
    assert_eq!(phone.select_compatible(&m.id, &releases, None), Some(0));
    for device in [
        Device {
            api: "2.3.5",
            ..phone
        },
        Device {
            platform: "windows",
            ..phone
        },
        Device {
            permissions: &[],
            ..phone
        },
    ] {
        assert_eq!(device.select_compatible(&m.id, &releases, None), None);
    }
}

#[test]
fn module_presence_is_decided_by_runtime_and_ui_read_does_not_inflate_wasm() {
    rejected(&archive(page().to_string().as_bytes()));
    let old = serde_json::to_value(manifest()).unwrap();
    rejected(&single(&old));
    for field in ["moduleSha256", "bufferBytes"] {
        let mut missing = old.clone();
        missing.as_object_mut().unwrap().remove(field);
        rejected(&archive(missing.to_string().as_bytes()));
    }
    let mut bytes = archive(old.to_string().as_bytes());
    let start = ZipArchive::new(Cursor::new(&bytes))
        .unwrap()
        .by_name("plugin.wasm")
        .unwrap()
        .data_start() as usize;
    bytes[start] ^= 0xff;
    // 注册表先核验整个包的摘要。单独读取界面声明时应完全跳过模块读取。
    assert_eq!(read_ui_manifest(&bytes).unwrap(), manifest());
    assert!(parse(&bytes).is_err());
}

#[test]
fn single_entry_zip_keeps_name_directory_overlap_and_crc_protections() {
    let data = page().to_string();
    let item = ("manifest.json", data.as_bytes());
    for name in [
        "Manifest.json",
        "dir/manifest.json",
        "../manifest.json",
        "plugin.wasm",
    ] {
        rejected(&zip(&[(name, item.1)], CompressionMethod::Stored));
    }
    rejected(&zip(&[item, ("extra", b"")], CompressionMethod::Stored));
    rejected(&zip(&[item], CompressionMethod::Bzip2));
    let mut link = ZipWriter::new(Cursor::new(Vec::new()));
    link.add_symlink(
        "manifest.json",
        "../manifest.json",
        SimpleFileOptions::default(),
    )
    .unwrap();
    rejected(&link.finish().unwrap().into_inner());
    let mut duplicate = zip(
        &[item, ("manifest.jso2", item.1)],
        CompressionMethod::Stored,
    );
    for _ in 0..2 {
        let index = duplicate
            .windows(13)
            .position(|w| w == b"manifest.jso2")
            .unwrap();
        duplicate[index + 12] = b'n';
    }
    assert_eq!(ZipArchive::new(Cursor::new(&duplicate)).unwrap().len(), 1);
    rejected(&duplicate);

    let bytes = zip(&[item], CompressionMethod::Stored);
    let mut archive = ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let file = archive.by_name("manifest.json").unwrap();
    let central = file.central_header_start() as usize;
    let data_start = file.data_start() as usize;
    let eocd = bytes.windows(4).rposition(|w| w == b"PK\x05\x06").unwrap();
    for pos in [
        6,
        8,
        30,
        data_start,
        central + 16,
        central + 20,
        central + 42,
        eocd + 4,
        eocd + 8,
        eocd + 10,
        eocd + 20,
    ] {
        let mut bad = bytes.clone();
        bad[pos] ^= 1;
        rejected(&bad);
    }
    let mut too_large = data.into_bytes();
    too_large.resize(65537, b' ');
    rejected(&zip(
        &[("manifest.json", &too_large)],
        CompressionMethod::Deflated,
    ));
}
