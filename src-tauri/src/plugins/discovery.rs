//! 给插件开发者看的宿主目录。不读取插件库、账号、设置、文件或当前对话。
use serde_json::{json, Map, Value};

use super::{
    execution::SLOTS,
    package::{
        EventDispatch, ResourceUsage, ACCOUNT_USE, CODE_EXECUTE, FORMAT_VERSION, JS_COMPAT,
        JS_EXTERNAL, MAX_MANIFEST_BYTES, MODEL_PROVIDER, PLATFORMS, RESOURCES, RUNTIME_JS,
        RUNTIME_UI, RUNTIME_WASM,
    },
    runtime::{
        JS_MAX_HEAP_BYTES, JS_MAX_IMPORT_DEPTH, JS_MAX_STACK_BYTES, WASM_LINEAR_MEMORY_BYTES,
    },
    AutomationEvent, Device, HookEvent, ModelAuth, ModelStreamFormat, ProviderKind,
    MAX_BUFFER_BYTES, MAX_PACKAGE_BYTES, MAX_PLUGIN_FILE_BYTES, STORAGE_LOCAL,
};

fn resource_catalog() -> Map<String, Value> {
    RESOURCES
        .into_iter()
        .map(|spec| {
            let mut entry = match spec.usage {
                ResourceUsage::Network => json!({
                    "step": spec.name, "approvalBy": ["origin", "method"],
                    "duration": ["once", "session"], "useAccount": false,
                    "modelRoute": "$network", "modelRequires": [MODEL_PROVIDER, spec.permission],
                }),
                ResourceUsage::Credential => json!({
                    "step": "credential", "defaultScope": "plugin",
                    "accountScope": "account", "accountRequires": [ACCOUNT_USE],
                }),
                ResourceUsage::ResponseHeaders(network) => json!({
                    "step": network.name, "field": spec.name, "explicitNames": true,
                    "requiresResource": network.name, "requires": [network.permission],
                    "modelRequest": false,
                }),
            };
            entry["permission"] = spec.permission.into();
            (spec.name.to_owned(), entry)
        })
        .collect()
}

