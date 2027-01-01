use serde_json::{json, Value};

use super::tests::{archive, manifest, provider_manifest};
use super::*;

fn read(m: &Value) -> Result<Manifest> {
    Ok(parse(&archive(&serde_json::to_vec(m).unwrap()))?.manifest)
}

fn base() -> Value {
    let mut m = serde_json::to_value(manifest()).unwrap();
    m["actions"] = json!([]);
    m["permissions"] = json!({"required":[],"optional":[]});
    m["services"] = json!({});
    m
}

fn providers() -> Value {
    let mut m = base();
    m["permissions"] = json!({"required":[MODEL_PROVIDER],"optional":["network:chat"]});
    m["services"]["routes"] = json!([{
        "id":"chat", "name":"模型接口", "endpoint":"https://example.invalid/chat", "method":"POST"
    }]);
    m["services"]["modelProviders"] = json!([{
        "id":"one","name":"一号","route":"chat","modelsOp":1,"requestOp":2,"eventOp":3,
        "streamFormat":"ndjson"
    }]);
    m
}

fn timer() -> Value {
    let mut m = base();
    m["permissions"]["optional"] = json!(["automation:refresh"]);
    m["services"]["automations"] = json!([{
        "id":"refresh", "name":"更新", "op":1, "event":"timer", "intervalSeconds":60
    }]);
    m
}

fn quota() -> Value {
    let mut m = base();
    m["permissions"] =
        json!({"required":[ACCOUNT_USE,"network:balance"],"optional":[ACCOUNT_QUOTA]});
    m["services"] = json!({
        "routes":[{"id":"balance","name":"余额","method":"GET","endpoint":"https://example.invalid/info","useAccount":true}],
        "accounts":{}, "quotaOp":1,
    });
    m
}

#[test]
fn detects_every_new_feature_before_download_even_for_broad_api_ranges() {
    let mut old_model = serde_json::to_value(provider_manifest()).unwrap();
    old_model["modelProvider"]["streamFormat"] = json!("json");
    let mut routed = base();
    routed["permissions"]["required"] = json!(["network:page"]);
    routed["actions"] = json!([{"id":"list","name":"查看","op":1}]);
    routed["services"]["routes"] = json!([{"id":"page","name":"翻页","endpoint":"https://example.invalid/list","method":"GET","queryKeys":["cursor","pageSize"]}]);
    for invalid in [
        json!(["cursor", "cursor"]),
        json!([" "]),
        json!([null]),
        json!([]),
    ] {
        let mut m = routed.clone();
        m["services"]["routes"][0]["queryKeys"] = invalid;
        assert!(read(&m).is_err());
    }
    for v in [providers(), timer(), quota(), old_model, routed] {
        let mut m = read(&v).unwrap();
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
            let old = Device {
                api: "2.5.99",
                ..device
            };
            assert_eq!(old.select_compatible(&m.id, &releases, None), None);
            assert_eq!(device.select_compatible(&m.id, &releases, None), Some(0));
        }
        let required = m.permissions.required.clone();
        assert!(m.check_grants(&required).is_ok());
        let mut granted = required;
        granted.extend(m.permissions.optional.clone());
        assert!(m.check_grants(&granted).is_ok());
    }
    for optional in ["automation:refresh", ACCOUNT_QUOTA] {
        let mut m = manifest();
        m.permissions.optional.push(optional.into());
        assert!(m.check().is_ok());
        assert!(m.check_grants(&[optional.into()]).is_err());
    }
}

