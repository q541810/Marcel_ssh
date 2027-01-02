use serde_json::{json, Value};

use super::tests::{archive, manifest, provider_manifest};
use super::*;

fn bundle() -> Value {
    let mut m = serde_json::to_value(manifest()).unwrap();
    m.as_object_mut().unwrap().remove("actions");
    m["api"] = json!("^2.3");
    m["permissions"] = json!({
        "required":["tool:lookup","provider:memory"],
        "optional":["hook:beforeTool","files.read","files.write"]
    });
    m["services"] = json!({
        "tools":[{"id":"lookup", "name":"查数据", "description":"查询资料",
            "parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}, "op":10}],
        "providers":[{"kind":"memory","op":11}],
        "hooks":[{"event":"beforeTool","op":12}]
    });
    m
}

fn read(json: &Value) -> Result<Manifest> {
    Ok(parse(&archive(json.to_string().as_bytes()))?.manifest)
}

#[test]
fn nested_calls_and_chains_require_211_and_are_intersected_with_actual_declarations() {
    for mut item in [
        json!({"callTools":["search_files","plugin:example.reviewer:check"]}),
        json!({"chainTools":["search_files","web_search","http_get","job_list"],"hooks":[{"event":"toolChain","op":12}]}),
    ] {
        let calls = item.get("callTools").is_some();
        let mut input = bundle();
        input["api"] = json!("^2");
        input["services"].as_object_mut().unwrap().remove("hooks");
        input["services"]
            .as_object_mut()
            .unwrap()
            .append(item.as_object_mut().unwrap());
        input["permissions"]["optional"] = if calls {
            json!([
                "invoke:tool.search_files",
                "invoke:tool.plugin:example.reviewer:check"
            ])
        } else {
            json!(["hook:toolChain"])
        };
        input["platforms"] = json!(["windows", "android"]);
        let mut parsed = read(&input).unwrap();
        parsed.check_grants(&parsed.permissions.required).unwrap();
        let mut grants = parsed.permissions.required.clone();
        grants.extend(parsed.permissions.optional.clone());
        parsed.check_grants(&grants).unwrap();
        parsed
            .permissions
            .optional
            .push("invoke:tool.system_info".into());
        grants.push("invoke:tool.system_info".into());
        assert!(parsed.check_grants(&grants).is_err());
        for platform in ["windows", "android"] {
            let old = Device {
                api: "2.10.99",
                platform,
                ..Device::CURRENT
            };
            assert!(matches!(
                parsed.check_for(old),
                Err(PluginError::Incompatible(_))
            ));
            assert!(parsed
                .check_for(Device {
                    platform,
                    ..Device::CURRENT
                })
                .is_ok());
        }
    }
}

#[test]
fn invocation_and_chain_targets_cannot_silently_expand_access() {
    let mut input = bundle();
    input["api"] = json!("^2.11");
    input["services"].as_object_mut().unwrap().remove("hooks");
    let itself = format!("plugin:{}:lookup", input["id"].as_str().unwrap());
    for name in [
        "*",
        "bash",
        "local_bash",
        "write_file",
        "plugin:foo",
        "plugin:foo:*",
        &itself,
    ] {
        input["services"]["callTools"] = json!([name]);
        input["permissions"]["optional"] = json!([format!("invoke:tool.{name}")]);
        assert!(read(&input).is_err(), "{name}");
    }
    input["services"]["callTools"] = json!(["job_list"]);
    input["permissions"]["optional"] = json!(["invoke:tool.web_search"]);
    assert!(read(&input).is_err());
    input["permissions"]["optional"] = json!(["invoke:tool.job_list"]);
    input["services"]["callTools"] = json!(["job_list", "job_list"]);
    assert!(read(&input).is_err());
    input["services"]
        .as_object_mut()
        .unwrap()
        .remove("callTools");
    input["permissions"]["optional"] = json!(["hook:toolChain"]);
    input["services"]["hooks"] = json!([{"event":"toolChain","op":12}]);
    for names in [
        json!([]),
        json!(["*"]),
        json!(["read_file"]),
        json!(["job_list", "job_list"]),
    ] {
        input["services"]["chainTools"] = names;
        assert!(read(&input).is_err());
    }
    let original = bundle();
    for field in ["callTools", "chainTools", "stores", "storeImports"] {
        let mut old = original.clone();
        old["services"][field] = json!([]);
        assert!(read(&old).is_err());
        old["api"] = json!("^2.11");
        let compact = serde_json::to_value(read(&old).unwrap()).unwrap();
        assert!(compact["services"].get(field).is_none());
    }
}

#[test]
fn tool_replacements_require_the_exact_permission_and_actual_device_support() {
    assert_eq!(
        ProviderKind::TOOL_REPLACEMENTS,
        ProviderKind::ALL
            .into_iter()
            .filter(|p| p.replaced_tool().is_some())
            .collect::<Vec<_>>()
    );
    for &kind in ProviderKind::TOOL_REPLACEMENTS {
        let permission = format!("provider:{}", kind.as_str());
        let mut value = bundle();
        value["api"] = json!("^2");
        value["services"] = json!({"providers":[{"kind":kind,"op":2}]});
        value["permissions"] = json!({"required":[],"optional":[permission]});
        let mut package = read(&value).unwrap();
        package.check_grants(&[]).unwrap();
        package
            .check_grants(std::slice::from_ref(&permission))
            .unwrap();
        package.platforms = vec!["android".into(), "windows".into()];
        package.version = "2.0.0".into();
        let mut old = manifest();
        old.platforms = package.platforms.clone();
        let releases = [&old, &package].map(|manifest| Release {
            manifest,
            withdrawn: false,
        });
        for platform in ["windows", "android"] {
            let current = Device {
                platform,
                ..Device::CURRENT
            };
            let previous = Device {
                api: "2.9.99",
                ..current
            };
            assert!(matches!(
                package.check_for(previous),
                Err(PluginError::Incompatible(_))
            ));
            assert_eq!(
                previous.select_compatible(&package.id, &releases, None),
                Some(0)
            );
            assert_eq!(
                current.select_compatible(&package.id, &releases, None),
                Some(1)
            );
        }
        value["permissions"]["optional"] = json!(["provider:webSearch"]);
        assert!(read(&value).is_err());
    }
    for denied in [
        "tool.bash",
        "tool.edit_file",
        "tool.local_bash",
        "tool.*",
        "tool.read_history",
    ] {
        let mut value = bundle();
        value["services"] = json!({"providers":[{"kind":denied,"op":2}]});
        value["permissions"] = json!({"required":[format!("provider:{denied}")],"optional":[]});
        assert!(read(&value).is_err());
    }
}

#[test]
fn api_28_blocks_new_features_on_old_hosts_even_with_a_broad_range_and_optional_permissions() {
    let mut features = vec![
        (
            "invoke:model.ask".to_owned(),
            json!({"hostOperations":["model.ask"]}),
        ),
        ("output.share".to_owned(), json!({"shareOutput":true})),
    ];
    for event in HookEvent::ALL.into_iter().filter(|e| e.needs_28()) {
        let mut patch = json!({"hooks":[{"event":event,"op":2}]});
        if event == HookEvent::ToolOutput {
            patch["outputTools"] = json!(["job_list", "plugin:example.provider:lookup"]);
        }
        features.push((format!("hook:{}", event.as_str()), patch));
    }
    for (permission, patch) in features {
        let mut value = bundle();
        value["api"] = json!("^2");
        value["services"].as_object_mut().unwrap().remove("hooks");
        value["services"]
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        value["permissions"]["optional"] = json!([permission]);
        let mut current = read(&value).unwrap_or_else(|error| panic!("{permission}: {error:?}"));
        let mut granted = current.permissions.required.clone();
        granted.push(permission.clone());
        current.check_grants(&granted).unwrap();
        current.platforms = vec!["android".into(), "windows".into()];
        let releases = [Release {
            manifest: &current,
            withdrawn: false,
        }];
        for platform in ["android", "windows"] {
            let device = Device {
                platform,
                ..Device::CURRENT
            };
            assert_eq!(
                device.select_compatible(&current.id, &releases, None),
                Some(0),
                "{permission}"
            );
            let old = Device {
                api: "2.7.99",
                ..device
            };
            assert_eq!(
                old.select_compatible(&current.id, &releases, None),
                None,
                "{permission}"
            );
        }
        let mut reserved = manifest();
        reserved.permissions.optional.push(permission.clone());
        reserved.check().unwrap();
        assert!(reserved.check_grants(&[permission]).is_err());
    }
}

#[test]
fn active_operations_and_shared_output_require_explicit_scopes() {
    let mut value = bundle();
    value["services"]["hostOperations"] = json!(["model.ask"]);
    assert!(read(&value).is_err());
    value["permissions"]["optional"] = json!(["hook:beforeTool", "invoke:model.ask"]);
    read(&value).unwrap();
    for ops in [
        json!(["model.ask", "model.ask"]),
        json!(["*"]),
        json!(["unknown"]),
    ] {
        value["services"]["hostOperations"] = ops;
        assert!(read(&value).is_err());
    }
    let mut value = bundle();
    value["services"]["shareOutput"] = json!(true);
    assert!(read(&value).is_err());
    value["permissions"]["optional"] = json!(["output.share", "hook:toolOutput"]);
    value["services"]["hooks"] = json!([{"event":"toolOutput","op":9}]);
    for tools in [
        json!([]),
        json!(["*"]),
        json!(["job_list", "job_list"]),
        json!(["plugin::lookup"]),
        json!(["plugin:id:tool:alias"]),
    ] {
        value["services"]["outputTools"] = tools;
        assert!(read(&value).is_err());
    }
    value["services"]["outputTools"] = json!(["plugin:host.example:lookup"]);
    read(&value).unwrap();
}

#[test]
fn dynamic_models_need_at_least_one_fixed_json_post_route() {
    let mut value = bundle();
    value["permissions"]["required"] = json!(["provider:memory", "tool:lookup", MODEL_PROVIDER]);
    value["permissions"]["optional"] =
        json!(["hook:beforeTool", "catalog.publish", "network:call"]);
    value["services"]["catalog"] = json!({"op":7,"models":true});
    value["services"]["routes"] = json!([
        {"id":"call","name":"表单","endpoint":"https://example.org/form","method":"POST","bodyFormat":"form"}
    ]);
    assert!(
        matches!(read(&value),Err(PluginError::Invalid(message)) if message.contains("固定的 JSON POST 路由"))
    );
    value["permissions"]["optional"]
        .as_array_mut()
        .unwrap()
        .push(json!("network:model"));
    value["services"]["routes"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id":"model","name":"模型","endpoint":"https://example.org/chat","method":"POST"
        }));
    let parsed = read(&value).unwrap();
    let routes = parsed.services.unwrap().routes;
    assert!(!routes[0].model_route());
    assert!(routes[1].model_route());
}

