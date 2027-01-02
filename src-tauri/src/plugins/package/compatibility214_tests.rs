//! 兼容索引和实际导入都看外层包的声明，不能仅凭权限名或版本范围推断功能。
use super::tests::{archive, manifest, zip};
use super::*;
use serde_json::{json, Value};
use zip::CompressionMethod;

fn base() -> Value {
    let mut value = serde_json::to_value(manifest()).unwrap();
    value["api"] = json!("^2");
    value["services"] = json!({});
    value
}

fn read(value: &Value) -> Result<Manifest> {
    let bytes = if value["runtime"] == RUNTIME_JS {
        let source = b"export function run() { return 'ok' }";
        let mut js = value.clone();
        js["moduleSha256"] = json!(digest(source));
        zip(
            &[
                ("manifest.json", &serde_json::to_vec(&js).unwrap()),
                (JS_MAIN, source),
            ],
            CompressionMethod::Deflated,
        )
    } else {
        archive(&serde_json::to_vec(value).unwrap())
    };
    Ok(parse(&bytes)?.manifest)
}

#[track_caller]
fn needs_214(m: &Manifest, key: &str) {
    assert!(m.needs_modules_214());
    let mut current = m.clone();
    current.platforms = vec!["windows".into(), "android".into()];
    current.version = "1.1.0".into();
    let mut fallback = manifest();
    fallback.platforms = current.platforms.clone();
    let releases = [&fallback, &current].map(|manifest| Release {
        manifest,
        withdrawn: false,
    });
    for platform in ["windows", "android"] {
        let device = Device {
            platform,
            api: "2.14.0",
            ..Device::CURRENT
        };
        let old = Device {
            api: "2.13.99",
            ..device
        };
        assert!(device.supports_permission(key, &current));
        assert!(!old.supports_permission(key, &current));
        assert!(matches!(
            current.check_for(old),
            Err(PluginError::Incompatible(_))
        ));
        assert_eq!(old.select_compatible(&m.id, &releases, None), Some(0));
        assert_eq!(device.select_compatible(&m.id, &releases, None), Some(1));
        let limited = Device {
            permissions: &[],
            ..device
        };
        assert!(!limited.supports_permission(key, &current));
        let expected = usize::from(current.permissions.required.is_empty());
        assert_eq!(
            limited.select_compatible(&m.id, &releases, None),
            Some(expected)
        );
    }
}

#[test]
fn around_needs_explicit_point_permissions_and_both_object_schemas() {
    let mut publisher = base();
    publisher["permissions"]["optional"] = json!(["point:lookup", "require:original"]);
    publisher["services"] = json!({
        "requires":[{"id":"original", "name":"原查询", "version":"^1"}],
        "publishes":[{
            "id":"lookup", "name":"查询", "version":"1.0.0", "dispatch":"around",
            "parameters":{"type":"object", "required":["query"]},
            "returns":{"type":"object", "required":["answer"]}
        }]
    });
    let parsed = read(&publisher).unwrap();
    needs_214(&parsed, "point:lookup");
    parsed.check_grants(&parsed.permissions.optional).unwrap();
    let point = &parsed.services.as_ref().unwrap().publishes[0];
    assert_eq!(point.dispatch, Some(EventDispatch::Around));
    assert_eq!(serde_json::to_value(point).unwrap()["dispatch"], "around");
    assert_eq!(point.permission(), "point:lookup");
    assert!(point.validate_arguments(&json!({})).is_err());
    assert!(point.validate_result(&json!({})).is_err());
    point.validate_arguments(&json!({"query":"A"})).unwrap();
    point.validate_result(&json!({"answer":"B"})).unwrap();
    for key in ["parameters", "returns"] {
        let mut invalid = publisher.clone();
        invalid["services"]["publishes"][0]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(read(&invalid).is_err());
        for schema in [
            json!(null),
            json!({"type":"array"}),
            json!({"type":"object", "$ref":"x"}),
        ] {
            invalid["services"]["publishes"][0][key] = schema;
            assert!(read(&invalid).is_err());
        }
    }
    publisher["permissions"]["optional"][0] = json!("publish:lookup");
    assert!(read(&publisher).is_err());

    let mut subscriber = base();
    subscriber["services"]["subscribes"] = json!([{
        "id":"lookup", "name":"查询", "version":"^1", "dispatch":"around", "op":2
    }]);
    subscriber["permissions"]["required"] = json!(["respond:lookup"]);
    let parsed = read(&subscriber).unwrap();
    needs_214(&parsed, "respond:lookup");
    assert!(parsed.check_grants(&[]).is_err());
    parsed.check_grants(&parsed.permissions.required).unwrap();
    let item = &parsed.services.as_ref().unwrap().subscribes[0];
    assert_eq!(item.dispatch, Some(EventDispatch::Around));
    assert_eq!(item.permission(), "respond:lookup");
    subscriber["permissions"]["required"] = json!(["subscribe:lookup"]);
    assert!(read(&subscriber).is_err());
}

