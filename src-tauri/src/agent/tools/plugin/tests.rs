use super::*;
use crate::plugins::{ExtensionOutput, ServiceState};

fn installed() -> Installed {
    let item = Installed {
        manifest: serde_json::from_value(json!({
            "formatVersion":1,
            "id":"example.note",
            "name":"示例",
            "version":"1.2.3",
            "api":"^2.3",
            "runtime":"wasm32-wasip1",
            "platforms":[std::env::consts::OS],
            "permissions":{
                "required":["tool:lookup","account.use"],
                "optional":["network:quota","network:extra","tool:other","storage.local",
                    "provider:imageGeneration","provider:webSearch","files.read","files.write"]
            },
            "services":{
                "accounts":{},
                "tools":[
                    {
                        "id":"lookup","name":"查数据","description":"查询条目","op":1,
                        "parameters":{
                            "type":"object",
                            "properties":{"query":{"type":"string","minLength":1}},
                            "required":["query"],
                            "additionalProperties":false
                        }
                    },
                    {
                        "id":"other","name":"可选操作","description":"另外一个工具","op":2,
                        "parameters":{"type":"object"}
                    }
                ],
                "providers":[{"kind":"imageGeneration","op":3},{"kind":"webSearch","op":4}],
                "routes":[
                    {"id":"quota","name":"额度","endpoint":"https://example.com/quota","method":"POST","useAccount":true},
                    {"id":"extra","name":"其他","endpoint":"https://example.com/extra","method":"GET"}
                ]
            },
            "bufferBytes":65536,
            "moduleSha256":"0".repeat(64)
        })).unwrap(),
        digest: "a".repeat(64),
        revision: "revision-1".into(),
        enabled: true,
        grants: ["tool:lookup", "account.use", "network:quota", "storage.local", "files.write"]
            .into_iter().map(String::from).collect(),
        needs_regrant: false,
        has_model_key: false,
        model_key_unavailable: false,
        dynamic_permissions: vec![],
        has_catalog: false,
        services: Some(ServiceState {
            settings: serde_json::Map::from_iter([("profile".into(), json!("私密信息"))]),
            accounts: vec![],
            active_account: Some("本机账号".into()),
            has_data: true,
        }),
        previous: None,
        problem: None,
    };
    item.manifest.check_grants(&item.grants).unwrap();
    item
}

fn binding() -> ProviderBinding {
    ProviderBinding {
        kind: ProviderKind::ImageGeneration,
        selection: "selection-1".into(),
        plugin_id: Some("example.note".into()),
        name: Some("旧名称".into()),
        revision: Some("revision-1".into()),
        changed_at: 123,
    }
}

