use serde_json::{json, Value};

use super::tests::{archive, manifest};
use super::*;

#[path = "ui_component_tests.rs"]
mod component_tests;
#[path = "ui_navigation_tests.rs"]
mod navigation_tests;

fn bundle() -> Value {
    let mut m = serde_json::to_value(manifest()).unwrap();
    m["api"] = json!("^2.4");
    m["permissions"] = json!({"required":["ui:panel"],"optional":["ui:extra"]});
    m["ui"] = json!([
        {
            "id":"panel","slot":"app.workspace","label":"查询",
            "view":{"kind":"button","label":"回声","action":"echo"}
        },
        {
            "id":"extra","slot":"plugin:example.workspace:tools","label":"扩展",
            "inline":{"kind":"text","text":"离线工具"}
        }
    ]);
    m
}

fn read(json: &Value) -> Result<Manifest> {
    Ok(parse(&archive(json.to_string().as_bytes()))?.manifest)
}

fn store_bundle() -> Value {
    let mut m = bundle();
    m["api"] = json!("^2");
    m["permissions"]["optional"] = json!([
        "ui:extra",
        "store:status",
        "require:metrics",
        "store.read:metrics",
        "catalog.publish"
    ]);
    m["services"] = json!({
        "catalog":{"op":2},
        "stores":[{"id":"status","name":"本机进度"}],
        "storeImports":["metrics"],
        "requires":[{"id":"metrics","name":"设备指标","version":"^1"}]
    });
    m["ui"][1]["slot"] = json!("app.status");
    m
}

#[test]
fn store_nodes_bind_only_declared_keys_and_never_infer_grants() {
    let mut package = store_bundle();
    package["ui"][0]["view"] = json!({"kind":"stack","children":[
        {"kind":"store","label":"当前任务","key":"status","path":"/stats/~0~1"},
        {"kind":"row","children":[
            {"kind":"chart","label":"延时","variant":"line","from":"store","store":"metrics","path":"/history"},
            {"kind":"table","label":"运行情况","from":"store","store":"status","path":"/jobs","columns":[{"key":"name","label":"名称"}]}
        ]},
        {"kind":"list","label":"待办","from":"store","store":"status","path":"/items"},
        {"kind":"tree","label":"设备","from":"store","store":"metrics","path":""}
    ]});
    package["ui"][1]["inline"] = json!({"kind":"store","label":"指标","key":"metrics"});
    let mut m = read(&package).unwrap();
    assert_eq!(
        m.ui[0].store_keys().collect::<Vec<_>>(),
        ["status", "metrics"]
    );
    assert_eq!(m.ui[1].store_keys().collect::<Vec<_>>(), ["metrics"]);
    m.check_grants(&["ui:panel".into()]).unwrap();
    m.platforms = vec!["windows".into(), "android".into()];
    let releases = [Release {
        manifest: &m,
        withdrawn: false,
    }];
    for platform in ["windows", "android"] {
        let current = Device {
            platform,
            api: "2.11.0",
            ..Device::CURRENT
        };
        let old = Device {
            api: "2.10.99",
            ..current
        };
        assert_eq!(current.select_compatible(&m.id, &releases, None), Some(0));
        assert_eq!(old.select_compatible(&m.id, &releases, None), None);
    }
    // 固定表格行只是文本数据，不声明任何状态读取。
    package["ui"][0]["view"] = json!({"kind":"table","label":"静态表格",
        "columns":[{"key":"label","label":"字段"}],
        "data":[{"kind":"store","label":"值","key":"status"}]
    });
    let m = read(&package).unwrap();
    assert_eq!(m.ui[0].store_keys().count(), 0);
}

#[test]
fn store_nodes_reject_undeclared_keys_mixed_sources_and_form_targets() {
    let mut package = store_bundle();
    for invalid in [
        json!({"kind":"store","label":"未知","key":"unknown"}),
        json!({"kind":"store","label":"通配","key":"*"}),
        json!({"kind":"store","key":"status"}),
        json!({"kind":"store","label":"模板","key":"{{result}}"}),
        json!({"kind":"store","label":"路径","key":"status","path":"name"}),
        json!({"kind":"store","label":"转义","key":"status","path":"/~2"}),
        json!({"kind":"store","label":"回填","key":"status","field":"target"}),
        json!({"kind":"store","label":"动作","key":"status","action":"echo"}),
        json!({"kind":"store","label":"脚本","key":"status","script":"render()"}),
        json!({"kind":"store","label":"来源","key":"status","from":"source"}),
        json!({"kind":"list","label":"无来源","store":"status"}),
        json!({"kind":"list","label":"无标识","from":"store"}),
        json!({"kind":"list","label":"未知","from":"store","store":"unknown"}),
        json!({"kind":"list","label":"回填","from":"store","store":"status","field":"target"}),
        json!({"kind":"tree","label":"频道","from":"store","store":"metrics","channel":"devices"}),
        json!({"kind":"tree","label":"固定","from":"store","store":"metrics","data":[]}),
        json!({"kind":"chart","label":"路径","from":"store","store":"metrics","path":"bad","variant":"line"}),
        json!({"kind":"table","label":"回填","from":"store","store":"status","columns":[{"key":"value","label":"值"}],"field":"target","selectKey":"value"}),
    ] {
        package["ui"][0]["view"] = json!({"kind":"row","children":[
            {"kind":"input","id":"target","label":"目标"},invalid
        ]});
        assert!(read(&package).is_err(), "{invalid}");
    }
    let mut label = store_bundle();
    label["ui"][1] = json!({"id":"extra","label":"模型","slot":"agent.model.label","mode":"replace",
        "inline":{"kind":"store","label":"覆盖名称","key":"status"}
    });
    assert!(read(&label).is_err());
    let mut source = store_bundle();
    source["ui"][1] = json!({"id":"extra","label":"消息","slot":"agent.message.body","mode":"replace",
        "inline":{"kind":"list","label":"原文","from":"source","store":"status"}
    });
    assert!(read(&source).is_err());
    let mut plain = bundle();
    plain["api"] = json!("^2.11");
    plain["ui"][0]["view"] = json!({"kind":"store","key":"status","label":"进度"});
    assert!(read(&plain).is_err());
}

