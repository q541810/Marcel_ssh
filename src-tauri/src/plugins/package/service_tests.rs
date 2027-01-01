use serde_json::{json, Map, Value};

use super::tests::{archive, manifest, provider_manifest};
use super::*;

fn account_manifest() -> Value {
    let mut m = serde_json::to_value(provider_manifest()).unwrap();
    m["api"] = json!("^2.2");
    m["modelProvider"]["auth"] = json!("account");
    m["permissions"] = json!({
        "required": [MODEL_PROVIDER, ACCOUNT_USE, "network:models"],
        "optional": ["network:quota", STORAGE_LOCAL]
    });
    m["services"] = json!({
        "accounts": {
            "header": "X-Api-Key", "prefix": "",
            "oauth": {
                "authorizationEndpoint":"https://id.example.org/authorize",
                "tokenEndpoint":"https://token.example.org/token",
                "clientId":"public", "scopes":["models", "quota:read"]
            }
        },
        "routes":[
            {"id":"models","name":"模型列表","endpoint":"https://example.org/models","method":"GET","useAccount":true},
            {"id":"quota","name":"额度","endpoint":"http://127.0.0.1:8080/quota","method":"POST"}
        ],
        "settings":[
            {"id":"nickname","label":"昵称","kind":"text","default":""},
            {"id":"details","label":"详情","kind":"toggle","default":true},
            {"id":"region","label":"区域","kind":"select","options":["east","west"],"default":"east"}
        ]
    });
    m
}

fn read(m: &Value) -> Result<Manifest> {
    Ok(parse(&archive(m.to_string().as_bytes()))?.manifest)
}

#[test]
fn route_options_are_explicit_and_raise_the_compatibility_floor_on_both_devices() {
    let mut input = account_manifest();
    let mut platforms = vec!["windows", "android"];
    if !platforms.contains(&Device::CURRENT.platform) {
        platforms.push(Device::CURRENT.platform);
    }
    input["platforms"] = json!(platforms);
    let legacy = read(&input).unwrap();
    for options in [
        json!({"pathKeys":["item-id", "version"]}),
        json!({"headerKeys":["X-Request-Id","Vendor-Version","X-Plugin-Info"]}),
        json!({"bodyFormat":"form"}),
        json!({"bodyFormat":"binary"}),
        json!({"cookies":true}),
        json!({"stream":"http"}),
        json!({"headerKeys":[], "pathKeys":[], "cookies":false}),
    ] {
        let mut modified = input.clone();
        modified["services"]["routes"][1]
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        let updated = read(&modified).unwrap();
        assert_eq!(
            read(&serde_json::to_value(&updated).unwrap()).unwrap(),
            updated
        );
        for platform in ["windows", "android"] {
            let prior = Device {
                platform,
                api: "2.7.99",
                ..Device::CURRENT
            };
            assert!(legacy.check_for(prior).is_ok());
            assert!(matches!(
                updated.check_for(prior),
                Err(PluginError::Incompatible(_))
            ));
            assert!(updated
                .check_for(Device {
                    platform,
                    ..Device::CURRENT
                })
                .is_ok());
        }
    }
}

