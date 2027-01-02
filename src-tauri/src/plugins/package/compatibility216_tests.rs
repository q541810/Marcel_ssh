//! 实际导入、设备索引和保存授权都按包内声明判断，不能从版本号或预留权限推断新能力。
use super::tests::{archive, manifest, zip};
use super::*;
use serde_json::{json, Value};
use zip::CompressionMethod;

const ENGINE: &str = "hook:agentEngine";
const OPERATIONS: [&str; 5] = [
    "objects.current",
    "objects.list",
    "objects.open",
    "objects.create",
    "task.context",
];

fn bundle(services: Value, required: &[&str], optional: &[&str]) -> Value {
    let mut m = serde_json::to_value(manifest()).unwrap();
    m["services"] = services;
    m["permissions"] = json!({"required":required,"optional":optional});
    m
}

fn read(value: &Value) -> Result<Manifest> {
    let bytes = archive(&serde_json::to_vec(value).unwrap());
    Ok(parse(&bytes)?.manifest)
}

#[track_caller]
fn needs_216(m: &Manifest, permission: Option<&str>) {
    let mut candidate = m.clone();
    candidate.api = "^2".into();
    candidate.platforms = vec!["windows".into(), "android".into()];
    candidate.version = "1.1.0".into();
    let mut fallback = manifest();
    fallback.platforms = candidate.platforms.clone();
    let releases = [&fallback, &candidate].map(|manifest| Release {
        manifest,
        withdrawn: false,
    });
    for platform in ["windows", "android"] {
        let device = Device {
            platform,
            api: "2.16.0",
            ..Device::CURRENT
        };
        let old = Device {
            api: "2.15.99",
            ..device
        };
        assert!(matches!(
            candidate.check_for(old),
            Err(PluginError::Incompatible(_))
        ));
        assert_eq!(old.select_compatible(&m.id, &releases, None), Some(0));
        assert_eq!(device.select_compatible(&m.id, &releases, None), Some(1));
        if let Some(key) = permission {
            assert!(device.supports_permission(key, &candidate));
            assert!(!old.supports_permission(key, &candidate));
            let limited = Device {
                permissions: &["hook:*", NETWORK_ALL],
                ..device
            };
            assert!(!limited.supports_permission(key, &candidate));
        }
    }
}

#[test]
fn resource_combinations_are_unordered_but_each_needs_its_own_permission() {
    for (resources, keys) in [
        (json!(["credentials"]), vec![CREDENTIALS_LOCAL]),
        (
            json!(["credentials", "network"]),
            vec![CREDENTIALS_LOCAL, NETWORK_REQUEST],
        ),
        (
            json!(["responseHeaders", "network"]),
            vec![NETWORK_RESPONSE_HEADERS, NETWORK_REQUEST],
        ),
        (
            json!(["network", "responseHeaders", "credentials"]),
            vec![NETWORK_RESPONSE_HEADERS, CREDENTIALS_LOCAL, NETWORK_REQUEST],
        ),
    ] {
        for group in ["required", "optional"] {
            let mut value = bundle(json!({"resources":resources}), &[], &[]);
            value["permissions"][group] = json!(keys);
            let parsed = read(&value).unwrap();
            needs_216(&parsed, Some(keys[0]));
            let services = parsed.services.as_ref().unwrap();
            assert_eq!(services.requests_network(), keys.contains(&NETWORK_REQUEST));
            assert_eq!(
                serde_json::to_value(services).unwrap()["resources"],
                resources
            );
            let grants: Vec<_> = keys.iter().map(|key| key.to_string()).collect();
            parsed.check_grants(&grants).unwrap();
            assert_eq!(parsed.check_grants(&[]).is_ok(), group == "optional");
            for index in 0..keys.len() {
                let mut missing = value.clone();
                missing["permissions"][group]
                    .as_array_mut()
                    .unwrap()
                    .remove(index);
                assert!(read(&missing).is_err());
            }
        }
    }
    for resources in [
        json!(["responseHeaders"]),
        json!(["credentials", "responseHeaders"]),
        json!(["credentials", "credentials"]),
        json!(["network", "responseHeaders", "responseHeaders"]),
        json!(["credentials", "network", "network"]),
        json!(["network", "unknown"]),
    ] {
        let value = bundle(
            json!({"resources":resources}),
            &[],
            &[NETWORK_REQUEST, NETWORK_RESPONSE_HEADERS, CREDENTIALS_LOCAL],
        );
        assert!(matches!(read(&value), Err(PluginError::Invalid(_))));
    }
}