#[test]
fn store_nodes_cannot_be_added_by_catalog_even_for_a_previously_authorized_store() {
    let base = read(&store_bundle()).unwrap();
    let append = |child: Value| {
        Contributions::parse(json!({"ui":[{
            "id":"live","slot":"app.workspace","label":"扩展",
            "view":{"kind":"row","children":[child]}
        }]}))
        .unwrap()
        .merge(base.clone())
    };
    append(json!({"kind":"list","label":"静态记录","data":["示例"]})).unwrap();
    assert!(append(json!({"kind":"store","label":"标题","key":"status"})).is_err());
    assert!(
        append(json!({"kind":"list","label":"记录","from":"store","store":"metrics"})).is_err()
    );
}

#[test]
fn shared_choices_need_210_even_with_a_broad_version_range() {
    let mut package = bundle();
    package["api"] = json!("^2");
    package["ui"][0]["view"] = json!({"kind":"row","children":[
        {"kind":"input","label":"关键词","id":"query","shared":"tasks.query"},
        {"kind":"select","label":"视图","options":["列表","图表"],"id":"view","shared":"format"},
        {"kind":"toggle","label":"详情","id":"details","shared":"show.details"}
    ]});
    package["ui"][1] = json!({
        "id":"extra","label":"状态栏","slot":"app.status",
        "inline":{"kind":"stack","children":[
            {"kind":"shared","key":"format","label":"当前视图"},
            {"kind":"input","id":"filter","label":"筛选","shared":"tasks.query","initial":"","multiline":false},
            {"kind":"toggle","label":"显示详情","id":"show","shared":"show.details","initial":false},
            {"kind":"select","label":"切换视图","id":"mode","shared":"format","options":["列表","图表"],"initial":"列表"}
        ]}
    });
    let mut m = read(&package).unwrap();
    m.platforms = vec!["windows".into(), "android".into()];
    m.ui[1].platforms = Some(vec!["android".into()]);
    for platform in ["windows", "android"] {
        let current = Device {
            platform,
            api: "2.10.0",
            ..Device::CURRENT
        };
        let old = Device {
            api: "2.9.99",
            ..current
        };
        let releases = [Release {
            manifest: &m,
            withdrawn: false,
        }];
        assert_eq!(current.select_compatible(&m.id, &releases, None), Some(0));
        assert_eq!(old.select_compatible(&m.id, &releases, None), None);
        assert_eq!(
            current.supports_permission("ui:extra", &m),
            platform == "android"
        );
        assert!(matches!(
            m.check_for(old),
            Err(PluginError::Incompatible(_))
        ));
    }
    // 没有只读节点也需要新宿主。普通表单仍兼容以前的接口。
    package["ui"][1]["inline"] = json!({"kind":"text","text":"状态栏"});
    let old = Device {
        api: "2.9.0",
        ..Device::CURRENT
    };
    for field in package["ui"][0]["view"]["children"].as_array().unwrap() {
        let mut single = package.clone();
        single["ui"][0]["view"] = field.clone();
        let m = read(&single).unwrap();
        assert!(m.ui[0].uses_shared_state());
        assert!(!m.ui[1].uses_shared_state());
        assert!(m.check_for(old).is_err());
    }
    for field in package["ui"][0]["view"]["children"].as_array_mut().unwrap() {
        field.as_object_mut().unwrap().remove("shared");
    }
    read(&package).unwrap().check_for(old).unwrap();
}