#[test]
fn rejects_ambiguous_model_routing_credentials_and_duplicate_operation_numbers() {
    for (path, value) in [
        ("/permissions/required", json!([])),
        ("/services/routes/0/method", json!("GET")),
        ("/services/modelProviders/0/route", json!("missing")),
        ("/services/modelProviders/0/id", json!("p/providers/two")),
        ("/services/modelProviders/0/eventOp", json!(0)),
        ("/services/modelProviders/0/requestOp", json!(1)),
        ("/services/modelProviders/0/streamFormat", json!("auto")),
        ("/services/modelProviders/0/streamFormat", json!(null)),
        (
            "/services/modelProviders/0/streamFormat",
            json!({"ndjson":null}),
        ),
        (
            "/services/modelProviders/0",
            json!(["one", "名称", "chat", 1, 2, 3, "sse"]),
        ),
        ("/actions", json!([{"id":"check","name":"执行","op":3}])),
    ] {
        let mut m = providers();
        *m.pointer_mut(path).unwrap() = value;
        assert!(read(&m).is_err(), "{m}");
    }
    let mut m = providers();
    m["services"]["modelProviders"][0]["endpoint"] = json!("https://example.invalid");
    assert!(read(&m).is_err());
    let mut m = providers();
    let mut other = m["services"]["modelProviders"][0].clone();
    other["modelsOp"] = json!(4);
    other["requestOp"] = json!(5);
    other["eventOp"] = json!(6);
    m["services"]["modelProviders"]
        .as_array_mut()
        .unwrap()
        .push(other);
    assert!(read(&m).is_err());
    m["services"]["modelProviders"][1]["id"] = json!("two");
    assert!(read(&m).is_ok());
    let mut legacy = serde_json::to_value(provider_manifest()).unwrap();
    legacy["modelProvider"]["streamFormat"] = json!(null);
    assert!(read(&legacy).is_err());
}

#[test]
fn quota_and_automation_alone_are_runnable_outside_agent_profiles() {
    for mut m in [timer(), quota()] {
        let services = read(&m).unwrap().services.unwrap();
        assert!(services.has_service_entry());
        assert!(!services.has_extensions());

        m["permissions"]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!("hook:agentMode"));
        m["services"]["hooks"] = json!([{"event":"agentMode","op":2}]);
        assert!(read(&m).unwrap().services.unwrap().has_extensions());
    }
}

#[test]
fn lifecycle_events_require_213_on_both_platforms_without_changing_old_automations() {
    for event in AutomationEvent::ALL {
        let mut m = timer();
        m["api"] = json!("^2");
        m["platforms"] = json!(["windows", "android"]);
        let entry = &mut m["services"]["automations"][0];
        entry["event"] = json!(event);
        if event != AutomationEvent::Timer {
            assert!(read(&m).is_err());
            m["services"]["automations"][0]
                .as_object_mut()
                .unwrap()
                .remove("intervalSeconds");
        }
        let manifest = read(&m).unwrap();
        let legacy = matches!(
            event,
            AutomationEvent::Connected
                | AutomationEvent::Disconnected
                | AutomationEvent::FilesChanged
                | AutomationEvent::Timer
        );
        for platform in ["android", "windows"] {
            let device = Device {
                platform,
                ..Device::CURRENT
            };
            let previous = Device {
                api: "2.12.0",
                ..device
            };
            let releases = [Release {
                manifest: &manifest,
                withdrawn: false,
            }];
            assert_eq!(
                device.select_compatible(&manifest.id, &releases, None),
                Some(0)
            );
            assert_eq!(
                previous.select_compatible(&manifest.id, &releases, None),
                legacy.then_some(0)
            );
        }
    }
}

#[test]
fn automation_and_quota_are_independent_named_and_strictly_granted() {
    for event in ["connected", "disconnected", "filesChanged"] {
        let mut m = timer();
        m["services"]["automations"][0]["event"] = json!(event);
        assert!(read(&m).is_err());
        m["services"]["automations"][0]
            .as_object_mut()
            .unwrap()
            .remove("intervalSeconds");
        assert!(read(&m).is_ok());
    }
    for (key, value) in [
        ("intervalSeconds", json!(0)),
        ("intervalSeconds", json!(null)),
        ("intervalSeconds", json!(0.5)),
        ("op", json!(0)),
        ("event", json!({"timer":null})),
        ("id", json!("other")),
    ] {
        let mut m = timer();
        m["services"]["automations"][0][key] = value;
        assert!(read(&m).is_err(), "{m}");
    }
    for mut m in [timer(), quota()] {
        let mut missing = m.clone();
        missing["permissions"]["optional"] = json!([]);
        assert!(read(&missing).is_err());
        m["actions"] = json!([{"id":"check","name":"执行","op":1}]);
        assert!(read(&m).is_err());
    }
    for op in [json!(null), json!(0), json!("1")] {
        let mut m = quota();
        m["services"]["quotaOp"] = op;
        assert!(read(&m).is_err());
    }
    let mut m = timer();
    m["services"]["quotaOp"] = json!(2);
    m["permissions"]["optional"] = json!(["automation:refresh", ACCOUNT_QUOTA]);
    assert!(read(&m).is_err());
}