#[test]
fn api_27_rejects_old_hosts_even_with_wide_version_ranges_and_optional_grants() {
    let mut features = vec![(CATALOG_PUBLISH.to_string(), json!({"catalog":{"op":6}}))];
    features.extend(
        HookEvent::ALL
            .into_iter()
            .filter(|e| e.needs_27())
            .map(|e| {
                (
                    format!("hook:{}", e.as_str()),
                    json!({"hooks":[{"event":e,"op":2}]}),
                )
            }),
    );
    features.extend(
        ProviderKind::ALL
            .into_iter()
            .filter(|p| p.needs_27())
            .map(|p| {
                (
                    format!("provider:{}", p.as_str()),
                    json!({"providers":[{"kind":p,"op":2}]}),
                )
            }),
    );
    for (permission, services) in features {
        let mut value = bundle();
        value["api"] = json!("^2");
        value["services"] = services;
        value["permissions"] = json!({"required":[],"optional":[permission]});
        let mut m = read(&value).unwrap();
        m.check_grants(std::slice::from_ref(&permission)).unwrap();
        m.platforms = vec!["android".into(), "windows".into()];
        let releases = [Release {
            manifest: &m,
            withdrawn: false,
        }];
        for platform in ["android", "windows"] {
            let device = Device {
                platform,
                ..Device::CURRENT
            };
            assert_eq!(
                device.select_compatible(&m.id, &releases, None),
                Some(0),
                "{permission}"
            );
            assert_eq!(
                Device {
                    api: "2.6.99",
                    ..device
                }
                .select_compatible(&m.id, &releases, None),
                None,
                "{permission}"
            );
        }
        let mut legacy = manifest();
        legacy.permissions.optional.push(permission.clone());
        legacy.check().unwrap();
        assert!(legacy.check_grants(&[permission]).is_err());
    }
}

