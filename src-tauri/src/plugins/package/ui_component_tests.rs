use super::*;

fn components() -> Value {
    let mut m = bundle();
    m["api"] = json!("^2");
    m["permissions"]["optional"] =
        json!(["ui:answer", "component.share:answer", "component.use:mark"]);
    m["ui"][0]["view"] = json!({"kind":"stack","children":[
        {"kind":"component","id":"answer","props":{"title":"{{values.query}}"},
         "on":{"chosen":{"field":"enabled","path":"/active"}},
         "slots":{"after":{"kind":"component","id":"mark","version":"^1"}}},
        {"kind":"toggle","id":"enabled","label":"启用"},
        {"kind":"input","id":"query","label":"查询"}
    ]});
    m["ui"][1] = json!({
        "id":"answer","label":"选项","slot":"ui.component","version":"1.0.0",
        "parameters":{"type":"object","properties":{"title":{"type":"string"}},"required":["title"]},
        "events":{"chosen":{"type":"object","properties":{"active":{"type":"boolean"}}}},
        "view":{"kind":"stack","children":[
            {"kind":"title","text":"{{props.title}}"},
            {"kind":"toggle","id":"active","label":"选项","emit":"chosen"},
            {"kind":"emit","label":"确认","event":"chosen","value":{"active":"{{values.active}}"}},
            {"kind":"outlet","id":"after","fallback":{"kind":"text","text":"默认"}}
        ]},
        "narrow":{"kind":"component","id":"mark","version":"^1","props":{"label":"{{props.title}}"}}
    });
    m
}

#[test]
fn components_check_platform_version_permission_and_archived_definitions() {
    let mut m = read(&components()).unwrap();
    m.platforms = vec!["windows".into(), "android".into()];
    for platform in ["windows", "android"] {
        let device = Device {
            platform,
            api: "2.12.0",
            ..Device::CURRENT
        };
        let old = Device {
            api: "2.11.99",
            ..device
        };
        assert!(m.check_for(device).is_ok());
        assert!(matches!(
            m.check_for(old),
            Err(PluginError::Incompatible(_))
        ));
        for key in ["component.share:answer", "component.use:mark"] {
            assert!(device.supports_permission(key, &m));
            assert!(!old.supports_permission(key, &m));
            assert!(!Device {
                permissions: &["ui:*"],
                ..device
            }
            .supports_permission(key, &m));
        }
        for key in [
            "component.share:*",
            "component.use:*",
            "component.use:answer",
            "component.share:panel",
        ] {
            assert!(!device.supports_permission(key, &m));
        }
    }
    m.ui[1].platforms = Some(vec!["android".into()]);
    let desktop = Device {
        platform: "windows",
        ..Device::CURRENT
    };
    assert!(!desktop.supports_permission("component.share:answer", &m));
    assert!(desktop.supports_permission("component.use:mark", &m));
    let mut legacy = bundle();
    legacy["permissions"]["optional"] =
        json!(["ui:extra", "component.share:panel", "component.use:mark"]);
    let legacy = read(&legacy).unwrap();
    assert!(!legacy.needs_ui_212());
    assert!(!Device::CURRENT.supports_permission("component.share:panel", &legacy));
    assert!(!Device::CURRENT.supports_permission("component.use:mark", &legacy));
}

#[test]
fn definitions_and_imports_validate_event_schemas_references_and_replacement_layouts() {
    for (path, value) in [
        ("/ui/1/version", json!("^1")),
        ("/ui/1/parameters", json!({"type":"array"})),
        ("/ui/1/events", json!([])),
        (
            "/ui/1/events/chosen",
            json!({"type":"object","$ref":"remote"}),
        ),
        ("/ui/1/view/children/1/emit", json!("unknown")),
        ("/ui/1/view/children/2/event", json!("unknown")),
        ("/ui/1/view/children/2/value", json!(true)),
        ("/ui/1/view/children/3/id", json!("*")),
        ("/ui/1/narrow/version", json!("^2")),
        ("/ui/1/narrow/version", json!("invalid")),
        ("/ui/1/narrow", json!({"kind":"component","id":"answer"})),
        ("/ui/0/view/children/0/id", json!("panel")),
        (
            "/ui/0/view/children/0/on",
            json!({"other":{"field":"query"}}),
        ),
        ("/ui/0/view/children/0/on/chosen/path", json!("/x~2")),
        ("/ui/0/view/children/0/on/chosen/field", json!("absent")),
        (
            "/ui/0/view/children/0/on/chosen",
            json!({"field":"query","action":"echo"}),
        ),
        ("/ui/0/view/children/0/props", json!([{}])),
        (
            "/ui/0/view/children/0/slots",
            json!({"*":{"kind":"text","text":"标签"}}),
        ),
        ("/ui/0/view/children/0/slots/after", json!(null)),
        ("/permissions/optional/1", json!("component.share:panel")),
        ("/permissions/optional/2", json!("component.use:none")),
    ] {
        let mut value_json = components();
        *value_json.pointer_mut(path).unwrap() = value;
        assert!(read(&value_json).is_err(), "{path}");
    }
    let mut m = components();
    m["permissions"]["optional"].as_array_mut().unwrap().pop();
    assert!(read(&m).is_err());
    let mut m = components();
    m["ui"][0]["version"] = json!("1.0.0");
    assert!(read(&m).is_err());
    let mut m = components();
    m["ui"][1]["inline"] = json!({"kind":"text","text":"标题"});
    assert!(read(&m).is_err());
    let mut m = components();
    m["ui"][1]["view"]["children"][1]["shared"] = json!("other");
    assert!(read(&m).is_err());
    let mut m = components();
    m["ui"][0]["view"]["children"][1]["shared"] = json!("shared");
    assert!(read(&m).is_err());
    let mut m = components();
    m["ui"][0]["view"]["children"][2]["emit"] = json!("chosen");
    assert!(read(&m).is_err());
}