#[test]
fn extended_service_types_fail_closed_and_never_override_credential_or_transport() {
    for options in [
        json!({"pathKeys":null}),
        json!({"headerKeys":null}),
        json!({"bodyFormat":null}),
        json!({"stream":null}),
        json!({"cookies":null}),
        json!({"pathKeys":["item","item"]}),
        json!({"pathKeys":["../"]}),
        json!({"pathKeys":[" "]}),
        json!({"headerKeys":["X-Request-Id","x-request-id"]}),
        json!({"bodyFormat":"raw"}),
        json!({"method":"GET","bodyFormat":"form"}),
        json!({"stream":"websocket"}),
        json!({"stream":"http","cookies":true}),
        json!({"stream":"unknown"}),
    ] {
        let mut m = account_manifest();
        m["services"]["routes"][1]
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        assert!(read(&m).is_err(), "{options}");
    }
    let mut m = account_manifest();
    m["services"]["routes"][0]["stream"] = json!("websocket");
    assert!(read(&m).is_ok());
    for key in [
        "Authorization",
        "sEC-WebSocket-Extensions",
        "Host",
        "X-Original-URL",
        "X-Forwarded-Host",
        "Proxy-Authorization",
        "Connection",
        "Content-Encoding",
        "Upgrade",
        "Transfer-Encoding",
        "Origin",
        "Cookie",
        "Set-Cookie",
        "X-Api-Key",
        "X-Plugin-Token",
        "X-Plugin-Session-Id",
        "X-Plugin-Auth",
        "X-Plugin-Cookie",
        "X-Http-Method-Override",
        "X_Request_Id",
        "X-Plugin-Fake\r\n",
    ] {
        m["services"]["routes"][0]["headerKeys"] = json!([key]);
        assert!(read(&m).is_err(), "{key:?}");
    }
    m["services"]["routes"][0]["headerKeys"] = json!(["X-Request-Id"]);
    for key in ["x-request-id", "X_REQUEST_ID"] {
        m["services"]["accounts"]["header"] = json!(key);
        assert!(read(&m).is_err());
    }
}

#[test]
fn service_packages_roundtrip_with_defaults_and_keep_old_packages_unchanged() {
    for m in [manifest(), provider_manifest()] {
        let value = serde_json::to_value(&m).unwrap();
        assert!(value.get("services").is_none());
        assert_eq!(read(&value).unwrap(), m);
    }
    let input = account_manifest();
    let package = read(&input).unwrap();
    assert_eq!(
        package.model_provider.as_ref().unwrap().auth,
        ModelAuth::Account
    );
    let value = serde_json::to_value(&package).unwrap();
    assert_eq!(value["services"]["routes"][1]["useAccount"], false);
    assert_eq!(value["services"]["settings"][0]["options"], json!([]));
    assert_eq!(value["services"]["accounts"]["prefix"], "");
    assert_eq!(read(&value).unwrap(), package);

    let mut manual_key = input;
    manual_key["services"] = json!({"accounts":{}});
    manual_key["permissions"] = json!({"required":[MODEL_PROVIDER,ACCOUNT_USE],"optional":[]});
    let services = read(&manual_key).unwrap().services.unwrap();
    assert_eq!(
        serde_json::to_value(services).unwrap(),
        json!({
            "accounts":{"header":"Authorization","prefix":"Bearer "},
            "routes":[], "settings":[]
        })
    );

    let mut without_models = serde_json::to_value(manifest()).unwrap();
    without_models["services"] = json!({});
    without_models["permissions"] = json!({"required":[STORAGE_LOCAL],"optional":[]});
    assert!(read(&without_models)
        .unwrap()
        .check_grants(&[STORAGE_LOCAL.into()])
        .is_ok());
    without_models["permissions"]["required"] = json!([]);
    assert!(read(&without_models).unwrap().check_grants(&[]).is_ok());
}

