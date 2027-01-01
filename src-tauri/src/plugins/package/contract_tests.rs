use serde_json::{json, Value};

use super::tests::{archive, manifest};
use super::*;

fn bundle() -> Value {
    let mut m = serde_json::to_value(manifest()).unwrap();
    m["api"] = json!("^2.5");
    m["permissions"] = json!({
        "required":["provide:message.translate", "subscribe:message.sent"],
        "optional":["require:language.detect", "publish:message.done"]
    });
    m["services"] = json!({
        "provides":[{"id":"message.translate", "name":"翻译", "version":"1.1.0", "op":2,
            "parameters":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]},
            "returns":{"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}}],
        "requires":[{"id":"language.detect","name":"语言检测","version":"^1"}],
        "publishes":[{"id":"message.done","name":"翻译成功","version":"1.0.0",
            "parameters":{"type":"object","required":["result"]}}],
        "subscribes":[{"id":"message.sent","name":"发出消息","version":">=1.0, <2","op":3}]
    });
    m
}

fn read(json: &Value) -> Result<Manifest> {
    Ok(parse(&archive(json.to_string().as_bytes()))?.manifest)
}

#[test]
fn reply_points_require_distinct_modes_permissions_and_valid_object_contracts() {
    let mut value = bundle();
    value["api"] = json!("^2.9");
    value["services"]["publishes"][0]["dispatch"] = json!("first");
    value["services"]["publishes"][0]["returns"] = json!({
        "type":"object","properties":{"text":{"type":"string"}},"required":["text"]
    });
    value["services"]["subscribes"][0]["dispatch"] = json!("collect");
    assert!(read(&value).is_err(), "旧事件授权不能接收返回值");
    value["permissions"]["required"][1] = json!("respond:message.sent");
    value["permissions"]["optional"][1] = json!("point:message.done");
    let m = read(&value).unwrap();
    let s = m.services.as_ref().unwrap();
    assert_eq!(s.publishes[0].permission(), "point:message.done");
    assert_eq!(s.subscribes[0].permission(), "respond:message.sent");
    m.check_grants(&m.permissions.required).unwrap();
    assert!(m
        .check_grants(&["provide:message.translate".into()])
        .is_err());
    s.publishes[0].validate_result(&json!({})).unwrap();
    s.publishes[0]
        .validate_result(&json!({"text":"命中"}))
        .unwrap();
    assert!(s.publishes[0].validate_result(&json!({"text":0})).is_err());
    for name in ["publishes", "subscribes"] {
        for malformed in [
            json!("all"),
            json!(null),
            json!({"collect":null}),
            json!(false),
        ] {
            let mut bad = value.clone();
            bad["services"][name][0]["dispatch"] = malformed;
            assert!(read(&bad).is_err());
        }
        // 不同权限前缀也不能抢占同一个事件操作。
        let mut bad = value.clone();
        let mut old = bundle()["services"][name][0].clone();
        let key = if name == "subscribes" {
            old["op"] = json!(7);
            "subscribe:message.sent"
        } else {
            "publish:message.done"
        };
        bad["services"][name].as_array_mut().unwrap().push(old);
        bad["permissions"]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!(key));
        assert!(read(&bad).is_err());
    }
    for malformed in [
        json!({"type":"array"}),
        json!(null),
        json!({"type":"object","$ref":"other"}),
    ] {
        let mut bad = value.clone();
        bad["services"]["publishes"][0]["returns"] = malformed;
        assert!(read(&bad).is_err());
    }
    let mut ordinary = bundle();
    ordinary["services"]["publishes"][0]["returns"] = json!({"type":"object"});
    assert!(read(&ordinary).is_err());
    value["services"]["publishes"][0]["dispatch"] = json!("collect");
    assert!(read(&value).unwrap().services.unwrap().publishes[0]
        .validate_result(&json!({}))
        .is_err());
}

#[test]
fn contracts_are_independent_grants_and_exports_can_be_the_only_entry() {
    let m = read(&bundle()).unwrap();
    let s = m.services.as_ref().unwrap();
    let grants = [
        s.provides[0].permission(),
        s.subscribes[0].permission(),
        s.requires[0].permission(),
        s.publishes[0].permission(),
    ];
    m.check_grants(&grants).unwrap();
    m.check_grants(&grants[..2]).unwrap();
    assert!(m.check_grants(&grants[1..]).is_err());
    assert!(s.has_extensions() && s.has_contracts());

    for (index, field) in ["provides", "subscribes", "requires", "publishes"]
        .iter()
        .enumerate()
    {
        let mut value = bundle();
        value["services"] = json!({(*field): bundle()["services"][*field]});
        value["permissions"] = json!({"required":[grants[index]],"optional":[]});
        let manifest = read(&value).unwrap();
        assert!(manifest.services.unwrap().has_extensions());
        value.as_object_mut().unwrap().remove("actions");
        assert_eq!(read(&value).is_ok(), index < 2, "{field}");
    }
}

