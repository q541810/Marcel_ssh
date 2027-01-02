//! 用同一份安装包验证刷新、回读及撤销，动态权限只归属于目录内的入口。
use super::{CatalogSpec, Contributions};
use crate::plugins::package::{
    parse, read_ui_manifest,
    tests::{archive, manifest},
    Device, Manifest, PluginError, CATALOG_PUBLISH, MODEL_PROVIDER, NETWORK_REQUEST,
};
use serde_json::{json, Value};

fn base() -> Value {
    let mut m = serde_json::to_value(manifest()).unwrap();
    m["api"] = json!("^2");
    m["permissions"] = json!({"required":[CATALOG_PUBLISH],"optional":[]});
    m["services"] = json!({"catalog":{"op":2,"live":true}});
    m
}

fn read(m: &Value) -> Manifest {
    parse(&archive(&serde_json::to_vec(m).unwrap()))
        .unwrap()
        .manifest
}

fn network() -> Value {
    let mut m = base();
    m["services"]["catalog"]["models"] = json!(true);
    m["services"]["resources"] = json!(["network"]);
    m["permissions"]["required"] = json!([CATALOG_PUBLISH, MODEL_PROVIDER, NETWORK_REQUEST]);
    m
}

fn model() -> Value {
    json!({"id":"cloud","name":"模型","route":"$network","modelsOp":3,"requestOp":4,"eventOp":5})
}

#[test]
fn live_is_explicit_and_legacy_serialization_remains_readable() {
    for spec in [json!({"op":2}), json!({"op":2,"live":false})] {
        let parsed: CatalogSpec = serde_json::from_value(spec).unwrap();
        assert!(!parsed.live);
        assert_eq!(
            serde_json::to_value(parsed).unwrap(),
            json!({"op":2,"models":false})
        );
    }
    for bad in [json!(null), json!(1), json!("true")] {
        assert!(serde_json::from_value::<CatalogSpec>(json!({"op":2,"live":bad})).is_err());
    }
    let mut m = read(&base());
    assert_eq!(
        serde_json::to_value(&m).unwrap()["services"]["catalog"]["live"],
        true
    );
    m.platforms = vec!["windows".into(), "android".into()];
    for platform in ["windows", "android"] {
        let old = Device {
            platform,
            api: "2.14.99",
            ..Device::CURRENT
        };
        assert!(matches!(
            m.check_for(old),
            Err(PluginError::Incompatible(_))
        ));
        m.check_for(Device {
            api: "2.15.0",
            ..old
        })
        .unwrap();
        let mut legacy = m.clone();
        legacy
            .services
            .as_mut()
            .unwrap()
            .catalog
            .as_mut()
            .unwrap()
            .live = false;
        legacy.check_for(old).unwrap();
    }
    assert!(Contributions::parse(json!({"catalog":{"op":2,"live":true}})).is_err());
}

#[test]
fn network_catalog_requires_original_resources_permissions_and_the_actual_grant() {
    let m = network();
    let base = read(&m);
    assert!(base.services.as_ref().unwrap().routes.is_empty());
    let live = Contributions::parse(json!({"modelProviders":[model()]})).unwrap();
    let approved = live.merge(base.clone()).unwrap();
    assert!(live.permissions().is_empty());
    live.check_routes(&base.permissions.required).unwrap();
    approved.check_grants(&base.permissions.required).unwrap();
    assert!(approved.services.as_ref().unwrap().model_providers[0].uses_network());
    for grant in [
        "network:$network",
        "network:network",
        "network:*",
        MODEL_PROVIDER,
    ] {
        assert!(live.check_routes(&[grant.into()]).is_err());
    }
    assert!(live.check_routes(&[]).is_err());
    for (path, value) in [
        ("/services/catalog/live", json!(false)),
        ("/services/resources", json!([])),
        (
            "/permissions/required",
            json!([CATALOG_PUBLISH, NETWORK_REQUEST]),
        ),
        (
            "/permissions/required",
            json!([CATALOG_PUBLISH, MODEL_PROVIDER]),
        ),
    ] {
        let mut bad = m.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let bad: Manifest = serde_json::from_value(bad).unwrap();
        assert!(bad.check().is_err(), "{path}");
        assert!(live.merge(bad).is_err(), "{path}");
    }
    let mut no_models = m;
    no_models["services"]["catalog"]["models"] = json!(false);
    no_models["permissions"]["required"] = json!([CATALOG_PUBLISH, NETWORK_REQUEST]);
    assert!(live.merge(read(&no_models)).is_err());
}