#[test]
fn each_declared_route_has_exactly_one_permission_and_no_wildcard_grant() {
    let m = read(&account_manifest()).unwrap();
    let mut grants = m.permissions.required.clone();
    m.check_grants(&grants).unwrap();
    grants.extend(m.permissions.optional.iter().cloned());
    m.check_grants(&grants).unwrap();
    for extra in [NETWORK_ALL, "network:unknown", "network:quota", HOST_INFO] {
        grants.push(extra.into());
        assert!(matches!(
            m.check_grants(&grants),
            Err(PluginError::Denied(_))
        ));
        grants.pop();
    }
    for required in &m.permissions.required {
        let missing: Vec<_> = grants.iter().filter(|p| *p != required).cloned().collect();
        assert!(matches!(
            m.check_grants(&missing),
            Err(PluginError::Denied(_))
        ));
    }
    let mut legacy = provider_manifest();
    legacy.model_provider.as_mut().unwrap().auth = ModelAuth::Account;
    assert!(legacy.check().is_err());
    let mut unused = account_manifest();
    unused["services"]["routes"][0]["useAccount"] = json!(false);
    unused["modelProvider"]["auth"] = json!("none");
    assert!(read(&unused).is_err());
    unused["services"]
        .as_object_mut()
        .unwrap()
        .remove("accounts");
    unused["permissions"]["required"] = json!([MODEL_PROVIDER, "network:models"]);
    assert!(read(&unused).is_ok());
    unused["services"]["routes"][1]["useAccount"] = json!(true);
    assert!(read(&unused).is_err());
    unused["services"]["accounts"] = json!({});
    unused["permissions"]["required"] = json!([ACCOUNT_USE, "network:models"]);
    unused.as_object_mut().unwrap().remove("modelProvider");
    assert!(read(&unused).is_ok()); // 仅手动操作的账号插件。
}

#[test]
fn previously_unknown_optional_permissions_stay_unavailable_without_services() {
    for mut m in [manifest(), provider_manifest()] {
        let mut required = m.permissions.required.clone();
        for key in [STORAGE_LOCAL, ACCOUNT_USE, "network:models", NETWORK_ALL] {
            m.permissions.optional.push(key.into());
            let old = read(&serde_json::to_value(&m).unwrap()).unwrap();
            old.check_grants(&required).unwrap();
            required.push(key.into());
            assert!(matches!(
                old.check_grants(&required),
                Err(PluginError::Denied(_))
            ));
            required.pop();
            let mut mandatory = old;
            mandatory
                .permissions
                .required
                .push(mandatory.permissions.optional.pop().unwrap());
            assert!(matches!(
                mandatory.check(),
                Err(PluginError::Incompatible(_))
            ));
        }
    }
}

#[test]
fn malformed_services_are_rejected_before_running_wasm() {
    let m = account_manifest();
    for (path, value) in [
        ("/permissions/required/1", json!("other")),
        ("/permissions/required/2", json!("network:*")),
        ("/permissions/optional/0", json!("network:missing")),
        ("/permissions/optional/0", json!("network:models")),
        ("/permissions/optional/0", json!("account.use")),
        ("/modelProvider/auth", json!("bearer")),
        ("/services", json!(null)),
        ("/services/accounts", json!(null)),
        ("/services/accounts", json!(["X-Api-Key", ""])),
        ("/services/accounts/oauth", json!(null)),
        (
            "/services/accounts/oauth",
            json!([
                "https://id.example.org/login",
                "https://id.example.org/token",
                "public",
                []
            ]),
        ),
        ("/services/accounts/oauth/clientId", json!("  ")),
        ("/services/accounts/oauth/clientId", json!("test\nspoof")),
        ("/services/accounts/oauth/scopes", json!([""])),
        ("/services/accounts/oauth/scopes", json!(["a", "a"])),
        ("/services/accounts/oauth/scopes", json!(["two scopes"])),
        ("/services/accounts/oauth/scopes", json!(["a\"b"])),
        ("/services/accounts/oauth/scopes", json!(["a\\b"])),
        ("/services/accounts/header", json!("hOsT")),
        ("/services/accounts/prefix", json!("Bearer \r\nHost: ")),
        (
            "/services/routes/1",
            json!(["quota", "余额", "https://example.org/quota", "POST"]),
        ),
        ("/services/routes/1/id", json!("models")),
        ("/services/routes/1/name", json!("a\u{202e}b")),
        ("/services/routes/1/method", json!("DELETE")),
        ("/services/routes/0/useAccount", json!("true")),
        (
            "/services/settings/0",
            json!(["text", "昵称", "text", [], ""]),
        ),
        ("/services/settings/0/kind", json!({"text":null})),
        ("/services/settings/0/kind", json!("password")),
        ("/services/settings/0/id", json!("__proto__")),
        ("/services/settings/0/label", json!("A\nB")),
        ("/services/settings/0/default", json!(null)),
        ("/services/settings/1/id", json!("nickname")),
        ("/services/settings/1/default", json!("true")),
        ("/services/settings/2/options", json!([])),
        ("/services/settings/2/options", json!(["east", "east"])),
        ("/services/settings/2/options", json!(["east", ""])),
        ("/services/settings/2/default", json!("missing")),
    ] {
        let mut bad = m.clone();
        *bad.pointer_mut(path).unwrap_or_else(|| panic!("{path}")) = value.clone();
        assert!(
            matches!(read(&bad), Err(PluginError::Invalid(_))),
            "{path} {value}"
        );
    }
    for path in [
        "/services",
        "/services/accounts",
        "/services/accounts/oauth",
        "/services/routes/1",
        "/services/settings/1",
    ] {
        let mut bad = m.clone();
        bad.pointer_mut(path).unwrap()["clientSecret"] = json!("unexpected");
        assert!(read(&bad).is_err(), "{path}");
    }
    let duplicate = m
        .to_string()
        .replacen("\"prefix\":", "\"prefix\":\"foo\",\"prefix\":", 1);
    assert!(parse(&archive(duplicate.as_bytes())).is_err());
}