#[test]
fn schemas_are_enforced_at_both_ends_and_omit_values_in_errors() {
    let mut value = bundle();
    let s = read(&value).unwrap().services.unwrap();
    let service = &s.provides[0];
    service.validate_arguments(&json!({"text":"你好"})).unwrap();
    service.validate_result(&json!({"value":"Hello"})).unwrap();
    assert!(service.validate_arguments(&json!({})).is_err());
    let error = service
        .validate_result(&json!({"value":["私密消息"]}))
        .unwrap_err();
    assert!(!error.contains("私密消息"));
    assert!(s.publishes[0].validate_arguments(&json!({})).is_err());
    s.publishes[0]
        .validate_arguments(&json!({"result":true}))
        .unwrap();

    for (group, key) in [
        ("provides", "parameters"),
        ("provides", "returns"),
        ("publishes", "parameters"),
    ] {
        for invalid in [
            json!(null),
            json!(false),
            json!({"type":"array"}),
            json!({"type":"object","properties":{"arg":{"$ref":"https://example.invalid"}}}),
        ] {
            value["services"][group][0][key] = invalid;
            assert!(
                matches!(read(&value), Err(PluginError::Invalid(_))),
                "{key}"
            );
        }
        value["services"][group][0]
            .as_object_mut()
            .unwrap()
            .remove(key);
    }
    let s = read(&value).unwrap().services.unwrap();
    s.provides[0].validate_arguments(&json!({})).unwrap();
    s.provides[0].validate_result(&json!({"a":2})).unwrap();
    s.publishes[0]
        .validate_arguments(&json!({"b":null}))
        .unwrap();
    assert!(s.provides[0].validate_arguments(&json!(null)).is_err());
    assert!(s.provides[0].validate_result(&json!("")).is_err());
    assert!(s.publishes[0].validate_arguments(&json!([])).is_err());
    for (key, bad) in [
        (
            r#""text":{"type":"string"}"#,
            r#""text":null,"text":{"type":"string"}"#,
        ),
        (
            r#""value":{"type":"string"}"#,
            r#""value":null,"value":{"type":"string"}"#,
        ),
        (
            r#""required":["result"]"#,
            r#""required":[],"required":["result"]"#,
        ),
    ] {
        let raw = bundle().to_string();
        let duplicate = raw.replace(key, bad);
        assert_ne!(raw, duplicate);
        assert!(matches!(
            parse(&archive(duplicate.as_bytes())),
            Err(PluginError::Invalid(_))
        ));
    }
}

#[test]
fn declarations_are_named_versioned_unique_and_scoped_to_exact_permissions() {
    for group in ["provides", "requires", "publishes", "subscribes"] {
        for (field, bad) in [
            ("id", json!("../path")),
            ("id", json!("*")),
            ("name", json!(" ")),
            ("name", json!("短\n信")),
            ("version", json!("invalid")),
            ("version", json!(null)),
            ("unknown", json!(false)),
        ] {
            let mut value = bundle();
            value["services"][group][0][field] = bad;
            assert!(read(&value).is_err(), "{group} {field}");
        }
        let mut value = bundle();
        let mut duplicate = value["services"][group][0].clone();
        if duplicate.get("op").is_some() {
            duplicate["op"] = json!(4);
        }
        value["services"][group]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        assert!(read(&value).is_err(), "{group}");
    }
    for (path, bad) in [
        ("/services/provides/0/version", json!("^1.0")),
        ("/services/publishes/0/version", json!("1.0")),
        (
            "/services/requires/0",
            json!(["language.detect", "检测", "^1"]),
        ),
        ("/services/provides/0/op", json!(0)),
        ("/services/provides/0/op", json!(1)),
        ("/services/subscribes/0/op", json!(2)),
        ("/permissions/required/0", json!("provide:*")),
        ("/permissions/optional/1", json!("publish:message.sent")),
    ] {
        let mut value = bundle();
        *value.pointer_mut(path).unwrap() = bad;
        assert!(
            matches!(read(&value), Err(PluginError::Invalid(_))),
            "{path}"
        );
    }
    for key in [
        "provide:other",
        "require:other",
        "publish:other",
        "subscribe:other",
    ] {
        let mut value = bundle();
        value["permissions"]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!(key));
        assert!(
            matches!(read(&value), Err(PluginError::Invalid(_))),
            "{key}"
        );
    }
    let mut value = bundle();
    value["services"]["hooks"] = json!([{"event":"taskFinished","op":2}]);
    value["permissions"]["optional"]
        .as_array_mut()
        .unwrap()
        .push(json!("hook:taskFinished"));
    assert!(matches!(read(&value), Err(PluginError::Invalid(_))));
}