#[test]
fn named_and_live_models_still_need_network_request_as_a_required_permission() {
    let mut value = bundle(
        json!({
            "resources":["credentials","responseHeaders","network"],
            "catalog":{"op":2,"models":true,"live":true},
            "modelProviders":[{"id":"first","name":"静态","route":"$network",
                "modelsOp":3,"requestOp":4,"eventOp":5}]
        }),
        &[MODEL_PROVIDER, NETWORK_REQUEST, CATALOG_PUBLISH],
        &[CREDENTIALS_LOCAL, NETWORK_RESPONSE_HEADERS],
    );
    let catalog = Contributions::parse(json!({"modelProviders":[{
        "id":"second","name":"动态","route":"$network","modelsOp":6,"requestOp":7,"eventOp":8
    }]}))
    .unwrap();
    let m = read(&value).unwrap();
    needs_216(&m, Some(NETWORK_RESPONSE_HEADERS));
    catalog.check_routes(&m.permissions.required).unwrap();
    assert!(catalog.check_routes(&m.permissions.optional).is_err());
    let merged = catalog.merge(m).unwrap();
    merged.check_grants(&merged.permissions.required).unwrap();
    let s = merged.services.unwrap();
    assert_eq!(s.model_providers.len(), 2);
    for provider in &s.model_providers {
        assert!(provider.uses_network());
        assert!(provider.route(&s).is_none());
        assert_eq!(provider.network_provider().auth, ModelAuth::None);
    }
    value["permissions"] = json!({
        "required":[MODEL_PROVIDER,CATALOG_PUBLISH],
        "optional":[NETWORK_REQUEST,CREDENTIALS_LOCAL,NETWORK_RESPONSE_HEADERS]
    });
    let mut static_only = value.clone();
    static_only["services"]
        .as_object_mut()
        .unwrap()
        .remove("catalog");
    static_only["permissions"]["required"] = json!([MODEL_PROVIDER]);
    assert!(read(&static_only).is_err());
    value["services"]
        .as_object_mut()
        .unwrap()
        .remove("modelProviders");
    assert!(read(&value).is_err());
}

#[test]
fn independent_engine_is_an_explicit_profile_hook_not_a_model_or_text_permission() {
    let mut value = bundle(
        json!({"hooks":[{"event":"agentEngine","op":2}],"independentEngine":true}),
        &[],
        &[ENGINE],
    );
    value["actions"] = json!([]);
    let parsed = read(&value).unwrap();
    needs_216(&parsed, None);
    let s = parsed.services.as_ref().unwrap();
    assert!(s.independent_engine && s.hooks[0].event.profile_only());
    assert!(s.engine_tools.is_empty());
    assert_eq!(serde_json::to_value(s).unwrap()["independentEngine"], true);
    parsed.check_grants(&[]).unwrap();
    parsed.check_grants(&[ENGINE.into()]).unwrap();
    assert!(!Device::CURRENT.supports_permission(ENGINE_TOOL_RESULTS, &parsed));
    value["services"]["hooks"][0]["event"] = json!("agentDriver");
    value["permissions"]["optional"] = json!(["hook:agentDriver"]);
    assert!(matches!(read(&value), Err(PluginError::Invalid(_))));
}