#[test]
fn component_trees_cannot_register_privileged_nodes_or_leak_form_sources() {
    for node in [
        json!({"kind":"button","label":"回声","action":"echo"}),
        json!({"kind":"host","label":"通知","operation":"ui.notify"}),
        json!({"kind":"slot","id":"tools"}),
        json!({"kind":"state","signal":"connections"}),
        json!({"kind":"content"}),
        json!({"kind":"source"}),
        json!({"kind":"shared","key":"a","label":"输入"}),
        json!({"kind":"chart","variant":"bar","channel":"a","label":"图表"}),
        json!({"kind":"tree","label":"回填","field":"query"}),
        json!({"kind":"text","text":"{{context.file}}"}),
        json!({"kind":"text","text":"{{result.secret}}"}),
    ] {
        for path in [
            "/ui/1/narrow",
            "/ui/0/view/children/0/slots/after",
            "/ui/1/view/children/3/fallback",
        ] {
            let mut m = components();
            *m.pointer_mut(path).unwrap() = node.clone();
            assert!(read(&m).is_err(), "{path}: {node}");
        }
    }
    let mut m = components();
    m["ui"][1].as_object_mut().unwrap().remove("view");
    m["ui"][1].as_object_mut().unwrap().remove("narrow");
    m["ui"][1]["web"] = json!({"html":"<p>示例</p>","script":"function render(){return 'ok'}"});
    assert!(read(&m).is_ok());
    m["ui"][1]["web"]["actions"] = json!(["echo"]);
    assert!(read(&m).is_err());
    let mut m = components();
    m["ui"][0]["slot"] = json!("agent.input.left");
    m["permissions"]["required"] = json!(["ui:panel", "host:draft.read"]);
    m["ui"][0]["view"]["children"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind":"host","label":"读取草稿","operation":"draft.read","field":"query"
        }));
    assert!(read(&m).is_err());
    let caller = "/ui/0/view/children/0/props/title";
    for template in [
        "{{values}}",
        "{{ result }}",
        "{{context.chat}}",
        "{{output}}",
        "{{props.parent}}",
        "{{ values.query }}",
    ] {
        *m.pointer_mut(caller).unwrap() = json!({"nested":[template]});
        assert!(read(&m).is_err(), "{template}");
    }
    *m.pointer_mut(caller).unwrap() = json!("{{values.enabled}}");
    read(&m).unwrap();
    m["ui"][0]["view"]["children"][1]["shared"] = json!("enabled");
    assert!(read(&m).is_err());
}

#[test]
fn local_component_chains_include_fallbacks_and_do_not_allow_cycles() {
    let mut m = components();
    m["permissions"]["optional"]
        .as_array_mut()
        .unwrap()
        .push(json!("ui:middle"));
    m["ui"].as_array_mut().unwrap().push(json!({
        "slot":"ui.component","id":"middle","version":"1.0.0","label":"中间组件",
        "view":{"kind":"component","id":"answer"}
    }));
    read(&m).unwrap();
    m["ui"][1]["narrow"]["fallback"] = json!({"kind":"component","id":"middle"});
    assert!(read(&m).is_err());
}

#[test]
fn state_is_read_under_the_calling_entry_and_legacy_catalogs_cannot_add_components() {
    let mut m = store_bundle();
    m["permissions"]["optional"]
        .as_array_mut()
        .unwrap()
        .push(json!("component.use:report"));
    m["ui"][0]["view"] = json!({
        "kind":"component", "id":"extra","store":"status","path":"/items",
        "fallback":{"kind":"component","id":"report","version":"^1","store":"metrics"}
    });
    m["ui"][1] = json!({"slot":"ui.component","id":"extra","label":"本机统计","version":"1.0.0",
        "view":{"kind":"chart","variant":"bar","label":"趋势"}});
    let base = read(&m).unwrap();
    assert_eq!(
        base.ui[0].store_keys().collect::<Vec<_>>(),
        ["status", "metrics"]
    );
    assert!(base.ui[1].store_keys().next().is_none());
    for node in [
        json!({"kind":"store","key":"status","label":"状态"}),
        json!({"kind":"list","from":"store","store":"metrics","label":"数据"}),
        json!({"kind":"component","id":"report","version":"^1","store":"metrics"}),
    ] {
        let mut bad = m.clone();
        bad["ui"][1]["view"] = node;
        assert!(read(&bad).is_err());
    }
    for declaration in [
        json!({"id":"dynamic","slot":"ui.component","label":"动态定义","version":"1.0.0","view":{"kind":"text","text":"文字"}}),
        json!({"id":"dynamic","slot":"app.workspace","label":"动态引用","view":{"kind":"component","id":"extra"}}),
    ] {
        let catalog = Contributions::parse(json!({"ui":[declaration]})).unwrap();
        assert!(catalog.merge(base.clone()).is_err());
    }
    for bad in [
        json!({"kind":"component","id":"extra","store":"unknown"}),
        json!({"kind":"component","id":"extra","path":"/items"}),
        json!({"kind":"component","id":"extra","store":"status","path":"/~2"}),
    ] {
        let mut value = m.clone();
        value["ui"][0]["view"] = json!({"kind":"stack","children":[m["ui"][0]["view"], bad]});
        assert!(read(&value).is_err());
    }
}