#[test]
fn fixed_and_network_model_permissions_do_not_substitute_for_each_other() {
    let mut m = network();
    m["services"]["routes"] = json!([{
        "id":"chat", "name":"原路由", "method":"POST", "endpoint":"https://example.invalid/chat"
    }]);
    m["permissions"]["optional"] = json!(["network:chat"]);
    let mixed = Contributions::parse(json!({"modelProviders":[model(),{
        "id":"fixed","name":"固定模型","route":"chat","modelsOp":6,"requestOp":7,"eventOp":8
    }]}))
    .unwrap();
    mixed.merge(read(&m)).unwrap();
    for grant in [NETWORK_REQUEST, "network:chat"] {
        assert!(mixed.check_routes(&[grant.into()]).is_err());
    }
    mixed
        .check_routes(&[NETWORK_REQUEST.into(), "network:chat".into()])
        .unwrap();
    m["permissions"] = json!({"required":[MODEL_PROVIDER,CATALOG_PUBLISH],"optional":["network:chat",NETWORK_REQUEST]});
    assert!(mixed.merge(read(&m)).is_err());
}

fn component_base() -> Value {
    let mut m = base();
    m["permissions"]["optional"] = json!([
        "ui:badge",
        "ui:panel",
        "component.use:remote",
        "host:ui.notify",
        "store:status"
    ]);
    m["services"]["stores"] = json!([{"id":"status","name":"状态"}]);
    m["ui"] = json!([
        {"id":"badge","slot":"ui.component","version":"1.0.0","label":"静态徽标",
         "view":{"kind":"badge","text":"{{props.label}}"}},
        {"id":"panel","slot":"app.workspace","label":"面板","view":{"kind":"stack","children":[
            {"kind":"component","id":"remote","version":"^1"},
            {"kind":"input","label":"搜索","id":"query","shared":"query"},
            {"kind":"host","label":"提示","operation":"ui.notify"}
        ]}}
    ]);
    m
}

fn layout() -> Value {
    json!({"ui":[
        {"id":"choose","slot":"ui.component","label":"选择器","version":"1.0.0",
         "events":{"chosen":{"type":"object","properties":{"item":{"type":"string"}}}},
         "view":{"kind":"stack","children":[
             {"kind":"component","id":"badge","props":{"label":"{{props.title}}"}},
             {"kind":"input","id":"item","label":"选项"},
             {"kind":"emit","event":"chosen","label":"选择","value":{"item":"{{values.item}}"}},
             {"kind":"outlet","id":"after","fallback":{"kind":"text","text":"备用"}}
         ]},"narrow":{"kind":"component","id":"remote","version":"^1"}},
        {"id":"page","slot":"app.workspace","label":"入口","view":{"kind":"stack","children":[
            {"kind":"input","id":"name","label":"名称"},
            {"kind":"component","id":"choose","props":{"title":"{{values.name}}"},
             "on":{"chosen":{"field":"name","path":"/item"}},
             "slots":{"after":{"kind":"component","id":"remote","version":"^1"}}},
            {"kind":"button","action":"echo","label":"提交","input":"{{values.name}}"}
        ]}}
    ]})
}

#[test]
fn component_assembly_reuses_static_imports_and_rechecks_only_changed_definitions() {
    let original = component_base();
    let package = read(&original);
    let mut payload = layout();
    let live = Contributions::parse(payload.clone()).unwrap();
    let merged = live.merge(package.clone()).unwrap();
    assert_eq!(live.permissions(), ["ui:choose", "ui:page"]);
    assert!(merged.ui[2].is_component());
    for entry in &merged.ui[2..] {
        assert_eq!(
            entry.component_imports().collect::<Vec<_>>(),
            [("remote", "^1")]
        );
    }
    assert!(merged.ui[3].allows_action("echo"));
    let mut grants = vec![
        CATALOG_PUBLISH.into(),
        "ui:badge".into(),
        "component.use:remote".into(),
    ];
    grants.extend(live.permissions());
    merged.check_grants(&grants).unwrap();
    payload["ui"][0]["narrow"] = json!({"kind":"text","text":"新版"});
    let next = Contributions::parse(payload).unwrap();
    next.merge(package.clone()).unwrap();
    let before = live.entries();
    let after = next.entries();
    assert_ne!(before["ui:choose"], after["ui:choose"]);
    assert_eq!(before["ui:page"], after["ui:page"]);
    let mut legacy = original;
    legacy["services"]["catalog"]
        .as_object_mut()
        .unwrap()
        .remove("live");
    assert!(live.merge(read(&legacy)).is_err());
    assert_eq!(
        Contributions::default().merge(package.clone()).unwrap(),
        package
    );
}