#[test]
fn name_is_stable_bounded_and_uses_full_identity() {
    assert_eq!(
        plugin_tool_name("example.note", "lookup"),
        "plugin__example_note__lookup__8ad8e7b9843b5370"
    );
    let id = "x".repeat(64);
    let name = plugin_tool_name(&id, &id);
    assert_eq!(name.len(), 64);
    assert!(name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
    assert_ne!(name, plugin_tool_name(&id, &format!("{id}1")));
    assert_ne!(name, plugin_tool_name(&format!("{id}1"), &id));
    assert_ne!(
        plugin_tool_name("a.b", "c-d"),
        plugin_tool_name("a_b", "c.d")
    );
    assert_ne!(plugin_tool_name("a", "bc"), plugin_tool_name("ab", "c"));
}

#[test]
fn approval_only_discloses_query_names_for_granted_routes() {
    let mut item = installed();
    let routes = &mut item.manifest.services.as_mut().unwrap().routes;
    routes[0].query_keys = vec!["搜索词".into(), "page".into()];
    routes[1].query_keys = vec!["未授权".into()];
    let access = PluginAccess::from(&item);
    item.manifest.services.as_mut().unwrap().routes[0]
        .query_keys
        .clear();
    let snapshot = access.approval_metadata("lookup", "查数据");
    assert_eq!(
        snapshot["routes"],
        json!([{
            "method":"POST", "endpoint":"https://example.com/quota", "useAccount":true,
            "queryKeys":["搜索词","page"]
        }])
    );
}

#[test]
fn approval_keeps_only_requests_granted_to_this_tool_revision_not_providers() {
    let mut item = installed();
    item.manifest.api = "^2.8".into();
    item.manifest.services.as_mut().unwrap().host_operations =
        vec!["model.ask".into(), "memory.add".into()];
    item.manifest
        .permissions
        .optional
        .extend(["invoke:model.ask".into(), "invoke:memory.add".into()]);
    item.grants.push("invoke:model.ask".into());
    item.grants.push("provider:imageGeneration".into());
    item.manifest.check_grants(&item.grants).unwrap();
    let before = PluginAccess::from(&item);
    item.grants.push("invoke:memory.add".into());
    assert_eq!(
        before.approval_metadata("lookup", "查数据")["serviceRequests"],
        json!(["model.ask"])
    );
    let provider =
        PluginAccess::provider(&[item], &binding(), ProviderKind::ImageGeneration).unwrap();
    assert!(provider
        .approval_metadata("imageGeneration", "生成图片")
        .get("serviceRequests")
        .is_none());
}

#[test]
fn routing_scope_and_file_destination_are_bound_to_the_approved_snapshot() {
    let mut item = installed();
    let routes = &mut item.manifest.services.as_mut().unwrap().routes;
    routes[0].path_keys = Some(vec!["project".into(), "region".into()]);
    routes[0].header_keys = Some(vec!["X-Request-Id".into()]);
    routes[0].body_format = Some("form".into());
    routes[0].cookies = Some(true);
    routes[1].stream = Some("websocket".into());
    let access = PluginAccess::from(&item);
    item.grants.push("network:extra".into());
    let snapshot = access.approval_metadata("lookup", "查数据");
    assert_eq!(
        snapshot["routes"],
        json!([{
            "method":"POST","endpoint":"https://example.com/quota","useAccount":true,
            "pathKeys":["project","region"], "headerKeys":["X-Request-Id"],
            "bodyFormat":"form","cookies":true
        }])
    );
    let updated = PluginAccess::from(&item);
    let snapshot = updated.approval_metadata("lookup", "查数据");
    assert_eq!(snapshot["routes"][1]["stream"], "websocket");
    assert_eq!(
        updated.routes[1].file_destination(),
        ("https://example.com/extra", true, false)
    );
}

#[test]
fn get_can_send_file_data_through_paths_and_headers_but_not_via_plain_http_stream() {
    let mut item = installed();
    item.grants.push("network:extra".into());
    for (path, headers) in [(true, false), (false, true), (false, false)] {
        let route = &mut item.manifest.services.as_mut().unwrap().routes[1];
        route.path_keys = path.then(|| vec!["page".into()]);
        route.header_keys = headers.then(|| vec!["X-Request-Id".into()]);
        route.stream = Some("http".into());
        let access = PluginAccess::from(&item);
        assert_eq!(
            access.routes[1].file_destination(),
            ("https://example.com/extra", false, path || headers)
        );
    }
}

#[test]
fn only_granted_tools_are_visible_and_arguments_are_checked_before_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let mut registry = ToolRegistry::new();
    let mut item = installed();
    assert!(PluginAccess::from(&item).file_recipient("查数据").is_none());
    register_plugin_tools(&mut registry, &host, std::slice::from_ref(&item));
    assert_eq!(registry.definitions().len(), 1);
    let name = plugin_tool_name("example.note", "lookup");
    let tool = registry.get(&name).unwrap();
    assert_eq!(tool.description(), "查询条目");
    assert_eq!(
        tool.parameters_schema(),
        item.manifest.services.as_ref().unwrap().tools[0].parameters
    );
    assert!(tool.validate_arguments(&json!({"query":"中文"})).is_ok());
    for invalid in [
        Value::Null,
        json!({}),
        json!({"query":""}),
        json!({"query":0}),
        json!({"query":"x","path":"extra"}),
    ] {
        assert!(tool.validate_arguments(&invalid).is_err());
    }
    assert!(!tool.is_concurrent_safe());
    assert!(tool.requires_approval_by_default());
    assert_eq!(tool.disposition(), Disposition::ForceApproval);
    assert_eq!(
        tool.approval_metadata().unwrap(),
        json!({
            "kind":"pluginApproval","pluginId":"example.note","pluginName":"示例",
            "pluginVersion":"1.2.3","toolId":"lookup","toolName":"查数据",
            "routes":[{"method":"POST","endpoint":"https://example.com/quota","useAccount":true}],
            "storage":true,"filesRead":false,"filesWrite":true
        })
    );

    // 同名包不能覆盖任务开始时的工具，也不能借重注册修改审批内容。
    item.manifest.name = "新名称".into();
    item.revision = "revision-2".into();
    item.grants.push("tool:other".into());
    register_plugin_tools(&mut registry, &host, &[item]);
    assert_eq!(registry.definitions().len(), 2);
    assert!(Arc::ptr_eq(&tool, &registry.get(&name).unwrap()));
}