#[test]
fn engine_results_need_an_engine_grant_and_distinct_explicit_tool_names() {
    let mut value = bundle(
        json!({"hooks":[{"event":"agentEngine","op":2}],
            "engineTools":["job_list","mcp__local__index","plugin:demo.other:find"]}),
        &[],
        &[ENGINE, ENGINE_TOOL_RESULTS],
    );
    let parsed = read(&value).unwrap();
    needs_216(&parsed, Some(ENGINE_TOOL_RESULTS));
    let s = parsed.services.as_ref().unwrap();
    assert!(!s.independent_engine);
    assert_eq!(
        serde_json::to_value(s).unwrap()["engineTools"],
        value["services"]["engineTools"]
    );
    parsed.check_grants(&[ENGINE.into()]).unwrap();
    parsed.check_grants(&parsed.permissions.optional).unwrap();
    assert!(parsed.check_grants(&[ENGINE_TOOL_RESULTS.into()]).is_err());
    assert!(!Device {
        permissions: &[ENGINE_TOOL_RESULTS],
        ..Device::CURRENT
    }
    .supports_permission(ENGINE_TOOL_RESULTS, &parsed));
    for tools in [
        json!(["job_list", "job_list"]),
        json!(["plugin:demo.other:find", "plugin:demo.other:find"]),
        json!(["*"]),
        json!(["job_*"]),
        json!(["plugin:id:*"]),
        json!(["plugin::find"]),
        json!(["plugin:id:find:alias"]),
        json!(["job list"]),
        json!([""]),
        json!([null]),
    ] {
        let mut invalid = value.clone();
        invalid["services"]["engineTools"] = tools;
        assert!(matches!(read(&invalid), Err(PluginError::Invalid(_))));
    }
    value["permissions"] = json!({"required":[ENGINE],"optional":[]});
    assert!(read(&value).is_err());
    value["permissions"] = json!({"required":[ENGINE_TOOL_RESULTS],"optional":[ENGINE]});
    assert!(read(&value).is_err());
    value["permissions"] = json!({"required":[ENGINE,ENGINE_TOOL_RESULTS],"optional":[]});
    let required = read(&value).unwrap();
    required
        .check_grants(&required.permissions.required)
        .unwrap();
    value["services"]["hooks"][0]["event"] = json!("agentDriver");
    value["permissions"] =
        json!({"required":["hook:agentDriver"],"optional":[ENGINE_TOOL_RESULTS]});
    assert!(matches!(read(&value), Err(PluginError::Invalid(_))));
}

#[test]
fn conversation_operations_need_individual_invocations_on_both_platforms() {
    for operation in OPERATIONS {
        let permission = format!("invoke:{operation}");
        let mut value = bundle(json!({"hostOperations":[operation]}), &[], &[&permission]);
        let parsed = read(&value).unwrap();
        let mut pinned = value.clone();
        pinned["api"] = json!("~2.15");
        assert!(matches!(read(&pinned), Err(PluginError::Incompatible(_))));
        assert!(conversation_operation(operation));
        needs_216(&parsed, Some(&permission));
        parsed.check_grants(&[]).unwrap();
        parsed.check_grants(&parsed.permissions.optional).unwrap();
        value["permissions"] = json!({"required":[permission],"optional":[]});
        let required = read(&value).unwrap();
        assert!(required.check_grants(&[]).is_err());
        required
            .check_grants(&required.permissions.required)
            .unwrap();
        for wrong in [
            format!("host:{operation}"),
            "invoke:*".into(),
            "invoke:chat.create".into(),
        ] {
            value["permissions"] = json!({"required":[],"optional":[wrong]});
            assert!(matches!(read(&value), Err(PluginError::Invalid(_))));
        }
    }
}