#[test]
fn oauth_public_params_require_28_on_both_platforms_and_old_packages_round_trip() {
    let mut input = account_manifest();
    let mut platforms = vec!["windows", "android"];
    if !platforms.contains(&Device::CURRENT.platform) {
        platforms.push(Device::CURRENT.platform);
    }
    input["platforms"] = json!(platforms);
    let legacy = read(&input).unwrap();
    let saved = serde_json::to_value(&legacy).unwrap();
    let path = "/services/accounts/oauth";
    assert_eq!(saved.pointer(path), input.pointer(path));
    for (field, options) in [
        (
            "authorizationParams",
            json!({
                "audience":"api://public-client",
                "prompt":"consent select_account",
                "access_type":"offline",
                "ui_locales":"zh-CN en",
                "include_granted_scopes":"true"
            }),
        ),
        (
            "tokenParams",
            json!({
                "resource":"https://example.org/v1",
                "tenant":"team-1",
                "organization":"组织"
            }),
        ),
    ] {
        let mut changed = input.clone();
        changed.pointer_mut(path).unwrap()[field] = options;
        let current = read(&changed).unwrap();
        assert_eq!(
            read(&serde_json::to_value(&current).unwrap()).unwrap(),
            current
        );
        for platform in ["windows", "android"] {
            let prior = Device {
                platform,
                api: "2.7.99",
                ..Device::CURRENT
            };
            assert!(legacy.check_for(prior).is_ok());
            assert!(matches!(
                current.check_for(prior),
                Err(PluginError::Incompatible(_))
            ));
            assert!(current
                .check_for(Device {
                    platform,
                    ..Device::CURRENT
                })
                .is_ok());
        }
    }
}