#[test]
fn catalog_cannot_turn_reserved_permissions_into_implicit_grants() {
    let mut m = manifest();
    m.services = Some(Services {
        catalog: Some(CatalogSpec {
            op: 2,
            models: false,
            live: false,
        }),
        ..Default::default()
    });
    m.permissions.optional = vec![CATALOG_PUBLISH.into(), FILES_READ.into()];
    m.check().unwrap();
    assert!(m.check_grants(&[FILES_READ.into()]).is_err());
    let contribution =
        Contributions::parse(json!({"tools":bundle()["services"]["tools"]})).unwrap();
    assert!(contribution.merge(m.clone()).is_err());
    m.permissions.optional.pop();
    let merged = contribution.merge(m).unwrap();
    merged
        .check_grants(&[CATALOG_PUBLISH.into(), "tool:lookup".into()])
        .unwrap();
}

#[test]
fn profile_controls_require_26_even_with_a_broad_version_range() {
    for event in HookEvent::ALL
        .into_iter()
        .filter(|event| event.profile_only())
    {
        let mut json = bundle();
        let permission = format!("hook:{}", event.as_str());
        json["api"] = json!("^2");
        json["services"] = json!({"hooks":[{"event":event,"op":12}]});
        if event == HookEvent::ToolOutput {
            json["services"]["outputTools"] = json!(["web_search"]);
        }
        if event == HookEvent::ToolChain {
            json["services"]["chainTools"] = json!(["web_search"]);
        }
        json["permissions"] = json!({"required":[],"optional":[permission]});
        json["platforms"] = json!(["windows", "android", Device::CURRENT.platform]);
        if matches!(Device::CURRENT.platform, "windows" | "android") {
            json["platforms"] = json!(["windows", "android"]);
        }
        let m = read(&json).unwrap();
        for platform in ["windows", "android"] {
            let old = Device {
                platform,
                api: "2.5.9",
                ..Device::CURRENT
            };
            assert!(matches!(
                m.check_for(old),
                Err(PluginError::Incompatible(_))
            ));
            assert!(m
                .check_for(Device {
                    platform,
                    ..Device::CURRENT
                })
                .is_ok());
        }
        assert!(m.check_grants(&[]).is_ok());
        assert!(m.check_grants(&[permission]).is_ok());
        assert!(m.check_grants(&["hook:beforeModel".into()]).is_err());
    }
}

