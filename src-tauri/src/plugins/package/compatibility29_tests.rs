//! 同一份包在实际导入和索引选择中都须遵守设备要求。这里特意使用宽版本范围，
//! 确保桌面、Android 即使遇到低报接口要求的清单，也不会误选依赖新能力的包。
use super::tests::{archive, manifest, zip};
use super::*;
use serde_json::{json, Value};
use zip::CompressionMethod;

const PLATFORMS: [&str; 2] = ["windows", "android"];

fn device(platform: &'static str, api: &'static str) -> Device<'static> {
    Device {
        platform,
        api,
        ..Device::CURRENT
    }
}

fn release(manifest: &Manifest) -> Release<'_> {
    Release {
        manifest,
        withdrawn: false,
    }
}

fn base() -> Value {
    let mut value = serde_json::to_value(manifest()).unwrap();
    value["api"] = json!("^2");
    value
}

fn read(value: &Value) -> Result<Manifest> {
    let bytes = archive(&serde_json::to_vec(value).unwrap());
    Ok(parse(&bytes)?.manifest)
}

fn both(mut m: Manifest) -> Manifest {
    m.platforms = PLATFORMS.map(String::from).to_vec();
    m
}

#[track_caller]
fn needs_29(m: &Manifest) {
    let releases = [release(m)];
    for platform in PLATFORMS {
        let current = device(platform, "2.9.0");
        let old = device(platform, "2.8.99");
        m.check_for(current).unwrap();
        assert_eq!(current.select_compatible(&m.id, &releases, None), Some(0));
        assert!(matches!(
            m.check_for(old),
            Err(PluginError::Incompatible(_))
        ));
        assert_eq!(old.select_compatible(&m.id, &releases, None), None);
    }
}

fn adapter() -> Value {
    let mut value = base();
    value["actions"] = json!([]);
    value["permissions"]["required"] = json!(["importer:notes"]);
    value["services"] = json!({"importers":[{
        "id":"notes", "name":"离线笔记", "op":1, "extensions":["notes"], "archive":false
    }]});
    value
}

#[test]
fn adapters_can_stand_alone_on_either_platform_and_need_an_explicit_grant() {
    let parsed = read(&adapter()).unwrap();
    assert!(parsed.check_grants(&[]).is_err());
    parsed.check_grants(&["importer:notes".into()]).unwrap();
    let mut m = both(parsed);
    needs_29(&m);
    for platform in PLATFORMS {
        let no_import = Device {
            permissions: &["host.info"],
            ..device(platform, "2.9.0")
        };
        assert_eq!(
            no_import.select_compatible(&m.id, &[release(&m)], None),
            None
        );
    }
    m.permissions.optional.append(&mut m.permissions.required);
    m.actions = manifest().actions;
    m.actions[0].op = 2;
    needs_29(&m);
    for platform in PLATFORMS {
        let no_import = Device {
            permissions: &["host.info"],
            ..device(platform, "2.9.0")
        };
        m.check_for(no_import).unwrap();
        assert!(!no_import.supports_permission("importer:notes", &m));
    }
}

#[test]
fn converted_children_check_their_own_platform_and_app_range_without_adapter_grants() {
    let mut child = both(manifest());
    let source = Imported {
        adapter_id: "demo.adapter".into(),
        adapter_name: "离线转换器".into(),
        adapter_version: "1.0.0".into(),
        format: "notes".into(),
        source_id: "demo.notes".into(),
        source_digest: digest(b"source"),
    };
    child.id = source.id();
    child.imported = Some(source);
    needs_29(&child);
    child.platforms = vec!["android".into()];
    child.app = Some(">=1.18".into());
    let android = Device {
        app: "1.18.0",
        permissions: &[],
        ..device("android", "2.9.0")
    };
    child.check_for(android).unwrap();
    let releases = [release(&child)];
    for incompatible in [
        Device {
            platform: "windows",
            ..android
        },
        Device {
            app: "1.17.99",
            ..android
        },
        Device {
            api: "2.8.99",
            ..android
        },
    ] {
        assert_eq!(
            incompatible.select_compatible(&child.id, &releases, None),
            None
        );
    }
    child.permissions.required.push("future.permission".into());
    assert_eq!(
        android.select_compatible(&child.id, &[release(&child)], None),
        None
    );
}