#[test]
fn shared_choices_reject_conflicting_schemas_and_private_fields() {
    let mut package = bundle();
    package["api"] = json!("^2.10");
    package["ui"][1]["slot"] = json!("app.status");
    package["ui"][0]["view"] = json!({"kind":"stack","children":[
        {"kind":"input","label":"关键词","id":"query","shared":"tasks.query"},
        {"kind":"toggle","label":"详情","id":"details","shared":"details"},
        {"kind":"select","label":"视图","options":["列表","图表"],"id":"view","shared":"format"}
    ]});
    let view = json!({"kind":"shared","label":"视图","key":"format"});
    package["ui"][1]["inline"] = view.clone();
    read(&package).unwrap();
    for bad in [
        json!({"kind":"shared","key":"unknown","label":"无来源"}),
        json!({"kind":"shared","label":"缺少标识"}),
        json!({"kind":"shared","key":"format"}),
        json!({"kind":"shared","key":"format","label":"回填","field":"target"}),
        json!({"kind":"shared","key":"format","label":"读取","path":"/value"}),
        json!({"kind":"toggle","id":"x","label":"错误标识","shared":"{{result}}"}),
        json!({"kind":"toggle","id":"x","label":"错误类型","shared":true}),
        json!({"kind":"toggle","id":"x","label":"错误初值","shared":"details","initial":true}),
        json!({"kind":"toggle","id":"x","label":"类型冲突","shared":"format"}),
        json!({"kind":"select","id":"x","label":"顺序冲突","shared":"format","options":["图表","列表"],"initial":"列表"}),
        json!({"kind":"select","id":"x","label":"初值冲突","shared":"format","options":["列表","图表"],"initial":"图表"}),
        json!({"kind":"input","id":"x","label":"类型冲突","shared":"format"}),
        json!({"kind":"input","id":"x","label":"类型冲突","shared":"details"}),
        json!({"kind":"input","id":"x","label":"初值冲突","shared":"tasks.query","initial":"另一项"}),
        json!({"kind":"input","id":"x","label":"行数冲突","shared":"tasks.query","multiline":true}),
        json!({"kind":"input","id":"x","label":"隐藏换行","shared":"new","initial":"第一行\n第二行"}),
        json!({"kind":"input","id":"x","label":"隐藏回车","shared":"new","initial":"第一行\r第二行"}),
        json!({"kind":"button","action":"echo","label":"返回结果","shared":"raw"}),
        json!({"kind":"output","shared":"raw"}),
    ] {
        package["ui"][1]["inline"] = json!({"kind":"row","children":[
            {"kind":"input","id":"target","label":"目标"}, bad
        ]});
        assert!(read(&package).is_err(), "{bad}");
    }
    package["ui"][1]["inline"] = view;
    package["ui"][1]["slot"] = json!("agent.model.label");
    package["ui"][1]["mode"] = json!("replace");
    assert!(read(&package).is_err());
}

#[test]
fn shared_choices_stay_bound_to_the_installed_declarations() {
    let mut package = bundle();
    package["api"] = json!("^2.10");
    package["services"] = json!({"catalog":{"op":2}});
    package["permissions"]["required"] = json!(["ui:panel", "catalog.publish"]);
    let toggle = json!({"kind":"toggle","label":"详情","id":"show","shared":"detail"});
    package["ui"][0]["view"] = toggle.clone();
    let base = read(&package).unwrap();
    let append = |child: Value| {
        let added = json!({"ui":[
            {"id":"later","slot":"app.status","label":"状态栏",
             "inline":{"kind":"row","children":[child]}}
        ]});
        Contributions::parse(added).unwrap().merge(base.clone())
    };
    append(json!({"kind":"toggle","label":"详情","id":"show"})).unwrap();
    assert!(append(toggle).is_err());
    assert!(append(json!({"kind":"input","label":"关键词","id":"query","shared":"q"})).is_err());
    assert!(append(json!({"kind":"shared","label":"当前详情","key":"detail"})).is_err());
}

#[test]
fn shared_choices_cannot_be_overwritten_by_a_host_operation_or_data_widget() {
    let mut package = bundle();
    package["api"] = json!("^2.10");
    package["permissions"]["optional"] = json!(["ui:extra", "host:draft.read"]);
    package["ui"][1]["slot"] = json!("agent.input.right");
    package["ui"][1]["inline"] = json!({"kind":"stack","children":[
        {"kind":"input","id":"body","label":"文本"},
        {"kind":"toggle","id":"show","label":"详情","shared":"show"},
        {"kind":"select","id":"mode","label":"视图","shared":"layout","options":["默认"]},
        {"kind":"host","operation":"draft.read","label":"读取","field":"body"},
        {"kind":"list","label":"填入","data":["默认"],"field":"body"},
        {"kind":"tree","label":"填入","data":["默认"],"field":"body"},
        {"kind":"table","label":"填入","columns":[{"key":"title","label":"标题"}],"field":"body","selectKey":"title"},
        {"kind":"input","id":"query","label":"关键词","shared":"search"},
        {"kind":"input","id":"notes","label":"备注","shared":"notes","multiline":true,"initial":"甲\n乙"}
    ]});
    read(&package).unwrap();
    for index in 3..=6 {
        for field in ["show", "mode", "query", "notes"] {
            let mut invalid = package.clone();
            invalid["ui"][1]["inline"]["children"][index]["field"] = json!(field);
            assert!(read(&invalid).is_err());
        }
    }
}