#[test]
fn device_capabilities_filter_wide_api_and_single_platform_packages_before_download() {
    let mut m = bundle();
    m["api"] = json!("^2");
    let mut common = read(&m).unwrap();
    common.platforms = vec!["windows".into(), "android".into()];
    let desktop = Manifest {
        platforms: vec!["windows".into()],
        ..common.clone()
    };
    let mobile = Manifest {
        platforms: vec!["android".into()],
        ..common.clone()
    };
    let releases = [&common, &desktop, &mobile].map(|manifest| Release {
        manifest,
        withdrawn: false,
    });
    for (platform, expected) in [("windows", 1), ("android", 2)] {
        let device = Device {
            platform,
            ..Device::CURRENT
        };
        assert_eq!(
            device.select_compatible(&common.id, &releases, None),
            Some(expected)
        );
        for restricted in [
            Device {
                api: "2.4.99",
                ..device
            },
            Device {
                permissions: &["provide:*"],
                ..device
            },
            Device {
                permissions: &["subscribe:*", "provide:other"],
                ..device
            },
        ] {
            assert_eq!(
                restricted.select_compatible(&common.id, &releases, None),
                None
            );
        }
        let explicit = Device {
            permissions: &["subscribe:message.sent", "provide:message.translate"],
            ..device
        };
        assert_eq!(
            explicit.select_compatible(&common.id, &releases, None),
            Some(expected)
        );
    }
}

#[test]
fn upgrade_preserves_caret_ranges_but_respects_exact_and_future_api_versions() {
    let mut old = serde_json::to_value(manifest()).unwrap();
    let current = Version::parse(API_VERSION).unwrap();
    let ranges = (0..=current.minor).map(|minor| format!("^2.{minor}"));
    for api in ranges.chain([format!("={API_VERSION}")]) {
        old["api"] = json!(api);
        let parsed = read(&old).unwrap();
        parsed.check_grants(&["host.info".into()]).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), old);
    }
    for api in ["=2.4.0", "~2.4.0", "^999"] {
        old["api"] = json!(api);
        assert!(
            matches!(read(&old), Err(PluginError::Incompatible(_))),
            "{api}"
        );
    }
    // 旧设备保留可用的最后一版，不能在已装同一版时反复建议更新。
    let mut fallback = manifest();
    fallback.api = "^2.4".to_owned();
    let mut candidate = read(&bundle()).unwrap();
    candidate.api = "^2".to_owned();
    candidate.version = "1.1.0".to_owned();
    let releases = [&fallback, &candidate].map(|manifest| Release {
        manifest,
        withdrawn: false,
    });
    let old = Device {
        api: "2.4.0",
        ..Device::CURRENT
    };
    assert_eq!(
        old.select_compatible(&fallback.id, &releases, None),
        Some(0)
    );
    let installed = Version::new(1, 0, 0);
    assert_eq!(
        old.select_compatible(&fallback.id, &releases, Some(&installed)),
        None
    );
    assert_eq!(
        Device::CURRENT.select_compatible(&fallback.id, &releases, Some(&installed)),
        Some(1)
    );
}

#[test]
fn older_packages_preserve_unknown_optional_permissions_without_acquiring_them() {
    let mut old = serde_json::to_value(manifest()).unwrap();
    old["api"] = json!("^2.3");
    old["services"] = json!({"hooks":[{"event":"beforeTool","op":2}]});
    old["permissions"]["optional"] = json!([
        "hook:beforeTool",
        "provide:test",
        "require:test",
        "publish:test",
        "subscribe:test",
        "files.share"
    ]);
    let m = read(&old).unwrap();
    m.check_grants(&["hook:beforeTool".into()]).unwrap();
    for key in m.permissions.optional.iter().skip(1) {
        assert!(m.check_grants(std::slice::from_ref(key)).is_err());
    }
    for field in ["provides", "requires", "publishes", "subscribes"] {
        assert!(serde_json::to_value(&m).unwrap()["services"]
            .get(field)
            .is_none());
        let mut empty = old.clone();
        empty["services"][field] = json!([]);
        for api in ["^2", "^2.4", ">=2.4.7, <3"] {
            empty["api"] = json!(api);
            assert!(
                matches!(read(&empty), Err(PluginError::Invalid(_))),
                "{api} {field}"
            );
        }
        empty["api"] = json!("^2.5");
        assert!(read(&empty).is_ok());
    }
}