#[test]
fn javascript_compat_is_opt_in_and_unknown_features_cannot_be_selected() {
    let mut value = base();
    let code = b"export function run() { return 'ok' }";
    value["runtime"] = json!("javascript");
    value["moduleSha256"] = json!(digest(code));
    let js = |value: &Value| {
        let bytes = zip(
            &[
                ("manifest.json", &serde_json::to_vec(value).unwrap()),
                ("plugin.js", code),
            ],
            CompressionMethod::Deflated,
        );
        parse(&bytes).map(|pkg| both(pkg.manifest))
    };
    let legacy = js(&value).unwrap();
    assert!(!legacy.js_compat());
    for platform in PLATFORMS {
        legacy.check_for(device(platform, "2.7.0")).unwrap();
    }
    value["runtimeFeatures"] = json!(["js.compat"]);
    let mut compat = js(&value).unwrap();
    assert!(compat.js_compat());
    needs_29(&compat);
    for unsupported in [
        json!(["js.compat", "js.compat"]),
        json!(["js.compat", "js.future"]),
    ] {
        value["runtimeFeatures"] = unsupported;
        assert!(js(&value).is_err());
    }
    compat.runtime_features.push("js.future".into());
    for platform in PLATFORMS {
        let device = device(platform, "2.9.0");
        assert_eq!(
            device.select_compatible(&compat.id, &[release(&compat)], None),
            None
        );
    }
    let mut wasm = base();
    wasm["runtimeFeatures"] = json!(["js.compat"]);
    assert!(read(&wasm).is_err());
}

#[test]
fn control_hooks_need_29_and_cannot_run_outside_a_selected_profile() {
    for event in [
        "agentEngine",
        "historyView",
        "contextAssembly",
        "toolRegistry",
    ] {
        let mut value = base();
        value["services"] = json!({"hooks":[{"event":event,"op":2}]});
        value["permissions"]["optional"] = json!([format!("hook:{event}")]);
        let m = both(read(&value).unwrap());
        assert!(m.services.as_ref().unwrap().hooks[0].event.profile_only());
        needs_29(&m);
    }
}

#[test]
fn engine_text_is_optional_per_direction_and_never_granted_to_a_driver() {
    let mut value = base();
    value["services"] = json!({"hooks":[{"event":"agentEngine","op":2}]});
    let engine = "hook:agentEngine";
    value["permissions"]["optional"] = json!([engine, ENGINE_USER_TEXT, ENGINE_REPLY_TEXT]);
    let m = both(read(&value).unwrap());
    needs_29(&m);
    for platform in PLATFORMS {
        let device = device(platform, "2.9.0");
        for key in [ENGINE_USER_TEXT, ENGINE_REPLY_TEXT] {
            assert!(device.supports_permission(key, &m));
            let unmet = Device {
                permissions: &[key],
                ..device
            };
            assert!(!unmet.supports_permission(key, &m));
            let mut required = m.clone();
            required.permissions.required.push(key.into());
            required.permissions.optional.retain(|p| p != key);
            assert!(required.check_for(device).is_err());
            required.permissions.required.push(engine.into());
            required.permissions.optional.retain(|p| p != engine);
            required.check_for(device).unwrap();
            assert_eq!(
                unmet.select_compatible(&m.id, &[release(&required)], None),
                None
            );
        }
    }
    let m = read(&value).unwrap();
    m.check_grants(&[engine.into()]).unwrap();
    for key in [ENGINE_USER_TEXT, ENGINE_REPLY_TEXT] {
        assert!(m.check_grants(&[key.into()]).is_err());
        m.check_grants(&[engine.into(), key.into()]).unwrap();
    }
    value["services"]["hooks"][0]["event"] = json!("agentDriver");
    value["permissions"]["optional"][0] = json!("hook:agentDriver");
    let m = read(&value).unwrap();
    for key in [ENGINE_USER_TEXT, ENGINE_REPLY_TEXT] {
        assert!(m
            .check_grants(&["hook:agentDriver".into(), key.into()])
            .is_err());
    }
}