#[test]
fn message_parts_and_workspace_panels_raise_the_minimum_only_when_used() {
    let mut package = bundle();
    package["api"] = json!("^2");
    package["ui"][1] = json!({
        "id":"extra","slot":"app.panel.bottom","label":"统计",
        "view":{"kind":"text","text":"本地结果"}
    });
    for (slot, mode, inline, new) in [
        (
            "agent.message.body",
            "replace",
            json!({"kind":"source"}),
            false,
        ),
        (
            "app.workspace.body",
            "wrap",
            json!({"kind":"content"}),
            false,
        ),
        (
            "agent.message.body",
            "replace",
            json!({"kind":"stack","children":[
                {"kind":"row","children":[{"kind":"native","id":"author"},{"kind":"native","id":"time"}]},
                {"kind":"native","id":"body"}
            ]}),
            true,
        ),
        (
            "app.workspace.body",
            "replace",
            json!({"kind":"native","id":"main"}),
            true,
        ),
        (
            "app.workspace.body",
            "wrap",
            json!({"kind":"row","children":[
                {"kind":"pane","id":"extra"}, {"kind":"content"}
            ]}),
            true,
        ),
    ] {
        package["ui"][0] = json!({
            "id":"panel","label":"布局","slot":slot,"mode":mode,"inline":inline
        });
        let mut m = read(&package).unwrap();
        m.platforms = vec!["windows".into(), "android".into()];
        // 只在电脑上可见的可选面板不会让主区在手机上失效。
        m.ui[1].platforms = Some(vec!["windows".into()]);
        let releases = [Release {
            manifest: &m,
            withdrawn: false,
        }];
        for platform in ["windows", "android"] {
            let device = Device {
                platform,
                ..Device::CURRENT
            };
            let old = Device {
                api: "2.8.99",
                ..device
            };
            assert_eq!(device.select_compatible(&m.id, &releases, None), Some(0));
            assert_eq!(
                old.select_compatible(&m.id, &releases, None),
                (!new).then_some(0)
            );
            assert_eq!(
                device.supports_permission("ui:extra", &m),
                platform == "windows"
            );
        }
    }
}

#[test]
fn workspaces_only_embed_distinct_panel_entries_on_a_shared_platform() {
    let mut package = bundle();
    let pane = json!({"kind":"pane","id":"extra"});
    package["ui"][0] = json!({
        "id":"panel","label":"布局","slot":"app.workspace.body","mode":"replace",
        "inline":{"kind":"row","children":[{"kind":"native","id":"main"}, pane]}
    });
    package["ui"][1] = json!({
        "id":"extra","slot":"app.panel.right","label":"工具",
        "view":{"kind":"button","action":"echo","label":"查看"}
    });
    let mut m = read(&package).unwrap();
    assert!(m.ui[1].allows_action("echo"));
    assert!(!m.ui[0].allows_action("echo"));
    m.platforms = vec!["windows".into(), "android".into()];
    m.ui[0].platforms = Some(vec!["android".into()]);
    m.ui[1].platforms = Some(vec!["windows".into()]);
    assert!(m.check_ui().is_err());
    for bad in [
        json!({"kind":"pane","id":"panel"}),
        json!({"kind":"pane","id":"missing"}),
        json!({"kind":"pane","id":"plugin:other:extra"}),
        json!({"kind":"pane","id":"extra","action":"echo"}),
        json!({"kind":"stack","children":[pane,pane]}),
        json!({"kind":"native","id":"body"}),
    ] {
        let mut copy = package.clone();
        copy["ui"][0]["inline"] = bad.clone();
        assert!(read(&copy).is_err(), "{bad}");
    }
    for target in [
        "app.workspace",
        "app.workspace.tab",
        "settings.category",
        "plugin:other:part",
    ] {
        let mut copy = package.clone();
        copy["ui"][1]["slot"] = json!(target);
        assert!(read(&copy).is_err(), "{target}");
    }
    let mut page = package.clone();
    page["ui"][1]["view"] = pane.clone();
    assert!(read(&page).is_err());
    package["ui"][0]["slot"] = json!("agent.message.body");
    for bad in [
        pane,
        json!({"kind":"native","id":"main"}),
        json!({"kind":"native","id":"reasoning"}),
        json!({"kind":"native","id":"body","field":"value"}),
    ] {
        package["ui"][0]["inline"] = bad;
        assert!(read(&package).is_err());
    }
}

#[test]
fn conversation_cards_need_28_a_non_wildcard_type_and_an_own_tool() {
    let mut v = bundle();
    v["api"] = json!("^2");
    v["ui"][0] = json!({
        "id":"panel","slot":"agent.card","key":"report","label":"巡检报告","mode":"replace",
        "inline":{"kind":"source","path":"/fields/count","format":"badge"}
    });
    assert!(read(&v).is_err(), "普通页面不能注册工具卡片");
    v["permissions"]["required"] = json!(["ui:panel", "tool:lookup"]);
    v["services"] = json!({"tools":[{
        "id":"lookup","name":"巡检","description":"查询状态","op":2,
        "parameters":{"type":"object","properties":{}}
    }]});
    let mut m = read(&v).unwrap();
    m.platforms = vec!["windows".into(), "android".into()];
    let releases = [Release {
        manifest: &m,
        withdrawn: false,
    }];
    for platform in ["windows", "android"] {
        let current = Device {
            platform,
            ..Device::CURRENT
        };
        let old = Device {
            api: "2.7.99",
            ..current
        };
        assert_eq!(old.select_compatible(&m.id, &releases, None), None);
        assert_eq!(current.select_compatible(&m.id, &releases, None), Some(0));
    }
    for key in [
        Value::Null,
        json!("*"),
        json!("plugin:other:report"),
        json!("../file"),
    ] {
        v["ui"][0]["key"] = key;
        assert!(read(&v).is_err());
    }
}

