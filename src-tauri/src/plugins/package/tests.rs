use std::io::{Cursor, Write};

use serde_json::json;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use super::*;

const MODULE: &[u8] = b"\0asm\x01\0\0\0";

pub(super) fn manifest() -> Manifest {
    serde_json::from_value(json!({
        "formatVersion": 1,
        "id": "demo.echo",
        "name": "回声 🙂",
        "version": "1.0.0",
        "api": "^2.0",
        "runtime": "wasm32-wasip1",
        "platforms": [Device::CURRENT.platform],
        "permissions": {"required": [], "optional": ["host.info"]},
        "actions": [{"id": "echo", "name": "试运行", "op": 1}],
        "bufferBytes": 262144,
        "moduleSha256": digest(MODULE)
    }))
    .unwrap()
}

pub(super) fn zip(entries: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer.set_comment("插件".to_string());
    let options = SimpleFileOptions::default().compression_method(method);
    for (name, bytes) in entries {
        writer.start_file(name, options).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

pub(super) fn archive(json: &[u8]) -> Vec<u8> {
    zip(
        &[("manifest.json", json), ("plugin.wasm", MODULE)],
        CompressionMethod::Deflated,
    )
}

#[test]
fn imports_in_either_order_and_binds_both_hashes() {
    let m = manifest();
    let json = serde_json::to_vec(&m).unwrap();
    let deflated = archive(&json);
    let stored = zip(
        &[("plugin.wasm", MODULE), ("manifest.json", &json)],
        CompressionMethod::Stored,
    );
    for bytes in [&deflated, &stored] {
        let parsed = parse(bytes).unwrap();
        assert_eq!(parsed.manifest, m);
        assert_eq!(parsed.wasm, MODULE);
        assert_eq!(parsed.digest, digest(bytes));
    }
    assert_ne!(digest(&deflated), digest(&stored));
    let changed = zip(
        &[("manifest.json", &json), ("plugin.wasm", b"changed")],
        CompressionMethod::Deflated,
    );
    assert!(matches!(parse(&changed), Err(PluginError::Invalid(_))));
}

#[test]
fn rejects_paths_duplicate_entries_and_ambiguous_local_names() {
    let json = serde_json::to_vec(&manifest()).unwrap();
    for name in [
        "./plugin.wasm",
        "dir/plugin.wasm",
        "..\\plugin.wasm",
        "Plugin.wasm",
        "plugin.wаsm",
    ] {
        let bytes = zip(
            &[("manifest.json", &json), (name, MODULE)],
            CompressionMethod::Stored,
        );
        assert!(parse(&bytes).is_err(), "{name}");
    }

    let mut duplicate = zip(
        &[
            ("manifest.json", &json),
            ("plugin.wasm", MODULE),
            ("plugin.was2", MODULE),
        ],
        CompressionMethod::Stored,
    );
    for _ in 0..2 {
        let pos = duplicate
            .windows(11)
            .position(|w| w == b"plugin.was2")
            .unwrap();
        duplicate[pos + 10] = b'm';
    }
    // zip 2 在主目录按名去重，单查 len() 看不到第三个文件。
    assert_eq!(ZipArchive::new(Cursor::new(&duplicate)).unwrap().len(), 2);
    assert!(parse(&duplicate).is_err());

    let mut divergent = archive(&json);
    divergent[30] = b'x';
    assert!(parse(&divergent).is_err());
}

#[test]
fn rejects_links_broken_crc_and_unexpected_compression() {
    let json = serde_json::to_vec(&manifest()).unwrap();
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file("manifest.json", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(&json).unwrap();
    writer
        .add_symlink("plugin.wasm", "../file", SimpleFileOptions::default())
        .unwrap();
    let link = writer.finish().unwrap().into_inner();
    assert!(parse(&link).is_err());

    let entries = [("manifest.json", json.as_slice()), ("plugin.wasm", MODULE)];
    let mut corrupted = zip(&entries, CompressionMethod::Stored);
    let pos = corrupted
        .windows(MODULE.len())
        .position(|w| w == MODULE)
        .unwrap();
    corrupted[pos] = 3;
    assert!(parse(&corrupted).is_err());
    assert!(parse(&zip(&entries, CompressionMethod::Bzip2)).is_err());
    assert!(parse(&corrupted[..20]).is_err());
}

#[test]
fn checks_both_headers_and_the_directory_before_reading_data() {
    let mut bytes = archive(&serde_json::to_vec(&manifest()).unwrap());
    let eocd = bytes.windows(4).rposition(|w| w == b"PK\x05\x06").unwrap();
    for (offset, wrong) in [
        (6, 1),         // 本地文件头意外标为加密
        (8, 0),         // 本地头与主目录的压缩方式冲突
        (eocd + 4, 1),  // 分卷
        (eocd + 10, 3), // 目录条目总数
        (eocd + 20, 0), // 归档注释长度
    ] {
        let old = std::mem::replace(&mut bytes[offset], wrong);
        assert!(parse(&bytes).is_err());
        bytes[offset] = old;
    }
    bytes.push(0);
    assert!(parse(&bytes).is_err());
}

#[test]
fn enforces_size_without_trusting_directory_or_fully_expanding_a_bomb() {
    assert!(matches!(
        parse(&vec![0; MAX_PACKAGE_BYTES + 1]),
        Err(PluginError::Limit(_))
    ));
    let json = serde_json::to_vec(&manifest()).unwrap();
    let mut oversized_json = json.clone();
    oversized_json.resize(64 * 1024 + 1, b' ');
    assert!(matches!(
        parse(&archive(&oversized_json)),
        Err(PluginError::Limit(_))
    ));

    let mut bytes = archive(&json);
    let start = ZipArchive::new(Cursor::new(&bytes))
        .unwrap()
        .by_name("plugin.wasm")
        .unwrap()
        .central_header_start() as usize;
    let size = &mut bytes[start + 24..start + 28];
    size.copy_from_slice(&((MAX_PACKAGE_BYTES + 1) as u32).to_le_bytes());
    assert!(matches!(parse(&bytes), Err(PluginError::Limit(_))));
    bytes[start + 24..start + 28].copy_from_slice(&1u32.to_le_bytes());
    assert!(matches!(parse(&bytes), Err(PluginError::Invalid(_))));
}

#[test]
fn json_requires_named_fields_and_rejects_ambiguous_shapes() {
    let m = serde_json::to_value(manifest()).unwrap();
    for (key, value) in [
        ("other", json!(true)),
        ("app", json!(null)),
        ("permissions", json!([[], []])),
        ("actions", json!([["echo", "回声", 1]])),
        (
            "actions",
            json!([{"id":"a","name":"A","op":1,"newField":42}]),
        ),
        (
            "permissions",
            json!({"optional":[],"required":[],"hidden":true}),
        ),
    ] {
        let mut bad = m.clone();
        bad[key] = value;
        assert!(
            matches!(
                parse(&archive(bad.to_string().as_bytes())),
                Err(PluginError::Invalid(_))
            ),
            "{key}"
        );
    }
    let duplicate = format!(r#"{{"api":"^1",{}"#, &m.to_string()[1..]);
    assert!(parse(&archive(duplicate.as_bytes())).is_err());
    let future = br#"{"formatVersion":2,"differentField":true}"#;
    assert!(matches!(
        parse(&archive(future)),
        Err(PluginError::Incompatible(_))
    ));
}

#[test]
fn future_api_or_app_is_explained_before_unknown_manifest_fields() {
    let mut m = serde_json::to_value(manifest()).unwrap();
    m["futureProvider"] = json!({"newOp":42});
    for (field, current) in [("api", API_VERSION), ("app", env!("CARGO_PKG_VERSION"))] {
        let mut newer = m.clone();
        newer[field] = json!("^999.0");
        let error = parse(&archive(newer.to_string().as_bytes())).unwrap_err();
        assert!(matches!(error, PluginError::Incompatible(ref reason) if reason.contains(current)));
    }
    // 声明兼容却夹带陌生字段的文件仍按无效清单处理。
    assert!(matches!(
        parse(&archive(m.to_string().as_bytes())),
        Err(PluginError::Invalid(_))
    ));
}

#[test]
fn refuses_spoofed_ids_confusing_labels_and_invalid_version_ranges() {
    for id in [
        "",
        "demo.",
        "Demo.app",
        "01",
        "../path",
        "app/other",
        "适配器",
        "demо",
        "demo..",
    ] {
        let mut m = manifest();
        m.id = id.into();
        assert!(m.check().is_err(), "{id}");
        m.id = "good-id_2".into();
        m.actions[0].id = id.into();
        assert!(m.check().is_err(), "{id}");
    }
    for name in ["\t", "  ", "\u{200d}", "A\u{202e}Host", "A\n授权", "A\0"] {
        let mut m = manifest();
        m.name = name.into();
        assert!(m.check().is_err(), "{name}");
    }
    let mut m = manifest();
    m.description = "测试\r\n中文、Emoji 👩‍💻".into();
    assert!(m.check().is_ok());
    m.version = "v1".into();
    assert!(m.check().is_err());
    m.version = "1.0.0-beta.1".into();
    assert!(m.check().is_ok()); // 手动导入可明确选择预发行版。
    m.app = Some("???".into());
    assert!(m.check().is_err());
    m.app = None;
    m.api = "1.*.1".into();
    assert!(m.check().is_err());
}

#[test]
fn action_buffer_and_platform_contract_is_checked_before_running() {
    let invalid: &[fn(&mut Manifest)] = &[
        |m| m.platforms.clear(),
        |m| m.platforms.push("future".into()),
        |m| m.platforms.push(m.platforms[0].clone()),
        |m| m.runtime = "native".into(),
        |m| m.format_version = 2,
        |m| m.module_sha256 = "A".repeat(64),
        |m| m.module_sha256.clear(),
        |m| m.buffer_bytes = 0,
        |m| m.buffer_bytes = MAX_BUFFER_BYTES as u32 + 1,
        |m| m.actions.clear(),
        |m| m.actions[0].op = 0,
        |m| {
            m.actions.push(Action {
                id: "other".into(),
                ..m.actions[0].clone()
            })
        },
        |m| {
            m.actions.push(Action {
                op: 2,
                ..m.actions[0].clone()
            })
        },
    ];
    for (i, mutate) in invalid.iter().enumerate() {
        let mut m = manifest();
        mutate(&mut m);
        assert!(m.check().is_err(), "{i}");
    }
}

#[test]
fn required_optional_undeclared_and_duplicate_grants_do_not_interchange() {
    let mut m = manifest();
    let info = HOST_INFO.to_owned();
    let future = "future.location".to_string();
    m.permissions.optional.push(future.clone());
    assert!(m.check_grants(&[]).is_ok());
    assert!(m.check_grants(std::slice::from_ref(&info)).is_ok());
    assert!(matches!(
        m.check_grants(std::slice::from_ref(&future)),
        Err(PluginError::Denied(_))
    ));
    assert!(m.check_grants(&[info.clone(), info.clone()]).is_err());

    m.permissions.optional.clear();
    assert!(m.check_grants(std::slice::from_ref(&info)).is_err());
    m.permissions.required.push(info.clone());
    assert!(matches!(m.check_grants(&[]), Err(PluginError::Denied(_))));
    assert!(m.check_grants(std::slice::from_ref(&info)).is_ok());
    m.permissions.optional.push(info);
    assert!(m.check().is_err());
    m.permissions.optional.clear();
    m.permissions.required.push(future);
    assert!(matches!(m.check(), Err(PluginError::Incompatible(_))));
}

pub(super) fn provider_manifest() -> Manifest {
    let mut m = manifest();
    m.permissions.required.push(MODEL_PROVIDER.into());
    m.model_provider = Some(ModelProvider {
        endpoint: "https://api.example.org/v1/chat/completions".into(),
        auth: ModelAuth::Bearer,
        models_op: 2,
        request_op: 3,
        event_op: 4,
        stream_format: None,
    });
    m
}

#[test]
fn provider_packages_can_skip_manual_actions_and_p1_packages_stay_unchanged() {
    let old = serde_json::to_value(manifest()).unwrap();
    assert!(old.get("modelProvider").is_none());
    assert!(parse(&archive(old.to_string().as_bytes())).is_ok());

    let mut data = serde_json::to_value(provider_manifest()).unwrap();
    assert_eq!(data["modelProvider"]["auth"], "bearer");
    data.as_object_mut().unwrap().remove("actions");
    for auth in ["none", "bearer"] {
        data["modelProvider"]["auth"] = json!(auth);
        let parsed = parse(&archive(data.to_string().as_bytes())).unwrap();
        assert!(parsed.manifest.actions.is_empty());
        assert_eq!(
            serde_json::to_value(parsed.manifest).unwrap()["actions"],
            json!([])
        );
        data["actions"] = json!([]);
    }
    for value in [
        json!(null),
        json!(["https://example.org", "none", 2, 3, 4]),
        json!({"endpoint":"https://example.org","auth":{"none":null},"modelsOp":2,"requestOp":3,"eventOp":4}),
        json!({"endpoint":"https://example.org","auth":"key","modelsOp":2,"requestOp":3,"eventOp":4}),
        json!({"endpoint":"https://example.org","auth":"none","modelsOp":2,"requestOp":3,"eventOp":4,"key":"ignored"}),
    ] {
        data["modelProvider"] = value;
        assert!(matches!(
            parse(&archive(data.to_string().as_bytes())),
            Err(PluginError::Invalid(_))
        ));
    }
}

#[test]
fn model_operations_are_distinct_and_require_explicit_permission() {
    let m = provider_manifest();
    assert!(matches!(m.check_grants(&[]), Err(PluginError::Denied(_))));
    assert!(m.check_grants(&[MODEL_PROVIDER.into()]).is_ok());
    assert!(m
        .check_grants(&[MODEL_PROVIDER.into(), HOST_INFO.into()])
        .is_ok());
    let invalid: &[fn(&mut Manifest)] = &[
        |m| m.model_provider = None,
        |m| m.permissions.required.clear(),
        |m| m.permissions.optional.append(&mut m.permissions.required),
        |m| {
            m.model_provider = None;
            m.permissions.optional.append(&mut m.permissions.required)
        },
        |m| m.model_provider.as_mut().unwrap().request_op = 0,
        |m| m.model_provider.as_mut().unwrap().event_op = 2,
        |m| m.model_provider.as_mut().unwrap().models_op = 1,
        |m| m.actions[0].op = 3,
    ];
    for (i, mutate) in invalid.iter().enumerate() {
        let mut bad = m.clone();
        mutate(&mut bad);
        assert!(matches!(bad.check(), Err(PluginError::Invalid(_))), "{i}");
    }
}

#[test]
fn model_endpoint_is_the_displayed_https_or_literal_loopback_url() {
    for endpoint in [
        "https://example.org",
        "https://EXAMPLE.ORG:443/",
        "https://api.example.org:8443/v1/chat/completions",
        "https://api.example.org/v1/%E4%B8%AD%E6%96%87",
        "http://127.0.0.1:8080/chat",
        "http://127.0.0.2:80/",
        "http://[::1]:8080/v1",
    ] {
        assert!(valid_model_endpoint(endpoint), "{endpoint}");
    }
    for endpoint in [
        "",
        "file:///tmp/test",
        "https:host/path",
        "https:///host/path",
        "https://user:secret@example.org",
        "https://@example.org",
        "https://example.org/?token=hidden",
        "https://example.org#hidden",
        "https://example.org?/chat",
        "https://example.org/#",
        "https://example.org\n",
        "https://exam\tple.org/",
        "https://example.org/a/../chat",
        "https://example.org/%2e%2E/chat",
        "https://example.org/%0d%0a",
        "https://example.org/\u{202e}chat",
        "https://example.org\\@other.org/",
        "https://%65xample.org/",
        "http://example.org/",
        "http://localhost/",
        "http://0.0.0.0/",
        "http://127.0.0.1.example.org/",
        "http://[::]/",
        "http://127.1/chat",
        "http://2130706433/",
        "http://0x7f000001/",
        "http://127.0.0.1@elsewhere/",
    ] {
        assert!(!valid_model_endpoint(endpoint), "{endpoint:?}");
    }
    let mut m = provider_manifest();
    m.model_provider.as_mut().unwrap().endpoint = "https://a.test?secret=hidden".into();
    let error = parse(&archive(&serde_json::to_vec(&m).unwrap())).unwrap_err();
    assert!(!error.to_string().contains("hidden"));
}

#[test]
fn provider_selection_needs_new_api_permission_and_valid_target_even_with_broad_api() {
    let old = manifest();
    let mut current = provider_manifest();
    current.version = "1.1.0".into();
    let mut bad = current.clone();
    bad.version = "1.2.0".into();
    bad.model_provider.as_mut().unwrap().endpoint = "http://example.org/chat".into();
    let choices = [&old, &current, &bad].map(|manifest| Release {
        manifest,
        withdrawn: false,
    });
    assert_eq!(
        Device::CURRENT.select_compatible(&old.id, &choices, None),
        Some(1)
    );
    for device in [
        Device {
            api: "2.0.0",
            ..Device::CURRENT
        },
        Device {
            permissions: &[HOST_INFO],
            ..Device::CURRENT
        },
    ] {
        assert_eq!(device.select_compatible(&old.id, &choices, None), Some(0));
        assert_eq!(
            device.select_compatible(&old.id, &choices, Some(&Version::new(1, 0, 0))),
            None
        );
    }
}

#[test]
fn different_devices_choose_their_newest_supported_non_withdrawn_release() {
    let make = |version: &str, api: &str, platforms: &[&str]| Manifest {
        version: version.into(),
        api: api.into(),
        platforms: platforms.iter().map(|s| s.to_string()).collect(),
        ..manifest()
    };
    let desktop = make("3.0.0", "^2", &["windows"]);
    let mobile = make("2.5.0", "^2.1", &["android"]);
    let portable = make("2.2.0", "^2", &["windows", "android"]);
    let mut releases = [&desktop, &mobile, &portable].map(|manifest| Release {
        manifest,
        withdrawn: false,
    });
    let android = Device {
        platform: "android",
        api: "2.0.0",
        ..Device::CURRENT
    };
    let windows = Device {
        platform: "windows",
        ..Device::CURRENT
    };
    let newer = Device {
        api: "2.1.0",
        ..android
    };
    let id = &desktop.id;
    assert_eq!(windows.select_compatible(id, &releases, None), Some(0));
    assert_eq!(newer.select_compatible(id, &releases, None), Some(1));
    assert_eq!(android.select_compatible(id, &releases, None), Some(2));
    assert_eq!(
        Device {
            api: "1.9.0",
            ..android
        }
        .select_compatible(id, &releases, None),
        None
    );
    releases[2].withdrawn = true;
    assert_eq!(android.select_compatible(id, &releases, None), None);
    assert_eq!(
        newer.select_compatible(id, &releases, Some(&Version::new(3, 0, 0))),
        None
    );
}

#[test]
fn same_version_prefers_a_platform_build_and_never_auto_replaces_build_metadata() {
    let mut portable = manifest();
    portable.platforms = vec!["windows".into(), "android".into()];
    let mut specific = portable.clone();
    specific.platforms = vec!["android".into()];
    specific.version = "1.0.0+android".into();
    let prerelease = Manifest {
        version: "2.0.0-beta.1".into(),
        ..portable.clone()
    };
    let other = Manifest {
        version: "8.0.0".into(),
        id: "other".into(),
        ..portable.clone()
    };
    let app_new = Manifest {
        version: "5.0.0".into(),
        app: Some(">=2.0".into()),
        ..portable.clone()
    };
    let mut more = Manifest {
        version: "4.0.0".into(),
        ..portable.clone()
    };
    more.permissions.required.push("future.location".into());
    let entries =
        [&specific, &portable, &prerelease, &other, &app_new, &more].map(|manifest| Release {
            manifest,
            withdrawn: false,
        });
    let device = Device {
        platform: "android",
        app: "1.18.0",
        ..Device::CURRENT
    };
    let id = &specific.id;
    assert_eq!(device.select_compatible(id, &entries, None), Some(0));
    assert_eq!(
        device.select_compatible(id, &entries, Some(&Version::new(1, 0, 0))),
        None
    );
    assert_eq!(
        Device {
            app: "2.0.0",
            ..device
        }
        .select_compatible(id, &entries, None),
        Some(4)
    );
    assert_eq!(
        Device {
            permissions: &["future.location"],
            ..device
        }
        .select_compatible(id, &entries, None),
        Some(5)
    );
}