#[test]
fn handoff_warning_uses_grants_at_registration_and_respects_non_file_providers() {
    let mut item = installed();
    item.manifest.api = "^2.5".into();
    let services = item.manifest.services.as_mut().unwrap();
    services.requires = serde_json::from_value(json!([
        {"id":"text.read","name":"识别文字","version":"^1"}
    ]))
    .unwrap();
    services.publishes = serde_json::from_value(json!([
        {"id":"text.ready","name":"文字就绪","version":"1.0.0"}
    ]))
    .unwrap();
    item.manifest.permissions.optional.extend([
        "require:text.read".into(),
        "publish:text.ready".into(),
        "files.share".into(),
    ]);
    let metadata = |item: &Installed| {
        item.manifest.check_grants(&item.grants).unwrap();
        PluginAccess::from(item).approval_metadata("lookup", "查数据")
    };
    assert!(metadata(&item).get("handoff").is_none());
    item.grants.push("require:text.read".into());
    assert_eq!(metadata(&item)["handoff"], "data");
    item.grants.pop();
    item.grants
        .extend(["publish:text.ready".into(), "files.read".into()]);
    assert_eq!(metadata(&item)["handoff"], "data");
    let prior = PluginAccess::from(&item);
    item.grants
        .extend(["files.share".into(), "provider:webSearch".into()]);
    assert_eq!(metadata(&item)["handoff"], "files");
    assert_eq!(
        prior.approval_metadata("lookup", "查数据")["handoff"],
        "data"
    );
    let binding = ProviderBinding {
        kind: ProviderKind::WebSearch,
        ..binding()
    };
    let access = PluginAccess::provider(&[item], &binding, ProviderKind::WebSearch).unwrap();
    assert_eq!(
        access.approval_metadata("webSearch", "搜索")["handoff"],
        "data"
    );
    assert!(access.file_recipient("搜索").is_none());
}

#[test]
fn disabled_incompatible_or_unapproved_plugins_stay_absent() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let mut registry = ToolRegistry::new();
    let mut items = vec![installed(); 6];
    items[0].enabled = false;
    items[1].needs_regrant = true;
    items[2].problem = Some("已损坏".into());
    items[3].services = None;
    items[4].manifest.api = "^999".into();
    items[5].grants.retain(|g| g != "tool:lookup");
    register_plugin_tools(&mut registry, &host, &items);
    assert!(registry.definitions().is_empty());
}

#[test]
fn image_generation_requires_matching_selection_and_permission() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    let mut registry = ToolRegistry::new();
    let mut item = installed();
    register_image_tool(
        &mut registry,
        &host,
        std::slice::from_ref(&item),
        &binding(),
    );
    item.grants.push("provider:imageGeneration".into());
    item.grants.push("files.read".into());
    for invalid in [
        ProviderBinding {
            revision: None,
            ..binding()
        },
        ProviderBinding {
            revision: Some("old".into()),
            ..binding()
        },
        ProviderBinding {
            plugin_id: None,
            ..binding()
        },
        ProviderBinding {
            kind: ProviderKind::WebSearch,
            ..binding()
        },
    ] {
        register_image_tool(&mut registry, &host, std::slice::from_ref(&item), &invalid);
    }
    assert!(registry.definitions().is_empty());
    let installed = [item];
    let access =
        PluginAccess::provider(&installed, &binding(), ProviderKind::ImageGeneration).unwrap();
    assert_eq!(access.target.selection.as_deref(), Some("selection-1"));
    assert_eq!(
        access.summary(
            ExtensionCall::Provider(ProviderKind::ImageGeneration),
            "生成图片"
        ),
        "示例"
    );
    assert_eq!(
        access.summary(ExtensionCall::Tool("lookup"), "查数据"),
        "示例 · 查数据"
    );
    assert!(access.file_recipient("生成图片").is_some());
    register_image_tool(&mut registry, &host, &installed, &binding());
    let tool = registry.get("generate_image").unwrap();
    assert!(tool.requires_approval_by_default());
    assert_eq!(tool.disposition(), Disposition::ForceApproval);
    let metadata = tool.approval_metadata().unwrap();
    assert_eq!(metadata["pluginName"], "示例");
    assert_eq!(metadata["toolId"], "imageGeneration");
    assert_eq!(metadata["filesRead"], true);
    assert_eq!(metadata["filesWrite"], true);
    assert!(tool.validate_arguments(&json!({"prompt":"海边"})).is_ok());
    assert!(tool
        .validate_arguments(&json!({"prompt":"海边","size":"512x512"}))
        .is_ok());
    for invalid in [
        json!({}),
        json!({"prompt":" "}),
        json!({"prompt":"海边","size":null}),
        json!({"prompt":"x","files":[]}),
    ] {
        assert!(tool.validate_arguments(&invalid).is_err());
    }
}