#[test]
fn layout_slots_require_27_even_with_broad_api_and_are_platform_specific() {
    for slot in [
        "agent.composer",
        "agent.timeline",
        "app.header",
        "app.sidebar.body",
        "app.workspace.body",
        "app.panel.right",
        "app.panel.bottom",
        "settings.category",
    ] {
        let mut v = bundle();
        v["api"] = json!("^2");
        let content = !slot.starts_with("app.panel.") && slot != "settings.category";
        let mut entry = json!({"id":"panel","slot":slot,"label":"界面"});
        if content {
            entry["mode"] = json!("wrap");
            entry["inline"] = json!({"kind":"content"});
        } else {
            entry["view"] = json!({"kind":"text","text":"列表"});
        }
        v["ui"][0] = entry;
        let mut m = read(&v).unwrap_or_else(|e| panic!("{slot} {e}"));
        m.platforms = vec!["windows".into(), "android".into()];
        let releases = [Release {
            manifest: &m,
            withdrawn: false,
        }];
        for platform in ["windows", "android"] {
            let current = Device {
                platform,
                ..Device::CURRENT
            };
            let old = Device {
                api: "2.6.99",
                ..current
            };
            assert_eq!(
                old.select_compatible(&m.id, &releases, None),
                None,
                "{slot}"
            );
            assert_eq!(current.select_compatible(&m.id, &releases, None), Some(0));
            let mut one = m.clone();
            one.ui[0].platforms = Some(vec![platform.to_owned()]);
            one.check_for(current).unwrap();
            let other = Device {
                platform: if platform == "android" {
                    "windows"
                } else {
                    "android"
                },
                ..current
            };
            assert!(matches!(
                one.check_for(other),
                Err(PluginError::Incompatible(_))
            ));
        }
        if content {
            v["ui"][0]["mode"] = json!("replace");
            assert!(read(&v).is_err());
            v["ui"][0]["inline"] = json!({"kind":"text","text":"替换"});
            read(&v).unwrap();
            v["ui"][0]["mode"] = json!("add");
        } else {
            v["ui"][0]["presentation"] = json!("float");
        }
        assert!(read(&v).is_err(), "{slot}");
    }
}

#[test]
fn new_slots_and_file_or_terminal_operations_require_26_on_both_platforms() {
    for (slot, operation) in [
        ("app.workspace.tab", None),
        ("app.sidebar.inline", None),
        ("settings.inline", None),
        ("agent.empty", None),
        ("terminal.tab", Some("terminal.inspect")),
        ("files.menu", Some("files.list")),
        ("files.menu", Some("files.mkdir")),
        ("files.menu", Some("files.rename")),
    ] {
        let mut v = bundle();
        let mut entry = json!({"id":"panel","slot":slot,"label":"测试"});
        if slot == "agent.empty" {
            entry["mode"] = json!("replace");
        }
        let content = if let Some(op) = operation {
            v["permissions"]["optional"] = json!(["ui:extra", format!("host:{op}")]);
            json!({"kind":"host","operation":op,"label":"执行"})
        } else {
            json!({"kind":"text","text":"内容"})
        };
        entry[if slot.ends_with(".tab") || slot == "files.menu" {
            "view"
        } else {
            "inline"
        }] = content;
        v["ui"][0] = entry;
        let mut m = read(&v).unwrap_or_else(|e| panic!("{slot} {operation:?} {e}"));
        m.platforms = vec!["windows".into(), "android".into()];
        for platform in ["windows", "android"] {
            let current = Device {
                platform,
                ..Device::CURRENT
            };
            let old = Device {
                api: "2.5.99",
                ..current
            };
            assert!(matches!(
                m.check_for(old),
                Err(PluginError::Incompatible(_))
            ));
            m.check_for(current).unwrap();
        }
        if slot == "app.workspace.tab" {
            v["ui"][0]["presentation"] = json!("float");
            assert!(read(&v).is_err());
        }
    }
}

fn host_panel() -> Value {
    let mut m = bundle();
    m["api"] = json!("^2.5");
    m["ui"][0]["slot"] = json!("agent.input.left");
    m["permissions"]["optional"] = json!(["ui:extra", "host:draft.read", "host:draft.insert"]);
    m["ui"][0]["view"] = json!({"kind":"stack","children":[
        {"kind":"host","operation":"draft.read","label":"取草稿","field":"editor"},
        {"kind":"input","id":"editor","label":"原文"},
        {"kind":"row","children":[
            {"kind":"host","operation":"draft.insert","label":"插入","input":"{{values.editor}}"},
            {"kind":"host","operation":"draft.insert","label":"另起一行","input":"\n"}
        ]}
    ]});
    m
}