#[test]
fn live_ui_never_adds_host_buttons_scripts_shared_inputs_or_store_bindings() {
    let mut m = component_base();
    let package = read(&m);
    let entry = |view: Value| {
        Contributions::parse(
            json!({"ui":[{"id":"more","slot":"app.workspace","label":"更多","view":view}]}),
        )
        .unwrap()
    };
    let host = entry(json!({"kind":"host","operation":"ui.notify","label":"提示"}));
    assert!(host.merge(package.clone()).is_err());
    m["services"]["catalog"]
        .as_object_mut()
        .unwrap()
        .remove("live");
    host.merge(read(&m)).unwrap();
    for view in [
        json!({"kind":"input","label":"搜索","id":"query","shared":"query"}),
        json!({"kind":"shared","key":"query","label":"搜索"}),
        json!({"kind":"component","id":"badge","store":"status"}),
        json!({"kind":"component","id":"badge","fallback":{"kind":"component","id":"badge","store":"status"}}),
        json!({"kind":"component","id":"remote","version":"^2"}),
        json!({"kind":"component","id":"missing","version":"^1"}),
        json!({"kind":"component","id":"badge","slots":{"x":{"kind":"host","operation":"ui.notify","label":"通知"}}}),
        json!({"kind":"button","label":"隐藏操作","action":"hidden"}),
    ] {
        assert!(
            entry(view.clone()).merge(package.clone()).is_err(),
            "{view}"
        );
    }
    let mut payload = layout();
    let component = payload["ui"][0].as_object_mut().unwrap();
    component.remove("view");
    component.remove("narrow");
    component.insert("web".into(), json!({"html":"<b>示例</b>","script":"0"}));
    assert!(Contributions::parse(payload)
        .unwrap()
        .merge(package)
        .is_err());
}

#[test]
fn dynamic_component_cannot_activate_reserved_sharing_or_import_grants() {
    for (permission, entry) in [
        (
            "component.share:item",
            json!({"id":"item","label":"项目","slot":"ui.component","version":"1.0.0","view":{"kind":"text","text":"示例"}}),
        ),
        (
            "component.use:item",
            json!({"id":"page","label":"页面","slot":"app.workspace","view":{"kind":"component","id":"item","version":"^1"}}),
        ),
    ] {
        let mut m = base();
        m["permissions"]["optional"] = json!([permission]);
        let package = read(&m);
        let live = Contributions::parse(json!({"ui":[entry]})).unwrap();
        assert!(live.merge(package).is_err(), "{permission}");
    }
}

#[test]
fn approved_snapshot_rebuilds_from_identical_archive_and_replaces_all_four_groups() {
    let bytes = archive(&serde_json::to_vec(&network()).unwrap());
    let package = parse(&bytes).unwrap();
    let mut payload = layout();
    payload["ui"][0]["view"] = json!({"kind":"text","text":"内容"});
    payload["ui"][0].as_object_mut().unwrap().remove("narrow");
    payload["ui"][1]["view"] = json!({"kind":"component","id":"choose"});
    payload["modelProviders"] = json!([model()]);
    payload["tools"] = json!([{"id":"read","name":"读取","description":"查看内容","parameters":{"type":"object"},"op":6}]);
    payload["provides"] = json!([{"id":"lookup","name":"查询","version":"1.0.0","op":7}]);
    let live = Contributions::parse(payload).unwrap();
    let approved = live.merge(package.manifest.clone()).unwrap();
    assert_eq!(
        live.permissions(),
        ["tool:read", "provide:lookup", "ui:choose", "ui:page"]
    );
    assert_eq!(live.entries().len(), 5);
    let saved = serde_json::to_vec(&live).unwrap();
    let restored = Contributions::parse(serde_json::from_slice(&saved).unwrap()).unwrap();
    assert_eq!(
        restored.merge(read_ui_manifest(&bytes).unwrap()).unwrap(),
        approved
    );
    let clear = Contributions::parse(json!({})).unwrap();
    assert!(clear.is_empty());
    assert_eq!(
        clear.merge(read_ui_manifest(&bytes).unwrap()).unwrap(),
        package.manifest
    );
}