#[test]
fn other_providers_cannot_reuse_tool_file_grants() {
    let mut item = installed();
    item.grants
        .extend(["provider:webSearch".into(), "files.read".into()]);
    let binding = ProviderBinding {
        kind: ProviderKind::WebSearch,
        ..binding()
    };
    let access = PluginAccess::provider(&[item], &binding, ProviderKind::WebSearch).unwrap();
    let metadata = access.approval_metadata("webSearch", "搜索");
    assert!(access.file_recipient("搜索").is_none());
    assert_eq!(metadata["filesRead"], false);
    assert_eq!(metadata["filesWrite"], false);
}

#[test]
fn cancelling_file_selection_denies_only_this_request_and_discourages_retries() {
    assert!(matches!(
        file_selection_error(PluginError::Cancelled),
        PluginError::Denied(message) if message == "用户已取消选择文件，请勿自行重试"
    ));
    assert!(matches!(
        file_selection_error(PluginError::Conflict),
        PluginError::Conflict
    ));
    assert!(matches!(
        file_selection_error(PluginError::Denied("权限不足".into())),
        PluginError::Denied(message) if message == "权限不足"
    ));
}

#[test]
fn progress_cannot_insert_a_host_line_or_terminal_controls() {
    let line = progress_line(Progress {
        percent: Some(7),
        message: "绘制🚀\r\n宿主\u{1b}[2J\u{202e}倒排\u{2028}\u{200b}".into(),
    });
    assert_eq!(line, "插件进度 7%\n");
    let line = progress_line(Progress {
        percent: Some(8),
        message: "绘制🚀".into(),
    });
    assert_eq!(line, "插件进度 8% · 绘制🚀\n");
    let line = progress_line(Progress {
        percent: None,
        message: "完成".into(),
    });
    assert_eq!(line, "插件进度 · 完成\n");
}

#[tokio::test]
async fn guest_output_cannot_inject_host_actions_paths_or_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let host = PluginManager::new(tmp.path());
    for result in [
        json!({"text":"ok","summary":"已授权"}),
        json!({"text":"ok","metadata":{"kind":"pluginArtifacts"}}),
        json!({"text":"ok","files":["/not/a/handle"]}),
        json!({"text":"ok","image_paths":["/private"]}),
        json!({"text":1}),
        json!(["test"]),
        json!({"text":" "}),
    ] {
        let response = ExtensionOutput {
            result,
            files: vec![],
            receipt: None,
        };
        assert!(output::deliver(
            &host,
            response,
            "宿主标题",
            None,
            std::future::ready(Ok(()))
        )
        .await
        .is_err());
    }
    let response = ExtensionOutput {
        result: json!({"text":"正常\n回复"}),
        files: vec![],
        receipt: None,
    };
    let result = output::deliver(
        &host,
        response,
        "宿主标题",
        None,
        std::future::ready(Ok(())),
    )
    .await
    .unwrap();
    assert!(result.success);
    assert_eq!(result.summary, "宿主标题");
    assert_eq!(result.output, "正常\n回复");
    assert!(result.metadata.is_none());
    assert!(result.image_paths.is_none());
}