#[test]
fn host_buttons_need_an_exact_permission_and_a_local_text_field() {
    let m = read(&host_panel()).unwrap();
    let grants = ["ui:panel".into(), "host:draft.insert".into()];
    m.check_grants(&grants).unwrap();
    assert_eq!(
        m.ui[0].granted_host_operations(&grants).collect::<Vec<_>>(),
        ["draft.insert"]
    );
    assert!(!m.ui[0].allows_action("draft.insert"));
    assert!(m.ui[1].granted_host_operations(&grants).next().is_none());
    for (name, value) in [
        ("label", json!("")),
        ("operation", json!("host:draft.read")),
        ("operation", json!("*")),
        ("operation", json!("{{values.editor}}")),
        ("field", json!("elsewhere")),
        ("field", json!(null)),
        ("input", json!({})),
        ("action", json!("echo")),
        ("children", json!([])),
    ] {
        let mut invalid = host_panel();
        invalid["ui"][0]["view"]["children"][0][name] = value;
        assert!(read(&invalid).is_err(), "{invalid}");
    }
    for permissions in [
        json!(["ui:extra", "host:draft.insert"]),
        json!(["ui:extra", "host:draft.read", "host:*"]),
        json!([
            "ui:extra",
            "host:draft.read",
            "host:draft.insert",
            "host:chat.send"
        ]),
    ] {
        let mut invalid = host_panel();
        invalid["permissions"]["optional"] = permissions;
        assert!(matches!(read(&invalid), Err(PluginError::Invalid(_))));
    }
    let mut invalid = host_panel();
    invalid["ui"][0]["view"]["children"][1] = json!({"kind":"toggle","id":"editor","label":"选择"});
    assert!(read(&invalid).is_err());
    // inline 有同名输入框也不能替代 view 自己的字段。
    invalid["ui"][0]["inline"] = json!({"kind":"row","children":[
        {"kind":"input","id":"editor","label":"草稿"},
        {"kind":"open","label":"展开"}
    ]});
    invalid["ui"][0]["view"]["children"][1] = json!({"kind":"output"});
    assert!(read(&invalid).is_err());
    invalid["ui"][0]["view"]["children"][0]
        .as_object_mut()
        .unwrap()
        .remove("field");
    assert!(read(&invalid).is_ok());
    let mut future = host_panel();
    future["permissions"]["optional"][1] = json!("host:unsupported");
    future["ui"][0]["view"]["children"][0]["operation"] = json!("unsupported");
    assert!(read(&future).is_err());
}

#[test]
fn host_operation_must_exist_on_this_device_even_across_api_upgrades() {
    let mut old = bundle();
    old["permissions"]["optional"] = json!(["ui:extra", "host:draft.read"]);
    let reserved = read(&old).unwrap();
    assert!(reserved.check_grants(&["ui:panel".into()]).is_ok());
    assert!(reserved
        .check_grants(&["ui:panel".into(), "host:draft.read".into()])
        .is_err());

    let win = Device {
        platform: "windows",
        ..Device::CURRENT
    };
    let phone = Device {
        platform: "android",
        ..Device::CURRENT
    };
    let mut m = read(&host_panel()).unwrap();
    m.api = "^2".into();
    m.platforms = vec!["windows".into(), "android".into()];
    m.ui[0].platforms = Some(vec!["windows".into()]);
    m.permissions.required = vec!["host:draft.read".into()];
    m.permissions.optional = vec![
        "ui:panel".into(),
        "ui:extra".into(),
        "host:draft.insert".into(),
    ];
    let releases = [Release {
        manifest: &m,
        withdrawn: false,
    }];
    assert_eq!(win.select_compatible(&m.id, &releases, None), Some(0));
    for device in [
        phone,
        Device {
            api: "2.4.99",
            ..win
        },
        Device {
            permissions: &["ui:*"],
            ..win
        },
        Device {
            permissions: &["host:*", "ui:extra"],
            ..win
        },
    ] {
        assert_eq!(device.select_compatible(&m.id, &releases, None), None);
    }
    m.permissions.optional.append(&mut m.permissions.required);
    assert!(m.check_for(phone).is_ok());
    assert!(!phone.supports_permission("host:draft.read", &m));
    assert!(win.supports_permission("host:draft.read", &m));
    m.ui[1].inline = Some(json!({"kind":"host","operation":"draft.read","label":"取草稿"}));
    assert!(!phone.supports_permission("host:draft.read", &m));
    m.ui[1].slot = "agent.input.right".into();
    assert!(phone.supports_permission("host:draft.read", &m));
    assert!(!phone.supports_permission("host:draft.insert", &m));
}

#[test]
fn required_button_needs_a_matching_target_on_the_same_platform() {
    let win = Device {
        platform: "windows",
        ..Device::CURRENT
    };
    let phone = Device {
        platform: "android",
        ..Device::CURRENT
    };
    let mut m = read(&host_panel()).unwrap();
    m.platforms = vec!["windows".into(), "android".into()];
    m.ui[0].platforms = Some(vec!["windows".into()]);
    m.ui[1].platforms = Some(vec!["android".into()]);
    m.ui[1].slot = "app.workspace".into();
    m.ui[1].inline = None;
    m.ui[1].view = Some(json!({"kind":"host","operation":"draft.read","label":"取草稿"}));
    m.permissions.required = vec!["host:draft.read".into()];
    m.permissions.optional = vec![
        "ui:panel".into(),
        "ui:extra".into(),
        "host:draft.insert".into(),
    ];
    let releases = [Release {
        manifest: &m,
        withdrawn: false,
    }];
    assert_eq!(win.select_compatible(&m.id, &releases, None), Some(0));
    assert_eq!(phone.select_compatible(&m.id, &releases, None), None);
    assert!(matches!(
        m.check_for(phone),
        Err(PluginError::Incompatible(_))
    ));

    m.permissions.optional.append(&mut m.permissions.required);
    m.check_for(phone).unwrap();
    assert!(!phone.supports_permission("host:draft.read", &m));
    assert!(m.ui[1]
        .granted_host_operations(&["host:draft.read".into()])
        .next()
        .is_none());
    m.ui[1].slot = "agent.message.after".into();
    assert!(phone.supports_permission("host:draft.read", &m));
    m.check_for(phone).unwrap();
}