#[test]
fn extensions_are_independently_granted_without_model_or_action() {
    let m = read(&bundle()).unwrap();
    assert!(m.model_provider.is_none() && m.actions.is_empty());
    let s = m.services.as_ref().unwrap();
    assert_eq!(s.tools[0].permission(), "tool:lookup");
    assert_eq!(s.providers[0].permission(), "provider:memory");
    assert_eq!(s.hooks[0].permission(), "hook:beforeTool");
    let required = &m.permissions.required;
    assert!(m.check_grants(required).is_ok());
    assert!(m.check_grants(&required[..1]).is_err());
    let mut grants = required.clone();
    grants.extend(m.permissions.optional.clone());
    assert!(m.check_grants(&grants).is_ok());
    for extra in [
        "tool:*",
        "tool:other",
        "provider:webSearch",
        "hook:afterTool",
    ] {
        let mut bad = grants.clone();
        bad.push(extra.into());
        assert!(m.check_grants(&bad).is_err(), "{extra}");
    }
}

#[test]
fn single_optional_extension_and_files_only_for_tool_or_image_generation() {
    for (group, key, value) in [
        (
            "tools",
            "tool:lookup",
            bundle()["services"]["tools"][0].clone(),
        ),
        (
            "providers",
            "provider:memory",
            json!({"kind":"memory","op":10}),
        ),
        (
            "providers",
            "provider:webSearch",
            json!({"kind":"webSearch","op":10}),
        ),
        (
            "providers",
            "provider:webFetch",
            json!({"kind":"webFetch","op":10}),
        ),
        (
            "providers",
            "provider:imageGeneration",
            json!({"kind":"imageGeneration","op":10}),
        ),
        (
            "hooks",
            "hook:userMessage",
            json!({"event":"userMessage","op":10}),
        ),
        (
            "hooks",
            "hook:beforeModel",
            json!({"event":"beforeModel","op":10}),
        ),
        (
            "hooks",
            "hook:beforeTool",
            json!({"event":"beforeTool","op":10}),
        ),
        (
            "hooks",
            "hook:afterTool",
            json!({"event":"afterTool","op":10}),
        ),
        (
            "hooks",
            "hook:taskFinished",
            json!({"event":"taskFinished","op":10}),
        ),
        (
            "hooks",
            "hook:conversationEnd",
            json!({"event":"conversationEnd","op":10}),
        ),
    ] {
        let mut json = bundle();
        json["services"] = json!({group:[value]});
        json["permissions"] = json!({"required":[],"optional":[key]});
        let m = read(&json).unwrap();
        assert!(m.check_grants(&[]).is_ok(), "{key}");
        assert!(m.check_grants(&[key.into()]).is_ok(), "{key}");
        assert_eq!(
            serde_json::to_value(m).unwrap()["services"][group],
            json["services"][group]
        );
        for permission in [FILES_READ, FILES_WRITE] {
            for scope in ["required", "optional"] {
                let mut with_file = json.clone();
                with_file["permissions"][scope]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(permission));
                assert_eq!(
                    read(&with_file).is_ok(),
                    matches!(key, "tool:lookup" | "provider:imageGeneration"),
                    "{key} {scope} {permission}"
                );
            }
        }
    }
    for kind in ProviderKind::ALL {
        assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
    }
    for event in HookEvent::ALL {
        assert_eq!(serde_json::to_value(event).unwrap(), event.as_str());
    }
}