#[test]
fn both_sides_of_a_reply_point_need_29_even_when_the_new_permission_is_optional() {
    for dispatch in ["first", "collect"] {
        for (permission, services) in [
            (
                "point:lookup",
                json!({"publishes":[{
                    "id":"lookup", "name":"查找", "version":"1.0.0",
                    "dispatch":dispatch, "returns":{"type":"object"}
                }]}),
            ),
            (
                "respond:lookup",
                json!({"subscribes":[{
                    "id":"lookup", "name":"查找", "version":"^1", "op":2, "dispatch":dispatch
                }]}),
            ),
        ] {
            let mut value = base();
            value["services"] = services;
            value["permissions"]["optional"] = json!([permission]);
            let parsed = read(&value).unwrap();
            parsed.check_grants(&[]).unwrap();
            parsed.check_grants(&[permission.to_owned()]).unwrap();
            let m = both(parsed);
            needs_29(&m);
            for platform in PLATFORMS {
                assert!(!device(platform, "2.8.99").supports_permission(permission, &m));
            }
        }
    }
}

#[test]
fn using_native_parts_changes_the_api_floor_without_restricting_ordinary_layouts() {
    for (slot, part) in [
        ("app.workspace.body", "main"),
        ("agent.message.body", "body"),
    ] {
        let mut value = base();
        value["permissions"]["required"] = json!(["ui:layout"]);
        value["ui"] = json!([{
            "id":"layout", "label":"布局", "slot":slot,
            "mode":"wrap", "inline":{"kind":"content"}
        }]);
        let old = both(read(&value).unwrap());
        for platform in PLATFORMS {
            old.check_for(device(platform, "2.8.0")).unwrap();
        }
        value["ui"][0]["mode"] = json!("replace");
        value["ui"][0]["inline"] = json!({
            "kind":"stack","children":[{"kind":"native","id":part}]
        });
        needs_29(&both(read(&value).unwrap()));
    }
    // 2.7 已有的原生输入区部件仍能使用原版本。
    let mut old = base();
    old["permissions"]["required"] = json!(["ui:editor"]);
    old["ui"] = json!([{
        "id":"editor", "label":"编辑区", "slot":"agent.composer",
        "mode":"replace","inline":{"kind":"native","id":"editor"}
    }]);
    let m = both(read(&old).unwrap());
    for platform in PLATFORMS {
        m.check_for(device(platform, "2.7.0")).unwrap();
    }
}

#[test]
fn a_desktop_only_workspace_pane_is_optional_on_android_until_the_plugin_requires_it() {
    let mut value = base();
    value["permissions"] = json!({"required":["ui:layout"],"optional":["ui:details"]});
    value["ui"] = json!([
        {
            "id":"layout","slot":"app.workspace.body","label":"详情布局","mode":"wrap",
            "inline":{"kind":"row","children":[{"kind":"content"},{"kind":"pane","id":"details"}]}
        },
        {
            "id":"details","slot":"app.panel.right","label":"详情",
            "view":{"kind":"text","text":"查看详情"}
        }
    ]);
    let mut m = both(read(&value).unwrap());
    m.ui[1].platforms = Some(vec!["windows".into()]);
    needs_29(&m);
    let mobile = device("android", "2.9.0");
    let desktop = device("windows", "2.9.0");
    assert!(!mobile.supports_permission("ui:details", &m));
    assert!(desktop.supports_permission("ui:details", &m));
    m.permissions.required.append(&mut m.permissions.optional);
    m.check_for(desktop).unwrap();
    assert_eq!(mobile.select_compatible(&m.id, &[release(&m)], None), None);
}