#[test]
fn independent_grants_preserve_existing_manifests_without_new_authority() {
    let m = read(&bundle()).unwrap();
    assert!(m.check_grants(&m.permissions.required).is_ok());
    assert!(m
        .check_grants(&["ui:panel".into(), "ui:extra".into()])
        .is_ok());
    for grants in [
        vec![],
        vec!["ui:extra"],
        vec!["ui:panel", "ui:*"],
        vec!["ui:panel", "ui:other"],
    ] {
        assert!(m
            .check_grants(&grants.into_iter().map(String::from).collect::<Vec<_>>())
            .is_err());
    }
    assert!(m.ui[0].allows_action("echo"));
    assert!(!m.ui[0].allows_action("other"));
    assert!(!m.ui[1].allows_action("echo"));

    let mut old = manifest();
    old.permissions.optional.push("ui:panel".into());
    let mut value = serde_json::to_value(&old).unwrap();
    assert!(value.get("ui").is_none());
    assert_eq!(read(&value).unwrap(), old);
    assert!(old.check_grants(&[]).is_ok());
    assert!(matches!(
        old.check_grants(&["ui:panel".into()]),
        Err(PluginError::Denied(_))
    ));
    value["ui"] = json!([]);
    assert!(matches!(read(&value), Err(PluginError::Invalid(_))));
    value["api"] = json!("^2.4");
    assert!(read(&value).unwrap().ui.is_empty());
}

#[test]
fn entry_identity_and_permissions_are_one_to_one() {
    for (path, value) in [
        ("/permissions/required/0", json!("ui:*")),
        ("/permissions/required/0", json!("ui:missing")),
        ("/permissions/optional", json!([])),
        (
            "/permissions/optional",
            json!(["ui:extra", "ui:unexpected"]),
        ),
        ("/ui/1/id", json!("panel")),
        ("/ui/1/id", json!("a:b")),
        ("/ui/0/label", json!("\u{202e}危险")),
        ("/ui/0/slot", json!("unknown")),
        ("/ui/1/slot", json!("plugin:demo")),
        ("/ui/1/slot", json!("plugin:demo:")),
        ("/ui/1/slot", json!("plugin:demo:child:extra")),
        ("/ui/1/slot", json!("plugin:../owner:child")),
    ] {
        let mut m = bundle();
        *m.pointer_mut(path).unwrap() = value.clone();
        assert!(
            matches!(read(&m), Err(PluginError::Invalid(_))),
            "{path} {value}"
        );
    }
}

#[test]
fn ui_accepts_named_fields_only_and_does_not_resolve_duplicate_json_keys() {
    for (field, value) in [
        ("mode", json!(null)),
        ("web", json!(["<p>你好</p>", null, null, []])),
        ("web", json!({"html":"hi","css":null})),
        ("web", json!({"html":"hi","unexpected":true})),
        ("script", json!("unknown")),
        ("order", json!(1.5)),
        ("order", json!(i64::MAX)),
    ] {
        let mut m = bundle();
        m["ui"][0].as_object_mut().unwrap().remove("view");
        m["ui"][0]["web"] = json!({"html":"<strong>离线</strong>"});
        m["ui"][0][field] = value.clone();
        assert!(
            matches!(read(&m), Err(PluginError::Invalid(_))),
            "{field} {value}"
        );
    }
    let mut positional = bundle();
    positional["ui"][1] = json!(["extra","app.status","扩展",null,null,null,null,null,null,{"kind":"text","text":"hi"},null,null]);
    assert!(matches!(read(&positional), Err(PluginError::Invalid(_))));
    for original in [r#""slot":"app.workspace""#, r#""action":"echo""#] {
        let raw = bundle()
            .to_string()
            .replace(original, &format!("{original},{original}"));
        assert!(matches!(
            parse(&archive(raw.as_bytes())),
            Err(PluginError::Invalid(_))
        ));
    }
}