#[test]
fn old_packages_do_not_gain_future_permissions_when_the_host_updates() {
    for mut m in [
        manifest(),
        provider_manifest(),
        Manifest {
            services: Some(Services::default()),
            ..manifest()
        },
    ] {
        for key in [
            "tool:lookup",
            "hook:beforeModel",
            "provider:memory",
            FILES_READ,
            FILES_WRITE,
        ] {
            m.permissions.optional.push(key.into());
            let loaded = read(&serde_json::to_value(&m).unwrap()).unwrap();
            assert_eq!(loaded, m);
            assert!(loaded.check_grants(&m.permissions.required).is_ok());
            let mut grants = m.permissions.required.clone();
            grants.push(key.into());
            assert!(matches!(
                loaded.check_grants(&grants),
                Err(PluginError::Denied(_))
            ));
            let mut required = m.clone();
            required.permissions.optional.pop();
            required.permissions.required.push(key.into());
            assert!(matches!(
                required.check(),
                Err(PluginError::Incompatible(_))
            ));
        }
        let json = serde_json::to_value(&m).unwrap();
        for key in ["tools", "providers", "hooks"] {
            assert!(json["services"].get(key).is_none());
        }
    }
    let mut empty = bundle();
    empty["services"] = json!({"tools":[],"providers":[],"hooks":[]});
    empty["permissions"] = json!({"required":[],"optional":[]});
    assert!(matches!(read(&empty), Err(PluginError::Invalid(_))));
}

