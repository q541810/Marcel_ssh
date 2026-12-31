use serde_json::{json, Value};

use super::tests::{archive, manifest};
use super::*;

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