#[test]
fn external_code_requires_javascript_services_and_a_required_grant() {
    let mut value = base();
    value["runtime"] = json!(RUNTIME_JS);
    value["permissions"]["required"] = json!([CODE_EXECUTE]);
    for features in [
        json!([JS_EXTERNAL]),
        json!([JS_EXTERNAL, JS_COMPAT]),
        json!([JS_COMPAT, JS_EXTERNAL]),
    ] {
        value["runtimeFeatures"] = features.clone();
        let parsed = read(&value).unwrap();
        needs_214(&parsed, CODE_EXECUTE);
        assert!(parsed.js_external());
        assert_eq!(parsed.js_compat(), features.as_array().unwrap().len() == 2);
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["runtimeFeatures"],
            features
        );
        parsed.check_grants(&parsed.permissions.required).unwrap();
        assert!(parsed.check_grants(&[]).is_err());
    }
    for bad in [
        json!([JS_EXTERNAL, JS_EXTERNAL]),
        json!([JS_EXTERNAL, "js.future"]),
        json!([JS_COMPAT]),
    ] {
        value["runtimeFeatures"] = bad;
        assert!(read(&value).is_err());
    }
    value["runtimeFeatures"] = json!([JS_EXTERNAL]);
    let mut no_services = value.clone();
    no_services.as_object_mut().unwrap().remove("services");
    assert!(read(&no_services).is_err());
    value["runtime"] = json!(RUNTIME_WASM);
    assert!(read(&value).is_err());
    value["runtime"] = json!(RUNTIME_JS);
    value["permissions"]["required"] = json!([]);
    assert!(read(&value).is_err());
    value["permissions"]["optional"] = json!([CODE_EXECUTE]);
    assert!(read(&value).is_err());
}

#[test]
fn network_is_an_explicit_resource_request_not_a_route_wildcard() {
    let mut value = base();
    value["services"]["resources"] = json!(["network"]);
    assert!(read(&value).is_err());
    for group in ["required", "optional"] {
        value["permissions"] = json!({"required":[], "optional":[]});
        value["permissions"][group] = json!([NETWORK_REQUEST]);
        let parsed = read(&value).unwrap();
        needs_214(&parsed, NETWORK_REQUEST);
        assert_eq!(parsed.check_grants(&[]).is_ok(), group == "optional");
        parsed.check_grants(&[NETWORK_REQUEST.into()]).unwrap();
        assert!(parsed
            .check_grants(&[NETWORK_REQUEST.into(), "network:*".into()])
            .is_err());
        let routes_only = Device {
            permissions: &[NETWORK_ALL],
            ..Device::CURRENT
        };
        assert!(!routes_only.supports_permission(NETWORK_REQUEST, &parsed));
    }
    for resources in [
        json!(["network", "network"]),
        json!(["filesystem"]),
        json!(["network", "x"]),
        json!(null),
        json!([{}]),
    ] {
        value["services"]["resources"] = resources;
        assert!(read(&value).is_err());
    }
    value["services"]["resources"] = json!([]);
    value["api"] = json!(">=2.13.1, <3");
    assert!(matches!(read(&value), Err(PluginError::Invalid(_))));
    value["api"] = json!("^2.14");
    let parsed = read(&value).unwrap();
    assert!(!parsed.needs_modules_214());
    assert!(serde_json::to_value(parsed).unwrap()["services"]
        .get("resources")
        .is_none());
}