#[test]
fn oauth_params_reject_ambiguous_keys_credentials_and_flow_overrides() {
    for field in ["authorizationParams", "tokenParams"] {
        let mut input = account_manifest();
        for bad in [
            json!(null),
            json!({}),
            json!([]),
            json!({"audience": []}),
            json!({"resource": "https://user:private@example.org"}),
            json!({"resource": "https://example.org?token=private"}),
            json!({"tenant": "private\r\n"}),
            json!({"organization": "private\u{202e}"}),
            json!({"prompt": "login&redirect_uri=private"}),
            json!({"access_type": "private"}),
            json!({"scope": "private"}),
            json!({"client_id":"private"}),
            json!({"client_secret":"private"}),
            json!({"code_verifier":"private"}),
            json!({"state":"private"}),
            json!({"redirect_uri":"private"}),
            json!({"response_type":"private"}),
            json!({"grant_type":"private"}),
            json!({"refresh_token":"private"}),
            json!({"request_uri":"private"}),
            json!({"Audience":"private"}),
            json!({"prompt": "   "}),
        ] {
            input["services"]["accounts"]["oauth"][field] = bad.clone();
            assert!(
                !read(&input).unwrap_err().to_string().contains("private"),
                "{field} {bad}"
            );
        }
        input["services"]["accounts"]["oauth"][field] = json!({"audience":"one"});
        let duplicate = input.to_string().replace(
            r#""audience":"one""#,
            r#""audience":"one","audience":"two""#,
        );
        assert_ne!(duplicate, input.to_string());
        assert!(parse(&archive(duplicate.as_bytes())).is_err());
    }
    let mut bad = account_manifest();
    bad["services"]["accounts"]["oauth"]["tokenParams"] = json!({"prompt":"login"});
    assert!(read(&bad).is_err());
}

#[test]
fn oauth_issuer_when_supplied_must_be_canonical_and_same_origin_as_authorization() {
    let mut m = account_manifest();
    let path = "/services/accounts/oauth";
    for issuer in [
        "https://id.example.org",
        "https://ID.example.org:443/tenant/",
    ] {
        m.pointer_mut(path).unwrap()["issuer"] = json!(issuer);
        let accounts = read(&m).unwrap().services.unwrap().accounts.unwrap();
        assert_eq!(accounts.oauth.unwrap().issuer.as_deref(), Some(issuer));
    }
    for issuer in [
        json!(null),
        json!("https://id.example.org:444"),
        json!("https://token.example.org"),
        json!("https://id.example.org?tenant=a"),
        json!("https://id.example.org/#fragment"),
        json!("https://id.example.org/test/../other"),
        json!("https://id.example.org@other.org"),
    ] {
        m.pointer_mut(path).unwrap()["issuer"] = issuer.clone();
        assert!(read(&m).is_err(), "{issuer}");
    }
}

#[test]
fn auth_and_route_endpoints_obey_the_same_policy_as_model_requests() {
    for path in [
        "/services/accounts/oauth/authorizationEndpoint",
        "/services/accounts/oauth/tokenEndpoint",
        "/services/routes/1/endpoint",
    ] {
        for endpoint in [
            "https://user:private@example.org",
            "https://example.org/?token=private",
            "https://example.org/#private",
            "https://example.org/private/../test",
            "http://localhost/private",
            "http://example.org/private",
        ] {
            let mut m = account_manifest();
            *m.pointer_mut(path).unwrap() = json!(endpoint);
            let error = read(&m).unwrap_err();
            assert!(!error.to_string().contains("private"), "{path}");
        }
    }
}

#[test]
fn auth_headers_cannot_drive_routing_framing_or_cookie_state() {
    for name in [
        "Authorization",
        "Api-Key",
        "x-api-key",
        "X-Vendor-Token",
        "authToken",
    ] {
        for prefix in ["", "Bearer ", "Token:", "CustomKey "] {
            assert!(valid_account_header(name, prefix), "{name}");
        }
    }
    for name in [
        "",
        " A",
        "A B",
        "A\n",
        ":authority",
        "hOst",
        "Set-Cookie",
        "COOKIE",
        "Connection",
        "transfer-ENCODING",
        "Content-Length",
        "Content_Length",
        "Content-Type",
        "Keep-Alive",
        "Proxy-Authorization",
        "Proxy-Connection",
        "Sec-WebSocket-Key",
        "TE",
        "Upgrade",
        "Trailer",
        "Forwarded",
        "X-Forwarded-Host",
        "x_forwarded_for",
        "X-Real-IP",
        "X-HTTP-Method-Override",
        "X-Original-URL",
        "X-Rewrite-URL",
        "Accept",
        "Via",
        "User-Agent",
    ] {
        assert!(!valid_account_header(name, ""), "{name:?}");
    }
    for prefix in ["x\t", "bad\r", "bad\n", "a\0", "令牌", "\u{7f}"] {
        assert!(!valid_account_header("Authorization", prefix));
    }
}

