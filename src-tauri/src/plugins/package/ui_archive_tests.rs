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
fn shared_choices_allow_a_read_only_status_before_an_optional_ui_only_panel() {
    let mut value = page();
    value["api"] = json!("^2.10");
    value["permissions"]["optional"] = json!(["ui:tasks"]);
    value["ui"] = json!([
        {"id":"overview","slot":"app.status","label":"当前视图",
         "inline":{"kind":"shared","key":"tasks.query","label":"关键词"}},
        {"id":"tasks","slot":"app.workspace","label":"任务视图",
         "view":{"kind":"stack","children":[
            {"kind":"input","id":"search","shared":"tasks.query","label":"查找任务"},
            {"kind":"select","id":"filter","shared":"tasks.filter","label":"显示","options":["全部","进行中","已完成"]},
            {"kind":"reset","label":"恢复默认"}
         ]}}
    ]);
    let bytes = single(&value);
    let m = read_ui_manifest(&bytes).unwrap();
    assert_eq!(parse(&bytes).unwrap().manifest, m);
    assert!(m.is_ui_only());
    m.check_grants(&["ui:overview".into()]).unwrap();
    m.check_grants(&["ui:overview".into(), "ui:tasks".into()])
        .unwrap();
    value["ui"][0]["inline"]["key"] = json!("missing");
    rejected(&single(&value));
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
fn state_nodes_bind_grants_to_declaring_entries_and_supported_devices() {
    let mut v = page();
    v["permissions"]["optional"] = json!(["ui:extra", "state:tasks", "state:platform"]);
    v["ui"][0]["view"] = json!({"kind":"stack","children":[
        {"kind":"state","signal":"tasks"},
        {"kind":"state","signal":"tasks"},
        {"kind":"slot","id":"extra"}
    ]});
    v["ui"].as_array_mut().unwrap().push(json!({
        "id":"extra","slot":"plugin:demo.page:extra","label":"设备",
        "inline":{"kind":"state","signal":"platform"}
    }));
    let mut m = read_ui_manifest(&single(&v)).unwrap();
    let grants = [
        "ui:overview".into(),
        "ui:extra".into(),
        "state:tasks".into(),
    ];
    m.check_grants(&grants).unwrap();
    assert_eq!(
        m.ui[0].granted_states(&grants).collect::<Vec<_>>(),
        ["tasks"]
    );
    assert!(m.ui[1].granted_states(&grants).next().is_none());
    assert!(m.ui[0].granted_states(&grants[..2]).next().is_none());
    m.platforms = vec!["android".into(), "windows".into()];
    m.ui[1].platforms = Some(vec!["windows".into()]);
    for platform in ["android", "windows"] {
        let current = Device {
            platform,
            ..Device::CURRENT
        };
        let old = Device {
            api: "2.6.99",
            ..current
        };
        m.check_for(current).unwrap();
        assert!(m.check_for(old).is_err());
        assert!(current.supports_permission("state:tasks", &m));
        assert_eq!(
            current.supports_permission("state:platform", &m),
            platform == "windows"
        );
        assert!(!current.supports_permission("state:theme", &m));
        let no_states = Device {
            permissions: &["ui:*"],
            ..current
        };
        assert!(!no_states.supports_permission("state:tasks", &m));
    }
    for key in ["state:*", "state:theme", "host:tasks", "tasks"] {
        let mut forged = v.clone();
        forged["permissions"]["optional"][1] = json!(key);
        rejected(&single(&forged));
    }
    for node in [
        json!({"kind":"state","signal":"platform","field":"name"}),
        json!({"kind":"state","signal":"sessions"}),
        json!({"kind":"state","signal":"__proto__"}),
        json!({"kind":"state","signal":"platform","input":"{{values.id}}"}),
    ] {
        v["ui"][1]["inline"] = node;
        rejected(&single(&v));
    }
    v["ui"][1]["inline"] = json!({"kind":"state","signal":"sessions"});
    v["permissions"]["optional"][2] = json!("state:sessions");
    rejected(&single(&v));
}

#[test]
fn theme_and_icon_are_typed_27_contributions_without_markup_or_styles() {
    let mut icon = page();
    icon["ui"][0]["icon"] = json!("terminal");
    let mut theme = page();
    theme["ui"][0] = json!({"id":"overview","label":"静夜","slot":"app.theme",
        "theme":{"bg":"#101020","card":"#202030","textHeading":"#fefefe","accent":"#7389FA"}});
    for v in [&icon, &theme] {
        let mut m = parse(&single(v)).unwrap().manifest;
        m.platforms = vec!["android".into(), "windows".into()];
        for platform in ["android", "windows"] {
            let current = Device {
                platform,
                ..Device::CURRENT
            };
            let old = Device {
                api: "2.6.99",
                ..current
            };
            m.check_for(current).unwrap();
            assert!(m.check_for(old).is_err());
        }
    }
    for name in [
        "<svg/>",
        "https://example.org/icon",
        "constructor",
        "unlisted",
    ] {
        icon["ui"][0]["icon"] = json!(name);
        rejected(&single(&icon));
    }
    for (field, bad) in [
        ("textHeading", json!("#202020")),
        ("accent", json!("red;display:none")),
        ("bg", json!("url(https://example.org/)")),
        ("bg", json!("#00000000")),
        ("bg", json!("你好吗")),
        ("card", json!(null)),
        ("css", json!("*{display:none}")),
    ] {
        let mut invalid = theme.clone();
        invalid["ui"][0]["theme"][field] = bad;
        rejected(&single(&invalid));
    }
    for (field, value) in [
        ("web", json!({"html":"<b>页面</b>"})),
        ("view", json!({"kind":"text","text":"页面"})),
        ("shortcut", json!("Mod+T")),
        ("slot", json!("app.status")),
        ("theme", json!(["#101020", "#202030", "#fefefe", "#7389FA"])),
    ] {
        let mut invalid = theme.clone();
        invalid["ui"][0][field] = value;
        rejected(&single(&invalid));
    }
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