#[test]
fn pre_29_optional_permissions_never_gain_access_from_a_host_upgrade() {
    let mut value = base();
    value["api"] = json!("^2.8");
    value["services"] = json!({
        "publishes":[{"id":"ready","name":"就绪","version":"1.0.0"}],
        "subscribes":[{"id":"done","name":"完成","version":"^1","op":2}],
        "hooks":[{"event":"agentTeam","op":3}]
    });
    let reserved = [
        "point:ready",
        "respond:done",
        "importer:notes",
        ENGINE_USER_TEXT,
        ENGINE_REPLY_TEXT,
        "future.permission",
    ];
    value["permissions"] = json!({
        "required":["publish:ready","subscribe:done","hook:agentTeam"],
        "optional":reserved
    });
    let parsed = read(&value).unwrap();
    parsed.check_grants(&parsed.permissions.required).unwrap();
    for key in reserved {
        let mut grants = parsed.permissions.required.clone();
        grants.push(key.into());
        assert!(matches!(
            parsed.check_grants(&grants),
            Err(PluginError::Denied(_))
        ));
    }
    // 持久化旧清单不能写入旧应用不认识的字段。
    let saved = serde_json::to_value(&parsed).unwrap();
    for path in [
        "/runtimeFeatures",
        "/imported",
        "/services/importers",
        "/services/publishes/0/dispatch",
        "/services/publishes/0/returns",
        "/services/subscribes/0/dispatch",
    ] {
        assert!(saved.pointer(path).is_none(), "{path}");
    }
    let m = both(parsed);
    for platform in PLATFORMS {
        for api in ["2.8.0", "2.9.0"] {
            m.check_for(device(platform, api)).unwrap();
        }
        let mut exact = m.clone();
        exact.api = "=2.8.0".into();
        exact.check_for(device(platform, "2.8.0")).unwrap();
        assert_eq!(
            device(platform, "2.9.0").select_compatible(&m.id, &[release(&exact)], None),
            None
        );
    }
}

#[test]
fn compatibility_cannot_be_hidden_by_dropping_empty_new_fields_from_the_index() {
    for path in ["/runtimeFeatures", "/services/importers"] {
        let mut value = base();
        value["services"] = json!({});
        value["api"] = json!(">=2.8.17, <3");
        if path == "/runtimeFeatures" {
            value["runtimeFeatures"] = json!([]);
        } else {
            value["services"]["importers"] = json!([]);
        }
        assert!(
            matches!(read(&value), Err(PluginError::Invalid(_))),
            "{path}"
        );
        value["api"] = json!("^2.9");
        let normalized = read(&value).unwrap();
        assert!(serde_json::to_value(normalized)
            .unwrap()
            .pointer(path)
            .is_none());
    }
}

#[test]
fn catalog_falls_back_by_platform_and_api_and_never_upgrades_to_an_unusable_build() {
    let mut fallback = both(manifest());
    fallback.api = "^2.8".into();
    let mut universal = both(read(&adapter()).unwrap());
    universal.version = "2.0.0".into();
    let mut mobile = universal.clone();
    mobile.platforms = vec!["android".into()];
    mobile.version = "2.0.0+mobile".into();
    let mut desktop = universal.clone();
    desktop.platforms = vec!["windows".into()];
    desktop.version = "3.0.0".into();
    let mut future = universal.clone();
    future.version = "4.0.0".into();
    future.permissions.required.push("future.permission".into());
    let releases = [
        release(&mobile),
        release(&desktop),
        release(&universal),
        release(&fallback),
        release(&future),
    ];
    for (device, expected, current) in [
        (device("windows", "2.8.99"), 3, "1.0.0"),
        (device("android", "2.8.99"), 3, "1.0.0"),
        (device("windows", "2.9.0"), 1, "3.0.0"),
        (device("android", "2.9.0"), 0, "2.0.0"),
    ] {
        assert_eq!(
            device.select_compatible(&fallback.id, &releases, None),
            Some(expected)
        );
        let installed = Version::parse(current).unwrap();
        assert_eq!(
            device.select_compatible(&fallback.id, &releases, Some(&installed)),
            None
        );
    }
}
