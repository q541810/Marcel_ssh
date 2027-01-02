use super::*;

const TOO_BROAD: [&str; 3] = ["^2", "^2.16", ">=2.16.8, <3"];

fn navigation(mode: &str, inline: Value) -> Value {
    json!({"id":"panel","slot":"app.navigation","label":"导航","mode":mode,"inline":inline})
}

fn catalog(api: &str, spec: &Value) -> Manifest {
    let mut package = serde_json::to_value(manifest()).unwrap();
    package["api"] = json!(api);
    package["permissions"] = json!({"required":[CATALOG_PUBLISH],"optional":[]});
    package["services"] = json!({"catalog":spec});
    read(&package).unwrap()
}

#[test]
fn navigation_needs_217_on_both_platforms_and_only_grants_its_own_entry() {
    let mut package = bundle();
    package["permissions"]["optional"] = json!(["ui:extra", "host:ui.notify"]);
    for entry in [
        navigation("wrap", json!({"kind":"content"})),
        navigation("replace", json!({"kind":"native","id":"content"})),
    ] {
        package["ui"][0] = entry;
        for api in TOO_BROAD {
            package["api"] = json!(api);
            assert!(
                matches!(read(&package), Err(PluginError::Invalid(_))),
                "{api}"
            );
        }
        package["api"] = json!("^2.17");
        let mut m = read(&package).unwrap();
        m.check_grants(&["ui:panel".into()]).unwrap();
        assert!(m.check_grants(&[]).is_err());
        assert!(!Device::CURRENT.supports_permission("host:ui.notify", &m));
        m.platforms = vec!["windows".into(), "android".into()];
        let mut broad = m.clone();
        broad.api = "^2".into();
        for platform in ["windows", "android"] {
            let current = Device {
                platform,
                api: "2.17.0",
                ..Device::CURRENT
            };
            let old = Device {
                api: "2.16.99",
                ..current
            };
            m.check_for(current).unwrap();
            assert!(matches!(
                broad.check_for(old),
                Err(PluginError::Incompatible(_))
            ));
            assert!(matches!(
                broad.check_for(current),
                Err(PluginError::Invalid(_))
            ));
        }
    }
}

#[test]
fn navigation_catalog_keeps_the_original_api_and_requests_only_optional_ui() {
    for spec in [json!({"op":2}), json!({"op":2,"live":true})] {
        for entry in [
            navigation("wrap", json!({"kind":"content"})),
            navigation("replace", json!({"kind":"native","id":"content"})),
        ] {
            let additions = Contributions::parse(json!({"ui":[entry]})).unwrap();
            for api in TOO_BROAD {
                assert!(matches!(
                    additions.merge(catalog(api, &spec)),
                    Err(PluginError::Invalid(_))
                ));
            }
            let original = catalog(">=2.17, <3", &spec);
            assert!(!Device::CURRENT.supports_permission("ui:panel", &original));
            let merged = additions.merge(original.clone()).unwrap();
            assert_eq!(merged.permissions.required, original.permissions.required);
            assert_eq!(merged.permissions.optional, ["ui:panel"]);
            merged.check_grants(&original.permissions.required).unwrap();
            merged
                .check_grants(&[CATALOG_PUBLISH.into(), "ui:panel".into()])
                .unwrap();
        }
    }
}

#[test]
fn navigation_validates_modes_keys_and_native_parts_on_import_and_refresh() {
    let mut package = bundle();
    package["api"] = json!("^2.17");
    let base = catalog("^2.17", &json!({"op":2,"live":true}));
    let native = json!({"kind":"native","id":"content"});
    let content = json!({"kind":"content"});
    let mut keyed = navigation("wrap", content.clone());
    keyed["key"] = json!("tab");
    for bad in [
        keyed,
        navigation("add", json!({"kind":"text","text":"导航"})),
        navigation("wrap", json!({"kind":"row","children":[content,native]})),
        navigation("wrap", json!({"kind":"row","children":[content,content]})),
        navigation("replace", content),
        navigation("replace", json!({"kind":"native","id":"main"})),
        navigation("replace", json!({"kind":"row","children":[native,native]})),
    ] {
        let additions = Contributions::parse(json!({"ui":[bad]})).unwrap();
        assert!(additions.merge(base.clone()).is_err(), "{bad}");
        package["ui"][0] = bad;
        assert!(read(&package).is_err(), "{}", package["ui"][0]);
    }
}