#[test]
fn checks_slot_modes_key_semantics_and_shortcuts_before_mounting() {
    for (slot, key, valid) in [
        ("agent.message.after", "user", true),
        ("agent.message.after", "assistant", true),
        ("agent.message.after", "system", false),
        ("agent.tool.after", "custom.tool", true),
        ("agent.tool.after", "plugin:demo:echo", true),
        ("agent.tool.after", "plugin:demo", false),
        ("agent.tool.after", "plugin:wrong/id:echo", false),
        ("files.menu", "png", true),
        ("files.menu", "folder", true),
        ("files.menu", ".png", false),
        ("files.menu", "PNG", false),
        ("files.menu", "../../key", false),
        ("app.status", "unmatched", false),
        ("plugin:example.workspace:tools", "unexpected", false),
    ] {
        let mut m = bundle();
        m["ui"][0]["slot"] = json!(slot);
        m["ui"][0]["key"] = json!(key);
        assert_eq!(read(&m).is_ok(), valid, "{slot} {key}");
    }
    for (key, valid) in [
        ("Mod+Shift+P", true),
        ("Mod+Alt+Shift+9", true),
        ("Alt+J", true),
        ("Alt+Shift+Mod+S", false),
        ("Mod++A", false),
        ("Alt+Alt+Q", false),
        ("Mod+z", false),
        ("Shift+Q", false),
        ("Ctrl+F", false),
        ("Mod+F11", false),
        ("Mod+", false),
    ] {
        let mut m = bundle();
        m["ui"][0]["shortcut"] = json!(key);
        assert_eq!(read(&m).is_ok(), valid, "{key}");
    }
    for (index, field, value) in [
        (0usize, "mode", "wrap"),
        (0, "mode", "replace"),
        (0, "mode", "unknown"),
        (0, "presentation", "window"),
        (1, "mode", "replace"),
        (1, "presentation", "page"),
        (1, "shortcut", "Alt+J"),
    ] {
        let mut m = bundle();
        m["ui"][index][field] = json!(value);
        assert!(
            matches!(read(&m), Err(PluginError::Invalid(_))),
            "{field} {value}"
        );
    }
    let mut scoped = bundle();
    scoped["ui"][0]["slot"] = json!("files.menu");
    scoped["ui"][0]["shortcut"] = json!("Mod+K");
    assert!(matches!(read(&scoped), Err(PluginError::Invalid(_))));
}

#[test]
fn web_actions_are_scoped_to_the_page_and_must_be_declared() {
    let mut m = bundle();
    m["ui"][0]["web"] =
        json!({"html":"<button data-action='echo'>回声</button>","actions":["echo"]});
    assert!(read(&m).is_err());
    m["ui"][0].as_object_mut().unwrap().remove("view");
    for mode in ["page", "panel", "dialog", "float"] {
        m["ui"][0]["presentation"] = json!(mode);
        let manifest = read(&m).unwrap();
        assert!(manifest.ui[0].allows_action("echo"));
        assert!(!manifest.ui[0].allows_action("missing"));
        assert!(!manifest.ui[1].allows_action("echo"));
    }
    for actions in [json!(["echo", "echo"]), json!(["missing"]), json!(["*"])] {
        m["ui"][0]["web"]["actions"] = actions;
        assert!(matches!(read(&m), Err(PluginError::Invalid(_))));
    }
    m["ui"][0]["web"] = json!({"html":" "});
    assert!(matches!(read(&m), Err(PluginError::Invalid(_))));
    m["ui"][0]["web"] = json!({"html":"<p>静态</p>"});
    assert!(!read(&m).unwrap().ui[0].allows_action("echo"));
}

#[test]
fn single_platform_or_mixed_entries_filter_per_device_before_download_and_grant() {
    let portable = Device {
        platform: "windows",
        ..Device::CURRENT
    };
    let phone = Device {
        platform: "android",
        ..Device::CURRENT
    };
    let mut m = bundle();
    m["platforms"] = json!(["windows", "android", Device::CURRENT.platform]);
    if ["windows", "android"].contains(&Device::CURRENT.platform) {
        m["platforms"] = json!(["windows", "android"]);
    }
    let other = if Device::CURRENT.platform == "android" {
        "windows"
    } else {
        "android"
    };
    m["ui"][1]["platforms"] = json!([other]);
    let mut ui = read(&m).unwrap();
    assert!(!ui.ui[1].supports(Device::CURRENT.platform));
    assert!(ui.check_grants(&ui.permissions.required).is_ok());
    assert!(ui
        .check_grants(&["ui:panel".into(), "ui:extra".into()])
        .is_err());
    for platforms in [json!([]), json!(["android", "android"]), json!(["unknown"])] {
        m["ui"][1]["platforms"] = platforms;
        assert!(matches!(read(&m), Err(PluginError::Invalid(_))));
    }
    ui.ui[1].platforms = Some(vec!["android".into()]);
    ui.ui[0].platforms = Some(vec!["windows".into()]);
    assert!(ui.check_for(portable).is_ok());
    assert!(matches!(
        ui.check_for(phone),
        Err(PluginError::Incompatible(_))
    ));
    ui.permissions
        .optional
        .push(ui.permissions.required.pop().unwrap());
    assert!(ui.check_for(phone).is_ok());

    // 无需手动操作或双端专用代码，纯界面插件也须至少有一项本机可用的入口。
    ui.actions.clear();
    ui.ui[0].view = Some(json!({"kind":"text","text":"桌面面板"}));
    ui.api = "^2".into();
    assert!(ui.check_for(phone).is_ok() && ui.check_for(portable).is_ok());
    let mut win_only = ui.clone();
    win_only.version = "2.0.0".into();
    win_only.ui[1].platforms = Some(vec!["windows".into()]);
    let releases = [&ui, &win_only].map(|manifest| Release {
        manifest,
        withdrawn: false,
    });
    assert_eq!(phone.select_compatible(&ui.id, &releases, None), Some(0));
    assert_eq!(portable.select_compatible(&ui.id, &releases, None), Some(1));
    for restricted in [
        Device {
            api: "2.3.99",
            ..phone
        },
        Device {
            permissions: &[],
            ..portable
        },
        Device {
            permissions: &["ui:panel"],
            ..phone
        },
    ] {
        assert_eq!(restricted.select_compatible(&ui.id, &releases, None), None);
    }
}
