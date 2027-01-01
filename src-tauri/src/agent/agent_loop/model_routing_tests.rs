use super::*;

const WINDOW: u64 = 8_192;

fn registry() -> LlmRegistry {
    let channel = ChannelConfig {
        id: "channel-id".into(),
        name: "channel-label".into(),
        base_url: "https://user:fake-password@host.invalid/path/hidden?private=test".into(),
        api_key: "fake-key".into(),
        ..Default::default()
    };
    let entry = |id: &str| ModelEntry {
        id: id.into(),
        model_name: format!("private-{id}"),
        channel_id: channel.id.clone(),
        display_name: format!("hidden-alias-{id}"),
        extra_body: Some(json!({"private-parameter": "hidden"})),
        vision: true,
        ..Default::default()
    };
    let mut unavailable = entry("disabled");
    unavailable.channel_id = "unavailable".into();
    let mut small = entry("small");
    small.context_window = WINDOW - 1;
    let mut text = entry("text");
    text.vision = false;
    LlmRegistry {
        routing_model_ids: [
            "", "disabled", "deleted", "small", "text", "source", "text", "other",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        models: vec![
            entry("source"),
            entry("other"),
            unavailable,
            small,
            text,
            entry("private"),
        ],
        channels: vec![
            ChannelConfig {
                enabled: false,
                id: "unavailable".into(),
                ..channel.clone()
            },
            channel,
        ],
        ..Default::default()
    }
}

fn snapshot(registry: &LlmRegistry) -> (tempfile::TempDir, ModelRouting) {
    let dir = tempfile::tempdir().unwrap();
    let service = (
        PluginManager::new(dir.path()),
        ProviderBinding {
            kind: ProviderKind::ModelRouting,
            selection: "local-binding".into(),
            plugin_id: Some("test.routing".into()),
            name: Some("test".into()),
            revision: Some("local-revision".into()),
            changed_at: 0,
        },
    );
    let version = keychain::channel_credential_version("channel-id");
    let route =
        ModelRouting::new(service, registry, "source", WINDOW, Some(version), None).unwrap();
    (dir, route)
}

#[test]
fn model_routing_discloses_only_numbers_and_capabilities_and_checks_the_response() {
    let registry = registry();
    assert_eq!(
        registry.routing_choices(),
        ["disabled", "small", "text", "source", "other"]
    );
    let (_dir, mut route) = snapshot(&registry);
    let expected = json!({
        "phase":"initial", "current":0,
        "candidates":[
            {"candidate":0,"vision":true,"contextWindow":WINDOW},
            {"candidate":5,"vision":true,"contextWindow":WINDOW}
        ]
    });
    assert_eq!(route.input(None), expected);
    assert_eq!(
        route.candidates[1].display(),
        json!({
            "channel":"channel-label", "model":"private-other", "service":"https://host.invalid"
        })
    );
    for value in [
        json!(null),
        json!([]),
        json!({"candidate":"5"}),
        json!({"candidate":-1}),
        json!({"candidate":1}),
        json!({"candidate":2}),
        json!({"candidate":3}),
        json!({"candidate":4}),
        json!({"candidate":6}),
        json!({"candidate":5,"model":"other"}),
        json!({"candidate":5,"baseUrl":"http://example.invalid"}),
        json!({"model":"private"}),
    ] {
        assert!(route.proposal(value).is_err());
    }
    assert_eq!(route.proposal(json!({})).unwrap(), 0);
    assert_eq!(route.proposal(json!({"candidate":5})).unwrap(), 1);
    route.current = 1;
    assert_eq!(route.proposal(json!({})).unwrap(), 1);
    assert_eq!(route.proposal(json!({"candidate":0})).unwrap(), 0);
    let mut retry = expected;
    retry["phase"] = json!("retry");
    retry["status"] = json!(429);
    retry["current"] = json!(5);
    assert_eq!(route.input(Some(429)), retry);
}

#[test]
fn model_routing_fails_closed_if_a_target_or_its_parameters_change() {
    let registry = registry();
    let (_dir, route) = snapshot(&registry);
    let candidate = &route.candidates[1];
    assert!(candidate.current(&registry, WINDOW));
    // 只篡改本次内存快照，绝不改动系统凭据或全局版本。
    let mut stale = Candidate::find(&registry, "other", 5, WINDOW).unwrap();
    stale.credential_version = stale.credential_version.map(|v| v.wrapping_add(1));
    assert!(!stale.current(&registry, WINDOW));
    assert!(!candidate.current(&registry, WINDOW + 1));
    let mut altered = registry.clone();
    altered.channels[1].base_url = "https://changed.invalid".into();
    assert!(!candidate.current(&altered, WINDOW));
    let mut altered = registry.clone();
    altered.models[1].extra_body = Some(json!({"model":"hidden-other"}));
    assert!(!candidate.current(&altered, WINDOW));
    assert!(Candidate::find(&altered, "other", 1, WINDOW).is_none());
    let mut altered = registry;
    altered.models.remove(1);
    assert!(!candidate.current(&altered, WINDOW));
    assert!(Candidate::find(&altered, "other", 1, WINDOW).is_none());
}

#[test]
fn model_routing_old_registry_defaults_to_no_candidates() {
    let registry: LlmRegistry =
        serde_json::from_value(json!({"subagentModels":[{"modelId":"other"}]})).unwrap();
    assert!(registry.routing_model_ids.is_empty());
    assert!(serde_json::to_value(&registry)
        .unwrap()
        .get("routingModelIds")
        .is_none());
    let selected = json!({"routingModelIds":["first","second"]});
    let registry: LlmRegistry = serde_json::from_value(selected.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(registry).unwrap()["routingModelIds"],
        selected["routingModelIds"]
    );
}

#[tokio::test]
async fn model_routing_checks_plugin_registration_without_reading_credentials() {
    use crate::plugins::{test_plugin_bundle, ACCOUNT_USE, MODEL_PROVIDER};

    let dir = tempfile::tempdir().unwrap();
    let host = PluginManager::new(dir.path());
    for auth in ["none", "bearer", "account"] {
        let id = format!("routing.{auth}");
        let mut grants = vec![MODEL_PROVIDER];
        if auth == "account" {
            grants.push(ACCOUNT_USE);
        }
        let bytes = test_plugin_bundle(
            &id,
            "1.0.0",
            r#"(func (export "run") (param i32 i32) (result i32) unreachable)"#,
            |manifest| {
                manifest["api"] = json!("^2.7");
                manifest["permissions"] = json!({"required":grants,"optional":[]});
                manifest["modelProvider"] = json!({
                    "auth":auth, "endpoint":"https://example.invalid/test",
                    "modelsOp":2, "requestOp":3, "eventOp":4
                });
                if auth == "account" {
                    manifest["services"] = json!({"accounts":{}});
                }
            },
        );
        let preview = host
            .inspect(
                async { Ok(bytes.clone()) },
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        let item = host
            .install(
                async { Ok(bytes) },
                preview.digest,
                None,
                grants.iter().map(|s| (*s).to_owned()).collect(),
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        assert!(host.model_identity(&id).await.is_ok());
        let identity = host.routing_model_identity(&id).await;
        if auth == "none" {
            let (revision, name) = identity.unwrap();
            assert_eq!(revision, item.revision);
            assert!(name.contains(&id));
        } else {
            assert!(identity.is_err(), "尚无已登记凭据或有效账号，不能推荐目标");
        }
    }
}