#[test]
fn forwarding_files_requires_read_access_and_an_outgoing_contract() {
    let mut value = bundle();
    let extra = |value: &mut Value, category: &str, key: &str| {
        value["permissions"][category]
            .as_array_mut()
            .unwrap()
            .push(json!(key));
    };
    extra(&mut value, "optional", FILES_SHARE);
    assert!(read(&value).is_err());
    extra(&mut value, "optional", FILES_READ);
    let m = read(&value).unwrap();
    let mut grants = m.permissions.required.clone();
    grants.push(FILES_SHARE.into());
    assert!(matches!(
        m.check_grants(&grants),
        Err(PluginError::Denied(_))
    ));
    grants.push(FILES_READ.into());
    m.check_grants(&grants).unwrap();
    value["permissions"]["optional"] = json!([
        "require:language.detect",
        "publish:message.done",
        FILES_READ
    ]);
    extra(&mut value, "required", FILES_SHARE);
    assert!(read(&value).is_err());
    value["permissions"]["optional"]
        .as_array_mut()
        .unwrap()
        .pop();
    extra(&mut value, "required", FILES_READ);
    read(&value).unwrap();
    value["services"]["requires"] = json!([]);
    value["services"]["publishes"] = json!([]);
    value["permissions"]["optional"] = json!([]);
    assert!(read(&value).is_err());
}

#[test]
fn contract_buffer_reserves_ready_dependencies_and_longest_granted_entry() {
    let mut value = bundle();
    let m = read(&value).unwrap();
    let mut grants = m.permissions.required.clone();
    grants.push("require:language.detect".into());
    let body = json!({"id":"message.translate","arguments":{}});
    let settings = serde_json::Map::new();
    let min = crate::plugins::workflow::initial_input(
        &settings,
        None,
        &grants,
        body,
        Some(&["language.detect".into()]),
    )
    .unwrap();
    value["bufferBytes"] = json!(min.len());
    read(&value)
        .unwrap()
        .check_settings_size(&settings, &grants)
        .unwrap();
    value["bufferBytes"] = json!(min.len() - 1);
    assert!(matches!(
        read(&value)
            .unwrap()
            .check_settings_size(&settings, &grants),
        Err(PluginError::Limit(_))
    ));
}

#[test]
fn memory_options_need_a_granted_memory_service_and_never_turn_on_implicitly() {
    let old_device = Device {
        api: "2.4.0",
        ..Device::CURRENT
    };
    for option in [MEMORY_MANAGE, MEMORY_REFLECT, MEMORY_EXTERNAL] {
        let mut value = serde_json::to_value(manifest()).unwrap();
        value["api"] = json!("^2.3");
        value["permissions"]["optional"] = json!([option]);
        let mut reserved = read(&value).unwrap();
        reserved.check_grants(&[]).unwrap();
        assert!(reserved.check_grants(&[option.into()]).is_err());
        reserved.api = "=2.4.0".into();
        reserved.check_for(old_device).unwrap();
        assert!(!old_device.supports_permission(option, &reserved));
        value["api"] = json!("^2.5");
        assert!(read(&value).is_err());

        value["api"] = json!("^2.3");
        value["services"] = json!({"providers":[{"kind":"memory","op":2}]});
        value["permissions"]["optional"] = json!(["provider:memory", option]);
        let m = read(&value).unwrap();
        assert!(m.check_for(old_device).is_ok());
        assert!(!old_device.supports_permission(option, &m));
        m.check_grants(&[]).unwrap();
        m.check_grants(&["provider:memory".into()]).unwrap();
        m.check_grants(&["provider:memory".into(), option.into()])
            .unwrap();
        assert!(matches!(
            m.check_grants(&[option.into()]),
            Err(PluginError::Denied(_))
        ));

        value["permissions"] = json!({"required":[option],"optional":["provider:memory"]});
        assert!(read(&value).is_err());
        value["permissions"] = json!({"required":["provider:memory",option],"optional":[]});
        let required = read(&value).unwrap();
        required
            .check_grants(&required.permissions.required)
            .unwrap();
        assert!(matches!(
            required.check_for(old_device),
            Err(PluginError::Incompatible(_))
        ));
    }
}