#[test]
fn reserved_optional_permissions_never_turn_into_grants_on_upgrade() {
    let mut value = base();
    value["api"] = json!("^2.13");
    value["permissions"]["optional"] = json!([NETWORK_REQUEST, CODE_EXECUTE]);
    for runtime in [RUNTIME_WASM, RUNTIME_JS] {
        value["runtime"] = json!(runtime);
        let parsed = read(&value).unwrap();
        assert!(!parsed.needs_modules_214());
        assert!(!parsed.js_external());
        parsed.check_grants(&[]).unwrap();
        for key in &parsed.permissions.optional {
            assert!(!Device::CURRENT.supports_permission(key, &parsed));
            assert!(matches!(
                parsed.check_grants(std::slice::from_ref(key)),
                Err(PluginError::Denied(_))
            ));
            let mut invalid = parsed.clone();
            invalid.permissions.required = vec![key.clone()];
            invalid.permissions.optional.clear();
            assert!(invalid.check().is_err());
        }
        let saved = serde_json::to_value(&parsed).unwrap();
        assert!(saved.get("runtimeFeatures").is_none());
        assert!(saved["services"].get("resources").is_none());
        let old = Device {
            api: "2.13.0",
            ..Device::CURRENT
        };
        parsed.check_for(old).unwrap();
        let mut exact = parsed;
        exact.api = "=2.13.0".into();
        exact.check_for(old).unwrap();
        assert!(exact.check().is_err());
    }
}

#[test]
fn network_model_is_explicit_anonymous_and_never_a_legacy_catalog_target() {
    let mut value = base();
    value["permissions"]["required"] = json!([MODEL_PROVIDER, NETWORK_REQUEST]);
    value["services"]["modelProviders"] = json!([{
        "id":"dynamic", "name":"按需模型", "route":"$network",
        "modelsOp":2, "requestOp":3, "eventOp":4, "streamFormat":"ndjson"
    }]);
    assert!(read(&value).is_err());
    value["services"]["resources"] = json!(["network"]);
    let parsed = read(&value).unwrap();
    needs_214(&parsed, NETWORK_REQUEST);
    let mut optional = value.clone();
    optional["permissions"] = json!({"required":[MODEL_PROVIDER], "optional":[NETWORK_REQUEST]});
    assert!(read(&optional).is_err());
    let mut duplicate_op = value.clone();
    duplicate_op["services"]["modelProviders"][0]["eventOp"] = json!(1);
    assert!(read(&duplicate_op).is_err());

    value["permissions"]["required"] = json!([MODEL_PROVIDER, NETWORK_REQUEST, CATALOG_PUBLISH]);
    value["services"]["catalog"] = json!({"op":5, "models":true});
    assert!(read(&value).is_err());
    value["permissions"]["optional"] = json!(["network:network"]);
    value["permissions"]["required"] = json!([
        MODEL_PROVIDER,
        NETWORK_REQUEST,
        CATALOG_PUBLISH,
        ACCOUNT_USE
    ]);
    value["services"]["accounts"] = json!({});
    value["services"]["routes"] = json!([{
        "id":"network", "name":"原路由", "method":"POST",
        "endpoint":"https://example.invalid/chat", "useAccount":true
    }]);
    let package = read(&value).unwrap();
    let services = package.services.as_ref().unwrap();
    let provider = &services.model_providers[0];
    assert!(provider.uses_network());
    assert!(provider.route(services).is_none());
    assert_eq!(
        provider.network_provider(),
        ModelProvider {
            endpoint: String::new(),
            auth: ModelAuth::None,
            models_op: 2,
            request_op: 3,
            event_op: 4,
            stream_format: Some(ModelStreamFormat::Ndjson),
        }
    );

    let catalog = |route: &str| {
        Contributions::parse(json!({"modelProviders":[{
            "id":"discovered", "name":"动态目录", "route":route,
            "modelsOp":6, "requestOp":7, "eventOp":8
        }]}))
        .unwrap()
    };
    let invalid = catalog("$network");
    assert!(matches!(
        invalid.check_routes(&[NETWORK_REQUEST.into(), "network:$network".into()]),
        Err(PluginError::Invalid(_))
    ));
    assert!(invalid.merge(package.clone()).is_err());
    let fixed = catalog("network");
    fixed.check_routes(&["network:network".into()]).unwrap();
    let merged = fixed.merge(package).unwrap();
    let services = merged.services.as_ref().unwrap();
    let provider = &services.model_providers[1];
    assert!(!provider.uses_network());
    let resolved = provider.resolve(provider.route(services).unwrap());
    assert_eq!(resolved.endpoint, "https://example.invalid/chat");
    assert_eq!(resolved.auth, ModelAuth::Account);
}