#[test]
fn extensions_must_be_named_known_and_unambiguous() {
    for (path, bad) in [
        ("/services/tools", json!(null)),
        (
            "/services/tools/0",
            json!(["lookup","工具","查询",{"type":"object"},10]),
        ),
        ("/services/providers/0", json!(["memory", 11])),
        ("/services/providers/0/kind", json!({"memory":null})),
        ("/services/providers/0/kind", json!("video")),
        ("/services/hooks/0", json!(["beforeTool", 12])),
        ("/services/hooks/0/event", json!({"beforeTool":null})),
        ("/services/hooks/0/event", json!("afterModel")),
        ("/services/tools/0/name", json!(" ")),
        ("/services/tools/0/description", json!("\n\t")),
        ("/services/tools/0/description", json!("\u{202e}伪装")),
        ("/services/tools/0/id", json!("../local_bash")),
        ("/permissions/required/0", json!("tool:*")),
        ("/permissions/required/1", json!("provider:Memory")),
        ("/permissions/optional/0", json!("hook:beforetool")),
        ("/permissions/optional/1", json!("provider:memory")),
        ("/permissions/optional/2", json!("tool:missing")),
    ] {
        let mut m = bundle();
        *m.pointer_mut(path).unwrap() = bad;
        assert!(
            matches!(read(&m), Err(PluginError::Invalid(_))),
            "{path} {m}"
        );
    }
    for group in ["tools", "providers", "hooks"] {
        let mut unknown = bundle();
        unknown["services"][group][0]["unknown"] = json!(false);
        assert!(matches!(read(&unknown), Err(PluginError::Invalid(_))));
        let mut duplicate = bundle();
        let mut extra = duplicate["services"][group][0].clone();
        extra["op"] = json!(20);
        duplicate["services"][group]
            .as_array_mut()
            .unwrap()
            .push(extra);
        assert!(matches!(read(&duplicate), Err(PluginError::Invalid(_))));
    }
    let text = bundle().to_string();
    for (needle, replacement) in [
        (
            r#""query":{"type":"string"}"#,
            r#""query":{},"query":{"type":"string"}"#,
        ),
        (r#""type":"object""#, r#""type":"array","type":"object""#),
        (
            r#""event":"beforeTool""#,
            r#""event":"userMessage","event":"beforeTool""#,
        ),
    ] {
        let repeated = text.replace(needle, replacement);
        assert_ne!(text, repeated);
        assert!(matches!(
            parse(&archive(repeated.as_bytes())),
            Err(PluginError::Invalid(_))
        ));
    }
}

#[test]
fn op_numbers_are_global_to_the_entire_bundle() {
    let mut m = provider_manifest();
    m.model_provider.as_mut().unwrap().auth = ModelAuth::None;
    let extensions = read(&bundle()).unwrap();
    m.services = extensions.services;
    m.permissions
        .required
        .extend(extensions.permissions.required);
    m.permissions
        .optional
        .extend(extensions.permissions.optional);
    let json = serde_json::to_value(&m).unwrap();
    assert!(read(&json).is_ok());
    for group in ["tools", "providers", "hooks"] {
        for op in [0, 1, 2, 3, 4, 10, 11, 12] {
            let mut bad = json.clone();
            if bad["services"][group][0]["op"] == op {
                continue;
            }
            bad["services"][group][0]["op"] = json!(op);
            assert!(
                matches!(read(&bad), Err(PluginError::Invalid(_))),
                "{group} {op}"
            );
        }
    }
}

#[test]
fn download_filters_extensions_by_platform_api_fields_and_required_permissions() {
    let mut old = manifest();
    old.platforms = vec!["windows".into(), "android".into()];
    let mut modern = read(&bundle()).unwrap();
    modern.api = "^2".into();
    modern.platforms = old.platforms.clone();
    modern.version = "2.0.0".into();
    let mut mobile = modern.clone();
    mobile.version = "3.0.0".into();
    mobile.platforms = vec!["android".into()];
    let mut malformed = mobile.clone();
    malformed.version = "4.0.0".into();
    malformed.services.as_mut().unwrap().tools[0].parameters["unknown"] = json!(true);
    let mut future = mobile.clone();
    future.api = "^999.0".into();
    future.version = "5.0.0".into();
    let releases = [&old, &modern, &mobile, &malformed, &future].map(|manifest| Release {
        manifest,
        withdrawn: false,
    });
    let android = Device {
        platform: "android",
        ..Device::CURRENT
    };
    let windows = Device {
        platform: "windows",
        ..Device::CURRENT
    };
    let current = Device {
        permissions: &["tool:lookup", "provider:memory"],
        ..android
    };
    assert_eq!(android.select_compatible(&old.id, &releases, None), Some(2));
    assert_eq!(current.select_compatible(&old.id, &releases, None), Some(2));
    assert_eq!(windows.select_compatible(&old.id, &releases, None), Some(1));
    for restricted in [
        Device {
            api: "2.2.9",
            ..android
        },
        Device {
            api: "2.2.0",
            ..windows
        },
        Device {
            permissions: &["tool:lookup"],
            ..windows
        },
        Device {
            permissions: &["provider:memory", "tool:other"],
            ..android
        },
    ] {
        assert_eq!(
            restricted.select_compatible(&old.id, &releases, None),
            Some(0)
        );
        assert_eq!(
            restricted.select_compatible(&old.id, &releases, Some(&Version::new(1, 0, 0))),
            None
        );
    }
    let mut future = bundle();
    future["api"] = json!("^999.0");
    future["services"]["unknown"] = json!(true);
    assert!(matches!(read(&future), Err(PluginError::Incompatible(_))));
}

#[test]
fn invalid_schema_is_rejected_before_approval_and_never_fetches_a_reference() {
    for bad in [
        json!(null),
        json!(true),
        json!([]),
        json!({}),
        json!({"type":"string"}),
        json!({"type":["object","array"]}),
        json!({"type":"object","properties":[]}),
        json!({"type":"object","properties":{"q":{"type":"text"}}}),
        json!({"type":"object","properties":{"q":{"type":[]}}}),
        json!({"type":"object","properties":{"q":{"type":["number","number"]}}}),
        json!({"type":"object","required":"q"}),
        json!({"type":"object","required":["q","q"]}),
        json!({"type":"object","required":[1]}),
        json!({"type":"object","additionalProperties":1}),
        json!({"type":"object","anyOf":[]}),
        json!({"type":"object","oneOf":[null]}),
        json!({"type":"object","items":{"enum":[]}}),
        json!({"type":"object","items":{"minLength":-1}}),
        json!({"type":"object","properties":{"q":{"maximum":"10"}}}),
        json!({"type":"object","properties":{"q":{"pattern":"[abc]"}}}),
        json!({"type":"object","properties":{"q":{"$ref":"https://example.invalid/schema"}}}),
        json!({"type":"object","items":{"$ref":"#"}}),
    ] {
        let mut m = bundle();
        m["services"]["tools"][0]["parameters"] = bad.clone();
        assert!(matches!(read(&m), Err(PluginError::Invalid(_))), "{bad}");
    }
}

#[test]
fn arguments_are_checked_against_the_advertised_schema_without_echoing_inputs() {
    let mut m = bundle();
    m["services"]["tools"][0]["parameters"] = json!({
        "type":"object",
        "description":"带条件查询",
        "properties":{
            "query":{"type":"string","minLength":1,"maxLength":2, "examples":["🙂"]},
            "bucket":{"type":["integer","null"],"minimum":1,"exclusiveMaximum":4, "default":null},
            "filters":{"type":"array","minItems":1,"maxItems":2,
                "items":{"oneOf":[{"const":"all"},{"type":"object","required":["name"],"additionalProperties":{"enum":["A","B"]}}]}},
            "flag":{"type":"boolean"},
            "level":{"allOf":[{"type":"number","exclusiveMinimum":0},{"maximum":1.5}]},
            "code":{"anyOf":[{"const":true},{"const":{"value":[1,null]}}]},
            "forbidden":{"not":{"type":"string"}},
            "id":{"type":"integer","maximum":9007199254740992u64}
        },
        "required":["query"],
        "additionalProperties":false,
        "minProperties":1,
        "maxProperties":6
    });
    let tool = &read(&m).unwrap().services.unwrap().tools[0];
    for args in [
        json!({"query":"汉🙂","bucket":1,"filters":["all",{"name":"A"}],"flag":false,"level":1.5,"code":true}),
        json!({"query":"🙂","bucket":null,"code":{"value":[1.0,null]},"level":0.5,"forbidden":false}),
        json!({"query":"q","bucket":3.0,"id":9007199254740992u64}),
    ] {
        assert!(tool.validate_arguments(&args).is_ok(), "{args}");
    }
    for args in [
        json!(null),
        json!(["q"]),
        json!({}),
        json!({"query":""}),
        json!({"query":"不应回显的输入"}),
        json!({"query":1}),
        json!({"query":"q","extra":"不应回显的输入"}),
        json!({"query":"q","bucket":0}),
        json!({"query":"q","bucket":4}),
        json!({"query":"q","bucket":1.5}),
        json!({"query":"q","filters":[]}),
        json!({"query":"q","filters":["all","all","all"]}),
        json!({"query":"q","filters":[{"name":"C"}]}),
        json!({"query":"q","filters":[{}]}),
        json!({"query":"q","filters":["unknown"]}),
        json!({"query":"q","flag":0}),
        json!({"query":"q","level":0}),
        json!({"query":"q","level":1.6}),
        json!({"query":"q","code":{"value":[true,null]}}),
        json!({"query":"q","forbidden":"text"}),
        json!({"query":"q","id":9007199254740993u64}),
        json!({"query":"q","bucket":1,"filters":["all"],"flag":true,"level":1,"code":true,"id":1}),
    ] {
        let error = tool
            .validate_arguments(&args)
            .expect_err(&format!("unexpectedly accepted {args}"));
        assert!(!error.contains("不应回显"));
    }
}

#[test]
fn validation_work_cannot_be_multiplied_by_nested_alternatives_or_inverted_by_not() {
    let mut m = bundle();
    let repeated = vec![json!({"minLength": 1}); 150];
    m["services"]["tools"][0]["parameters"] = json!({
        "type":"object",
        "properties":{"text":{"anyOf":[{"not":{"allOf":repeated}}, true]}}
    });
    let tool = &read(&m).unwrap().services.unwrap().tools[0];
    assert!(tool.validate_arguments(&json!({"text":"普通输入"})).is_ok());
    let error = tool
        .validate_arguments(&json!({"text":"x".repeat(128 * 1024)}))
        .unwrap_err();
    assert!(error.contains("过于复杂"));
}

#[test]
fn raw_bundle_cannot_hide_a_2_3_field_in_an_older_compatible_index_entry() {
    let old = Device {
        api: "2.2.7",
        ..Device::CURRENT
    };
    let selectable = |m: &Manifest| {
        old.select_compatible(
            &m.id,
            &[Release {
                manifest: m,
                withdrawn: false,
            }],
            None,
        )
        .is_some()
    };
    for fields in [
        json!({"tools":[]}),
        json!({"providers":[]}),
        json!({"hooks":[]}),
        json!({"tools":[],"providers":[],"hooks":[]}),
    ] {
        let mut m = serde_json::to_value(manifest()).unwrap();
        m["services"] = fields;
        for api in ["^2", "^2.2", ">=2.2.5, <3"] {
            m["api"] = json!(api);
            assert!(matches!(read(&m), Err(PluginError::Invalid(_))), "{m}");
        }
        m["api"] = json!("^2.3");
        assert!(!selectable(&read(&m).unwrap()));
        m["api"] = json!("^2.2");
        m["services"] = json!({"routes":[],"settings":[]});
        assert!(selectable(&read(&m).unwrap()));
    }
    // 有真实扩展时，清单自身已经保留了 2.3 的要求，其他列表留空没有歧义。
    let mut m = bundle();
    m["api"] = json!("^2");
    m["services"]["hooks"] = json!([]);
    m["permissions"]["optional"] = json!([]);
    assert!(!selectable(&read(&m).unwrap()));
}

#[test]
fn granted_tools_need_space_for_the_arguments_envelope_even_with_empty_arguments() {
    let mut m = bundle();
    m["services"] = json!({"tools":[{
        "id":"a", "name":"工具", "description":"不需参数", "parameters":{"type":"object"}, "op":1
    }]});
    m["permissions"] = json!({"required":["tool:a"],"optional":[]});
    let grants = vec!["tool:a".into()];
    let settings = serde_json::Map::new();
    let minimal = crate::plugins::workflow::initial_input(
        &settings,
        None,
        &grants,
        json!({"arguments":{}}),
        None,
    )
    .unwrap();
    m["bufferBytes"] = json!(minimal.len());
    let tool = read(&m).unwrap();
    tool.check_settings_size(&settings, &grants).unwrap();
    m["bufferBytes"] = json!(minimal.len() - 1);
    assert!(matches!(read(&m), Err(PluginError::Limit(_))));
    // 可选工具未授权时保留原有开销，不能因为它无法装下就禁用其他入口。
    m["permissions"] = json!({"required":[],"optional":["tool:a"]});
    m["actions"] = json!([{"id":"echo","name":"手动","op":2}]);
    let optional = read(&m).unwrap();
    optional.check_settings_size(&settings, &[]).unwrap();
    assert!(matches!(
        optional.check_settings_size(&settings, &grants),
        Err(PluginError::Limit(_))
    ));
}