/// 这里只回答宿主支持什么。权限名中的通配符是宿主能力类别，不能当作已授权项。
pub fn capability_catalog() -> Value {
    let device = Device::CURRENT;
    let slots: Value = serde_json::from_str(include_str!("../../../src/lib/pluginUiSlots.json"))
        .expect("invalid plugin UI slots");
    let operations: Value =
        serde_json::from_str(include_str!("../../../src/lib/pluginHostOperations.json"))
            .expect("invalid plugin host operations");
    let assets: Value = serde_json::from_str(include_str!("../../../src/lib/pluginUiAssets.json"))
        .expect("invalid plugin UI assets");
    let profile_only: Vec<_> = HookEvent::ALL
        .into_iter()
        .filter(|event| event.profile_only())
        .collect();
    json!({
        "formatVersion": FORMAT_VERSION,
        "apiVersion": device.api,
        "appVersion": device.app,
        "platform": device.platform,
        "platforms": PLATFORMS,
        "runtimes": [RUNTIME_WASM, RUNTIME_UI, RUNTIME_JS],
        "runtimeFeatures": [JS_COMPAT, JS_EXTERNAL],
        "externalCode": {"entry":"host.module", "engine":"QuickJS", "feature":JS_EXTERNAL,
            "requiredPermission":CODE_EXECUTE, "inheritsGrants":false},
        "modules": {"step":"modules", "scope":"granted", "services":"version", "events":"listeners"},
        "eventDispatch": [EventDispatch::Collect, EventDispatch::First, EventDispatch::Around],
        "around": {"step":"wrap", "servicePermission":"require:<id>",
            "publisherPermission":"point:<id>", "responderPermission":"respond:<id>",
            "before":"ascendingPluginId", "after":"reverse", "shortCircuit":true},
        "resources": resource_catalog(),
        "permissions": device.permissions,
        "providers": ProviderKind::ALL,
        "hooks": HookEvent::ALL,
        "profileOnlyHooks": profile_only,
        "callTools": super::package::query_tools(false),
        "chainTools": super::package::query_tools(true),
        "automationEvents": AutomationEvent::ALL,
        "jobs": {"permission":"job:<id>", "requires":[STORAGE_LOCAL],
            "service": {"start":["auto", "onDemand", "manual"], "restore":true,
                "background":true, "route":"<id>", "routePermission":"network:<id>"}},
        "uiComponents": {"slot":"ui.component", "import":"component.use:<id>",
            "export":"component.share:<id>"},
        "modelAuth": [ModelAuth::None, ModelAuth::Bearer, ModelAuth::Account],
        "modelStreamFormats": [
            ModelStreamFormat::Sse, ModelStreamFormat::Ndjson, ModelStreamFormat::Json
        ],
        "limits": {
            "maxPackageBytes": MAX_PACKAGE_BYTES,
            "maxManifestBytes": MAX_MANIFEST_BYTES,
            "maxBufferBytes": MAX_BUFFER_BYTES,
            "maxFileBytes": MAX_PLUGIN_FILE_BYTES,
            "wasmLinearMemoryBytes": WASM_LINEAR_MEMORY_BYTES,
            "jsHeapBytes": JS_MAX_HEAP_BYTES,
            "jsStackBytes": JS_MAX_STACK_BYTES,
            "jsImportDepth": JS_MAX_IMPORT_DEPTH,
            "executionSlots": SLOTS
        },
        "uiSlots": slots,
        "uiAssets": assets,
        "hostOperations": operations
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::package::NETWORK_REQUEST;

    #[test]
    fn resource_catalog_matches_manifest_permissions_and_step_requirements() {
        let catalog = capability_catalog();
        let resources = catalog["resources"].as_object().unwrap();
        assert_eq!(resources.len(), RESOURCES.len());
        for spec in RESOURCES {
            let entry = &resources[spec.name];
            assert_eq!(entry["permission"], spec.permission);
            assert!(Device::CURRENT.permissions.contains(&spec.permission));
        }
        let credentials = &resources["credentials"];
        assert_eq!(credentials["step"], "credential");
        assert_eq!(credentials["permission"], "credentials.local");
        assert!(credentials.get("requiresResource").is_none());
        assert_eq!(credentials["defaultScope"], "plugin");
        assert_eq!(credentials["accountScope"], "account");
        assert_eq!(credentials["accountRequires"], json!(["account.use"]));
        let headers = &resources["responseHeaders"];
        assert_eq!(headers["permission"], "network.responseHeaders");
        assert_eq!(headers["requiresResource"], "network");
        assert_eq!(headers["requires"], json!(["network.request"]));
        assert_eq!(headers["step"], "network");
        assert_eq!(headers["field"], "responseHeaders");
        assert_eq!(headers["explicitNames"], true);
        assert_eq!(headers["modelRequest"], false);
    }

    #[test]
    fn capability_catalog_uses_host_declarations_without_installation_state() {
        let catalog = capability_catalog();
        assert_eq!(catalog["apiVersion"], Device::CURRENT.api);
        assert_eq!(catalog["platform"], Device::CURRENT.platform);
        assert_eq!(catalog["runtimeFeatures"], json!([JS_COMPAT, JS_EXTERNAL]));
        assert_eq!(catalog["externalCode"]["requiredPermission"], CODE_EXECUTE);
        assert_eq!(catalog["externalCode"]["inheritsGrants"], false);
        assert_eq!(catalog["modules"]["scope"], "granted");
        assert_eq!(catalog["modules"]["services"], "version");
        assert_eq!(catalog["modules"]["events"], "listeners");
        assert_eq!(
            catalog["eventDispatch"],
            json!(["collect", "first", "around"])
        );
        assert_eq!(catalog["around"]["step"], "wrap");
        let network = &catalog["resources"]["network"];
        assert_eq!(network["approvalBy"], json!(["origin", "method"]));
        assert_eq!(network["duration"], json!(["once", "session"]));
        assert_eq!(network["useAccount"], false);
        assert_eq!(network["modelRoute"], "$network");
        assert_eq!(
            network["modelRequires"],
            json!([MODEL_PROVIDER, NETWORK_REQUEST])
        );
        assert_eq!(catalog["permissions"], json!(Device::CURRENT.permissions));
        assert_eq!(catalog["jobs"]["requires"], json!([STORAGE_LOCAL]));
        let service = &catalog["jobs"]["service"];
        assert_eq!(service["route"], "<id>");
        assert_eq!(service["routePermission"], "network:<id>");
        assert_eq!(catalog["automationEvents"], json!(AutomationEvent::ALL));
        assert_eq!(catalog["providers"], json!(ProviderKind::ALL));
        assert_eq!(catalog["hooks"], json!(HookEvent::ALL));
        assert!(catalog["callTools"]
            .as_array()
            .unwrap()
            .contains(&json!("read_file")));
        assert_eq!(
            catalog["chainTools"],
            json!(["http_get", "job_list", "search_files", "web_search"])
        );
        let controls = catalog["profileOnlyHooks"].as_array().unwrap();
        for event in HookEvent::ALL {
            assert_eq!(controls.contains(&json!(event)), event.profile_only());
        }
        assert_eq!(catalog["uiSlots"]["agent.message.body"]["keyed"], true);
        assert!(catalog["uiAssets"]["states"]["currentTask"].is_string());
        assert!(catalog["uiAssets"]["icons"]["puzzle"].is_string());
        assert_eq!(
            catalog["hostOperations"]["draft.read"]["target"],
            "conversation"
        );
        assert_eq!(catalog["limits"]["executionSlots"], SLOTS);
        assert_eq!(catalog["limits"]["jsHeapBytes"], JS_MAX_HEAP_BYTES);
        assert_eq!(catalog["limits"]["jsStackBytes"], JS_MAX_STACK_BYTES);
        assert_eq!(catalog["limits"]["jsImportDepth"], JS_MAX_IMPORT_DEPTH);
        assert!(catalog.get("active").is_none());
    }
}