#[test]
fn settings_keep_types_fill_only_missing_fields_and_account_for_utf8_in_buffer() {
    let mut m = read(&account_manifest()).unwrap();
    let services = m.services.as_ref().unwrap();
    let supplied = json!({"nickname":"中文🌏\n第二行", "region":"west"});
    let settings = services
        .resolve_settings(supplied.as_object().unwrap())
        .unwrap();
    assert_eq!(
        json!(settings),
        json!({"nickname":"中文🌏\n第二行","region":"west","details":true})
    );
    for bad in [
        json!({"nickname":null}),
        json!({"details":"false"}),
        json!({"region":"north"}),
        json!({"region":false}),
        json!({"secret":"hidden"}),
    ] {
        assert!(services.resolve_settings(bad.as_object().unwrap()).is_err());
    }
    let defaults = services.resolve_settings(&Map::new()).unwrap();
    let grants = &m.permissions.required;
    let minimal = crate::plugins::workflow::initial_input(
        &defaults,
        Some("00000000-0000-0000-0000-000000000000"),
        grants,
        "",
        None,
    )
    .unwrap();
    m.buffer_bytes = minimal.len() as u32;
    m.check().unwrap();
    assert!(m.check_settings_size(&settings, grants).is_err());
    let mut extra = grants.clone();
    extra.push(STORAGE_LOCAL.into());
    assert!(m.check_settings_size(&defaults, &extra).is_err());
    m.buffer_bytes -= 1;
    assert!(matches!(m.check(), Err(PluginError::Limit(_))));
}

#[test]
fn compatibility_selection_requires_services_support_even_with_broad_manifest_api() {
    let mut old = manifest();
    old.platforms = vec!["windows".into(), "android".into()];
    let mut portable = read(&account_manifest()).unwrap();
    portable.api = "^2".into();
    portable.version = "2.0.0".into();
    portable.platforms = old.platforms.clone();
    let mut mobile = portable.clone();
    mobile.platforms = vec!["android".into()];
    mobile.version = "3.0.0".into();
    let mut bad = mobile.clone();
    bad.version = "4.0.0".into();
    bad.services.as_mut().unwrap().routes[0].method = "PATCH".into();
    let choices = [&old, &portable, &mobile, &bad].map(|manifest| Release {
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
    let restricted = Device {
        permissions: &[MODEL_PROVIDER, ACCOUNT_USE, "network:models"],
        ..android
    };
    assert_eq!(android.select_compatible(&old.id, &choices, None), Some(2));
    assert_eq!(windows.select_compatible(&old.id, &choices, None), Some(1));
    assert_eq!(
        restricted.select_compatible(&old.id, &choices, None),
        Some(2)
    );
    for device in [
        Device {
            api: "2.1.0",
            ..android
        },
        Device {
            permissions: &[MODEL_PROVIDER, ACCOUNT_USE],
            ..windows
        },
        Device {
            permissions: &[MODEL_PROVIDER, NETWORK_ALL],
            ..android
        },
        Device {
            permissions: &[MODEL_PROVIDER, ACCOUNT_USE, "network:quota"],
            ..android
        },
    ] {
        assert_eq!(device.select_compatible(&old.id, &choices, None), Some(0));
        assert_eq!(
            device.select_compatible(&old.id, &choices, Some(&Version::new(1, 0, 0))),
            None
        );
    }
    let mut future = account_manifest();
    future["api"] = json!("^999.0");
    future["services"]["future"] = json!(1);
    assert!(matches!(read(&future), Err(PluginError::Incompatible(_))));
}