#[test]
fn old_permissions_stay_inert_after_upgrade_and_dynamic_registration() {
    let mut value = bundle(
        json!({"resources":["network"],"hostOperations":["task.status"],
            "hooks":[{"event":"agentEngine","op":2}],"catalog":{"op":3}}),
        &[
            NETWORK_REQUEST,
            "invoke:task.status",
            ENGINE,
            ENGINE_USER_TEXT,
            ENGINE_REPLY_TEXT,
            CATALOG_PUBLISH,
        ],
        &[
            CREDENTIALS_LOCAL,
            NETWORK_RESPONSE_HEADERS,
            ENGINE_TOOL_RESULTS,
        ],
    );
    for op in OPERATIONS {
        value["permissions"]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!(format!("invoke:{op}")));
    }
    value["api"] = json!("^2.14");
    let m = read(&value).unwrap();
    for api in ["2.14.0", "2.15.0"] {
        m.check_for(Device {
            api,
            ..Device::CURRENT
        })
        .unwrap();
    }
    let addition = Contributions::parse(json!({"tools":[{
        "id":"tool","name":"工具","description":"查询","parameters":{"type":"object"},"op":4
    }]}))
    .unwrap();
    for parsed in [m.clone(), addition.merge(m).unwrap()] {
        parsed.check_grants(&parsed.permissions.required).unwrap();
        for key in value["permissions"]["optional"].as_array().unwrap() {
            let key = key.as_str().unwrap();
            assert!(!Device::CURRENT.supports_permission(key, &parsed));
            let mut grants = parsed.permissions.required.clone();
            grants.push(key.into());
            assert!(matches!(
                parsed.check_grants(&grants),
                Err(PluginError::Denied(_))
            ));
            let mut required = parsed.clone();
            required.permissions.optional.retain(|p| p != key);
            required.permissions.required = grants;
            assert!(required.check().is_err());
        }
        let saved = serde_json::to_value(parsed).unwrap();
        assert!(saved["services"].get("independentEngine").is_none());
        assert!(saved["services"].get("engineTools").is_none());
    }
    for change in [
        json!({"resources":["credentials"]}),
        json!({"engineTools":["job_list"]}),
        json!({"independentEngine":true}),
        json!({"hostOperations":["task.context"]}),
    ] {
        assert!(Contributions::parse(change).is_err());
    }
}

#[test]
fn archives_guard_defaults_that_disappear_from_normalized_manifests() {
    for (key, default) in [
        ("independentEngine", json!(false)),
        ("engineTools", json!([])),
    ] {
        let mut value = bundle(json!({}), &[], &[]);
        value["services"][key] = default;
        value["api"] = json!(">=2.15.1, <3");
        assert!(matches!(read(&value), Err(PluginError::Invalid(_))));
        value["api"] = json!("^2.16");
        let normalized = read(&value).unwrap();
        assert!(serde_json::to_value(normalized).unwrap()["services"]
            .get(key)
            .is_none());
        for invalid in [json!(null), json!(1), json!("false")] {
            value["services"][key] = invalid;
            assert!(read(&value).is_err());
        }
    }
    let mut value = bundle(
        json!({"hooks":[{"event":"agentEngine","op":2}],"independentEngine":true,
            "engineTools":["plugin:demo.echo:check"],"resources":["credentials","network"],
            "hostOperations":["objects.current"]}),
        &[ENGINE, ENGINE_TOOL_RESULTS],
        &["invoke:objects.current", NETWORK_REQUEST, CREDENTIALS_LOCAL],
    );
    let source = b"export function run() { return 'ok' }";
    value["runtime"] = json!(RUNTIME_JS);
    value["moduleSha256"] = json!(digest(source));
    let bytes = zip(
        &[
            ("manifest.json", &serde_json::to_vec(&value).unwrap()),
            (JS_MAIN, source),
        ],
        CompressionMethod::Deflated,
    );
    let parsed = parse(&bytes).unwrap().manifest;
    assert_eq!(read_ui_manifest(&bytes).unwrap(), parsed);
    parsed.check_grants(&parsed.permissions.required).unwrap();
    needs_216(&parsed, Some(ENGINE_TOOL_RESULTS));
}
