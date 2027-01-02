//! 本机文件选择器 → Rust 检查 → 展示清单 → 重读并核对 → 试启动 → 原子安装。
//! 常驻界面只拿到已授权的入口和操作结果，不把 WASM 字节、路径或系统凭据交给界面。
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::error::AppError;
use crate::plugins::{
    Change, ExchangeBinding, ExchangeChange, ExtensionTarget, ImportTarget, Installed, PluginError,
    PluginManager, Preview, ProfileChange, ProfileState, ProviderBinding, ProviderKind, RunResult,
    ServiceChange, ServiceState, UiRegistration, MAX_PACKAGE_BYTES,
};
use crate::util::{is_content_uri, open_content_uri_file, validate_local_path, ContentOpenMode};

impl From<PluginError> for AppError {
    fn from(error: PluginError) -> Self {
        match error {
            PluginError::Cancelled => Self::Cancelled("插件操作".into()),
            PluginError::Conflict => Self::PluginConflict(error.to_string()),
            _ => Self::Other(error.to_string()),
        }
    }
}

fn read_error(_: impl std::fmt::Display) -> PluginError {
    PluginError::Invalid("无法读取插件文件，请重新选择并允许读取".into())
}

async fn read_bounded(file: impl AsyncRead + Unpin) -> Result<Vec<u8>, PluginError> {
    // SAF 流长度可能未知或变化。单独探测越界的第一个字节，避免为了它
    // 把已经装满的 16 MiB 缓冲区扩容到 32 MiB。
    let mut bytes = Vec::with_capacity(32 * 1024);
    let mut reader = file.take(MAX_PACKAGE_BYTES as u64);
    while reader.limit() > 0 {
        if reader.read_buf(&mut bytes).await.map_err(read_error)? == 0 {
            return Ok(bytes);
        }
    }
    if reader
        .into_inner()
        .read(&mut [0])
        .await
        .map_err(read_error)?
        != 0
    {
        return Err(PluginError::Limit(format!(
            "插件包不能超过 {} MiB",
            MAX_PACKAGE_BYTES / 1024 / 1024
        )));
    }
    Ok(bytes)
}

async fn read_package<R: tauri::Runtime>(
    app: &AppHandle<R>,
    path: &str,
) -> Result<Vec<u8>, PluginError> {
    let path = validate_local_path(path).map_err(read_error)?;
    let file = if is_content_uri(&path) {
        open_content_uri_file(app, path, ContentOpenMode::Read)
            .await
            .map_err(read_error)?
    } else {
        let meta = tokio::fs::metadata(&path).await.map_err(read_error)?;
        if !meta.is_file() {
            return Err(PluginError::Invalid("请选择本机插件文件".into()));
        }
        tokio::fs::File::open(path).await.map_err(read_error)?
    };
    read_bounded(file).await
}

#[tauri::command]
pub async fn plugin_list(manager: State<'_, PluginManager>) -> Result<Vec<Installed>, AppError> {
    Ok(manager.list().await?)
}

/// WebView 只上报环境变化，不允许指定插件、入口、账号或任意事件名。
#[tauri::command]
pub fn plugin_environment(
    manager: State<'_, PluginManager>,
    foreground: bool,
    keep_alive: bool,
    online: bool,
) {
    manager.plugin_environment(foreground, keep_alive, online);
}

#[tauri::command]
pub async fn plugin_ui_list(
    manager: State<'_, PluginManager>,
) -> Result<Vec<UiRegistration>, AppError> {
    let mut entries = manager.ui_list().await?;
    // 只把发给渲染器的工具匹配键换成 Agent 实际使用的名称，清单与授权页保留
    // 作者填写的稳定标识。名称匹配不赋予调用该工具或读取其参数、结果的权限。
    for entry in &mut entries {
        let ui = &mut entry.contribution;
        if let Some((plugin, tool)) = ui.plugin_tool_key() {
            ui.key = Some(crate::agent::tools::plugin::plugin_tool_name(plugin, tool));
        }
    }
    Ok(entries)
}

#[tauri::command]
pub async fn plugin_ui_check_host(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    entry: String,
    operation: String,
    permit: Option<String>,
    scope: Option<String>,
) -> Result<(), AppError> {
    Ok(manager
        .for_ui(permit.as_deref(), scope.as_deref().unwrap_or_default())?
        .check_ui_host(id, revision, entry, operation)
        .await?)
}

#[tauri::command]
pub async fn plugin_ui_grant_once(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    entry: String,
    operation: String,
    scope: String,
) -> Result<String, AppError> {
    Ok(manager
        .grant_ui_once(id, revision, entry, operation, scope)
        .await?)
}

#[tauri::command]
pub fn plugin_ui_release(manager: State<'_, PluginManager>, permit: String) {
    manager.release_ui_permit(&permit);
}

#[tauri::command]
pub async fn plugin_profiles(
    manager: State<'_, PluginManager>,
    conversation_id: String,
) -> Result<ProfileState, AppError> {
    Ok(manager.profiles(conversation_id).await?)
}

#[tauri::command]
pub async fn plugin_profile_change(
    manager: State<'_, PluginManager>,
    conversation_id: String,
    change: ProfileChange,
) -> Result<ProfileState, AppError> {
    Ok(manager.change_profile(conversation_id, change).await?)
}

#[tauri::command]
pub async fn plugin_module_call(
    manager: State<'_, PluginManager>,
    id: String,
    arguments: serde_json::Value,
    request_id: String,
) -> Result<serde_json::Value, AppError> {
    Ok(manager
        .call_native_module(id, arguments, request_id)
        .await?)
}

#[tauri::command]
pub async fn plugin_exchange_list(
    manager: State<'_, PluginManager>,
) -> Result<Vec<ExchangeBinding>, AppError> {
    Ok(manager.exchange_bindings().await?)
}

#[tauri::command]
pub async fn plugin_exchange_select(
    manager: State<'_, PluginManager>,
    change: ExchangeChange,
) -> Result<Vec<ExchangeBinding>, AppError> {
    Ok(manager.select_exchange(change).await?)
}

#[tauri::command]
pub async fn plugin_ui_service_state(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
) -> Result<ServiceState, AppError> {
    Ok(manager.ui_service_state(id, revision).await?)
}

#[tauri::command]
pub async fn plugin_ui_store(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    contribution_id: String,
    key: String,
) -> Result<crate::plugins::StoreValue, AppError> {
    Ok(manager.ui_store(id, revision, contribution_id, key).await?)
}

/// 广播只表明需要重读，不能让另一个页面借事件获得数据。
pub(crate) fn observe_stores(app: tauri::AppHandle, plugins: &PluginManager) {
    use tauri::Emitter;
    let mut changes = plugins.subscribe_stores();
    tauri::async_runtime::spawn(async move {
        while changes.changed().await.is_ok() {
            let _ = app.emit_to("main", "plugin-stores-changed", ());
        }
    });
}

#[tauri::command]
pub async fn plugin_providers(
    manager: State<'_, PluginManager>,
) -> Result<Vec<ProviderBinding>, AppError> {
    Ok(manager.provider_bindings().await?)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSelection {
    kind: ProviderKind,
    selection: String,
}

#[tauri::command]
pub async fn plugin_reset_providers(
    manager: State<'_, PluginManager>,
    expected: Vec<ProviderSelection>,
) -> Result<Vec<ProviderBinding>, AppError> {
    let selections = expected
        .into_iter()
        .map(|s| (s.kind, s.selection))
        .collect();
    Ok(manager.reset_providers(selections).await?)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderTarget {
    id: String,
    revision: String,
}

#[tauri::command]
pub async fn plugin_select_provider(
    manager: State<'_, PluginManager>,
    kind: ProviderKind,
    selection: String,
    target: Option<ProviderTarget>,
) -> Result<Vec<ProviderBinding>, AppError> {
    let target = target.map(|t| ExtensionTarget {
        id: t.id,
        revision: t.revision,
        selection: None,
    });
    Ok(manager.select_provider(kind, selection, target).await?)
}

#[tauri::command]
pub async fn plugin_inspect<R: tauri::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    path: String,
    request_id: String,
    importer: Option<ImportTarget>,
) -> Result<Preview, AppError> {
    Ok(manager
        .inspect_with(read_package(&app, &path), request_id, importer)
        .await?)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn plugin_install<R: tauri::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    path: String,
    digest: String,
    expected_revision: Option<String>,
    grants: Vec<String>,
    request_id: String,
    importer: Option<ImportTarget>,
    migrate: Option<bool>,
) -> Result<Installed, AppError> {
    Ok(manager
        .install_selected(
            read_package(&app, &path),
            digest,
            expected_revision,
            grants,
            request_id,
            importer,
            migrate.unwrap_or(false),
        )
        .await?)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn plugin_reload<R: tauri::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    path: String,
    digest: String,
    grants: Vec<String>,
    request_id: String,
) -> Result<Installed, AppError> {
    Ok(manager
        .reload(
            read_package(&app, &path),
            id,
            revision,
            digest,
            grants,
            request_id,
        )
        .await?)
}

#[tauri::command]
pub async fn plugin_change(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    change: Change,
    grants: Vec<String>,
    request_id: String,
) -> Result<Option<Installed>, AppError> {
    Ok(manager
        .change(id, revision, change, grants, request_id)
        .await?)
}

#[tauri::command]
pub async fn plugin_set_model_key(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    key: Option<String>,
) -> Result<Installed, AppError> {
    Ok(manager.set_model_key(id, revision, key).await?)
}

#[tauri::command]
pub async fn plugin_configure(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    change: ServiceChange,
    request_id: String,
) -> Result<Installed, AppError> {
    Ok(manager.configure(id, revision, change, request_id).await?)
}

#[tauri::command]
pub async fn plugin_login<R: tauri::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    label: String,
    request_id: String,
) -> Result<Installed, AppError> {
    // 网址由验过包的宿主构造。WebView 和 WASM 都不能传入跳转地址或接收授权码。
    Ok(manager
        .login(id, revision, label, request_id, move |url| {
            app.opener().open_url(url, None::<&str>).map_err(|_| {
                PluginError::Runtime("无法打开授权页面，请检查默认浏览器后重试".into())
            })
        })
        .await?)
}

#[tauri::command]
pub async fn plugin_run(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    action: String,
    input: String,
    request_id: String,
) -> Result<RunResult, AppError> {
    Ok(manager.run(id, revision, action, input, request_id).await?)
}

#[tauri::command]
pub async fn plugin_ui_run(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    contribution_id: String,
    action: String,
    input: String,
    request_id: String,
) -> Result<RunResult, AppError> {
    Ok(manager
        .run_ui(id, revision, contribution_id, action, input, request_id)
        .await?)
}

#[tauri::command]
pub fn plugin_cancel(manager: State<'_, PluginManager>, request_id: String) -> bool {
    manager.cancel(&request_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streams_of_unknown_size_are_bounded() {
        let data = tokio::io::repeat(1);
        assert!(matches!(
            read_bounded(data).await,
            Err(PluginError::Limit(_))
        ));
        let at_limit = tokio::io::repeat(7).take(MAX_PACKAGE_BYTES as u64);
        let full = read_bounded(at_limit).await.unwrap();
        assert_eq!(full.len(), MAX_PACKAGE_BYTES);
        assert_eq!(full.capacity(), MAX_PACKAGE_BYTES);
        let mut bytes = &b"zip"[..];
        assert_eq!(read_bounded(&mut bytes).await.unwrap(), b"zip");
    }

    #[test]
    fn stale_confirmation_and_cancellation_have_distinct_kinds() {
        for (e, expected) in [
            (PluginError::Conflict, "PluginConflict"),
            (PluginError::Cancelled, "Cancelled"),
        ] {
            let json = serde_json::to_value(AppError::from(e)).unwrap();
            assert_eq!(json["kind"], expected);
        }
    }
}

#[cfg(test)]
mod ipc_tests {
    use super::*;
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

    /// 用最小的权限探针走一遍真实 ZIP、文件路径、Tauri 参数反序列化和返回值。
    /// 不读应用目录，不使用正在运行的窗口或 WebView。
    fn fixture(path: &std::path::Path, customize: impl FnOnce(&mut Value)) {
        let wasm = wat::parse_str(
            r#"(module
            (import "marcel_v1" "host_info" (func $info (param i32 i32) (result i32)))
            (memory (export "memory") 1)
            (func (export "buf") (result i32) i32.const 0)
            (func (export "run") (param i32 i32) (result i32)
              i32.const 0 i32.const 256 call $info)
        )"#,
        )
        .unwrap();
        let mut manifest = json!({
            "formatVersion":1,"id":"env.test","name":"权限探针","version":"1.0.0",
            "api":"^2.0","runtime":"wasm32-wasip1","platforms":[std::env::consts::OS],
            "permissions":{"required":["host.info"],"optional":[]},
            "actions":[{"id":"info","name":"环境","op":1}],
            "bufferBytes":256,"moduleSha256":format!("{:x}",Sha256::digest(&wasm)),
        });
        customize(&mut manifest);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", opts).unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.start_file("plugin.wasm", opts).unwrap();
        zip.write_all(&wasm).unwrap();
        zip.finish().unwrap();
    }

    fn ipc(dir: &std::path::Path) -> impl Fn(&str, Value) -> Result<Value, Value> {
        let app = mock_builder()
            .manage(PluginManager::new(dir))
            .invoke_handler(tauri::generate_handler![
                plugin_list,
                plugin_ui_list,
                plugin_inspect,
                plugin_install,
                plugin_change,
                plugin_set_model_key,
                plugin_configure,
                plugin_login,
                plugin_run,
                plugin_ui_run,
                plugin_cancel
            ])
            .build(mock_context(noop_assets()))
            .unwrap();
        let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        move |cmd: &str, args: Value| {
            let _keep_alive = &app;
            get_ipc_response(
                &view,
                tauri::webview::InvokeRequest {
                    cmd: cmd.into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: tauri::ipc::InvokeBody::Json(args),
                    headers: Default::default(),
                    invoke_key: INVOKE_KEY.to_string(),
                },
            )
            .map(|b| b.deserialize::<Value>().unwrap())
        }
    }

    #[test]
    fn install_migration_requires_an_explicit_tauri_flag_and_matching_revision() {
        let dir = tempfile::tempdir().unwrap();
        let call = ipc(dir.path());
        let path = dir.path().join("migration.zip");
        let mut revision = Value::Null;
        for (version, migrate, expected) in [
            ("1.0.0", None, "原始"),
            ("1.1.0", Some(false), "原始"),
            ("1.2.0", Some(true), "原始!"),
            ("1.3.0", None, "原始"),
        ] {
            let bytes = crate::plugins::test_javascript_bundle(
                "test.migrate", version,
                "export function run(op,raw){return {settings:{title:JSON.parse(raw).settings.title+'!'}}}",
                |m| {
                    m["api"] = json!("^2.15");
                    m["actions"] = json!([{"id":"show","name":"显示","op":1}]);
                    m["permissions"]["required"] = json!(["storage.local"]);
                    m["services"] = json!({
                        "settings":[{"id":"title","label":"名称","kind":"text","default":"原始"}],
                        "migration":{"from":"^1.0","op":7,"keys":["name"],"settings":["title"]}
                    });
                },
            );
            std::fs::write(&path, bytes).unwrap();
            let preview =
                call("plugin_inspect", json!({"path":path,"requestId":"preview"})).unwrap();
            let mut request = json!({"path":path,"requestId":"install","digest":preview["digest"],
                "expectedRevision":revision,"grants":["storage.local"]});
            if let Some(flag) = migrate {
                request["migrate"] = json!(flag);
            }
            if migrate == Some(true) {
                let mut stale = request.clone();
                stale["expectedRevision"] = json!("stale");
                assert!(call("plugin_install", stale).is_err());
            }
            let installed = call("plugin_install", request).unwrap();
            assert_eq!(installed["services"]["settings"]["title"], expected);
            revision = installed["revision"].clone();
        }
    }

    #[test]
    fn conversion_through_tauri_requires_explicit_selection_and_new_grants() {
        let dir = tempfile::tempdir().unwrap();
        let call = ipc(dir.path());
        let adapter = dir.path().join("转换器.zip");
        let bytes = crate::plugins::test_javascript_bundle(
            "test.import",
            "1.0.0",
            "export function run(_,raw){return JSON.parse(JSON.parse(raw).files.source.text)}",
            |m| {
                m["permissions"]["required"] = json!(["importer:test"]);
                m["services"] = json!({"importers":[{"id":"test","name":"离线导入","extensions":["note"],"op":1}]});
            },
        );
        std::fs::write(&adapter, bytes).unwrap();
        let preview = call(
            "plugin_inspect",
            json!({"path":adapter,"requestId":"inspect"}),
        )
        .unwrap();
        let installed = call(
            "plugin_install",
            json!({"path":adapter,"requestId":"install",
            "digest":preview["digest"],"grants":["importer:test"]}),
        )
        .unwrap();
        let selection =
            json!({"id":"test.import","revision":installed["revision"],"format":"test"});
        let path = dir.path().join("离线工具.note");
        let payload = json!({
            "manifest":{"id":"local.note","formatVersion":1,"version":"1.0.0","name":"独立子包",
                "platforms":[std::env::consts::OS],"runtime":"javascript","api":"^2.9",
                "runtimeFeatures":["js.compat"],"bufferBytes":4096,
                "permissions":{"required":["host.info"],"optional":[]},
                "actions":[{"id":"info","name":"平台","op":1}]},
            "files":{
                "plugin.js":{"text":"export {run} from './lib/module.mjs'"},
                "lib/module.mjs":{"text":"export function run(op,input,host){return host.info.platform}"}
            }
        });
        std::fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();
        let mut request = json!({"path":path,"requestId":"preview-child"});
        assert!(call("plugin_inspect", request.clone()).is_err());
        request["importer"] = selection;
        let child = call("plugin_inspect", request.clone()).unwrap();
        assert_eq!(child["manifest"]["imported"]["sourceId"], "local.note");
        assert!(!child.to_string().contains("host.info.platform"));
        request["requestId"] = json!("install-child");
        request["digest"] = child["digest"].clone();
        request["grants"] = json!(["importer:test"]);
        assert!(call("plugin_install", request.clone()).is_err());
        request["grants"] = json!(["host.info"]);
        let entry = call("plugin_install", request).unwrap();
        let result = call(
            "plugin_run",
            json!({
                "id":entry["manifest"]["id"],"revision":entry["revision"],"action":"info",
                "input":"","requestId":"run"
            }),
        )
        .unwrap();
        assert_eq!(result["output"], std::env::consts::OS);
    }

    #[test]
    fn local_zip_through_tauri_enforces_grant_and_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("环境 插件.marcel-plugin");
        let tool_key = "plugin:sample.studio:count";
        fixture(&path, |manifest| {
            manifest["api"] = json!("^2.4");
            manifest["permissions"]["optional"] = json!(["ui:details"]);
            manifest["ui"] = json!([{
                "slot":"agent.tool.after","key":tool_key,"id":"details","label":"查看详情",
                "view":{"kind":"button","label":"查看环境","action":"info"}
            }]);
        });
        let call = ipc(dir.path());
        let preview = call("plugin_inspect", json!({"path":path,"requestId":"inspect"})).unwrap();
        assert_eq!(preview["manifest"]["id"], "env.test");
        assert_eq!(preview["downgrade"], false);
        let mut install = json!({"path":path,"requestId":"install","digest":preview["digest"],
            "expectedRevision":null,"grants":[]});
        assert!(call("plugin_install", install.clone()).is_err());
        assert_eq!(call("plugin_list", json!({})).unwrap(), json!([]));
        install["grants"] = json!(["host.info", "ui:details"]);
        let entry = call("plugin_install", install.clone()).unwrap();
        assert_eq!(entry["needsRegrant"], false);
        assert_eq!(entry["hasModelKey"], false);
        let set_key = |item: &Value, key: Option<&str>| {
            call(
                "plugin_set_model_key",
                json!({"id":"env.test","revision":item["revision"],"key":key}),
            )
        };
        assert!(set_key(&entry, Some("unused-test-key")).is_err());
        assert_eq!(
            call("plugin_install", install).unwrap_err()["kind"],
            "PluginConflict"
        );
        let run = json!({"id":"env.test","revision":entry["revision"],"action":"info",
            "input":"","requestId":"run"});
        let result = call("plugin_run", run.clone()).unwrap();
        let info: Value = serde_json::from_str(result["output"].as_str().unwrap()).unwrap();
        assert_eq!(info["platform"], std::env::consts::OS);
        assert_eq!(result["memoryBytes"], 65536);
        let ui = call("plugin_ui_list", json!({})).unwrap();
        assert_eq!(ui.as_array().unwrap().len(), 1);
        assert_eq!(ui[0]["pluginId"], "env.test");
        assert_eq!(ui[0]["pluginName"], "权限探针");
        assert_eq!(ui[0]["revision"], entry["revision"]);
        assert_eq!(entry["manifest"]["ui"][0]["key"], tool_key);
        assert_eq!(
            ui[0]["contribution"]["key"],
            crate::agent::tools::plugin::plugin_tool_name("sample.studio", "count")
        );
        assert!(call("plugin_ui_run", run.clone()).is_err());
        let mut ui_run = run.clone();
        ui_run["contributionId"] = json!("details");
        let invoked = call("plugin_ui_run", ui_run.clone()).unwrap();
        assert_eq!(invoked["output"], result["output"]);
        assert_eq!(
            call("plugin_cancel", json!({"requestId":"run"})).unwrap(),
            false
        );
        let disabled = call(
            "plugin_change",
            json!({"id":"env.test","revision":entry["revision"],
            "change":"disable","requestId":"stop","grants":[]}),
        )
        .unwrap();
        assert_eq!(disabled["grants"], json!([]));
        assert_eq!(call("plugin_ui_list", json!({})).unwrap(), json!([]));
        assert_eq!(
            call("plugin_ui_run", ui_run).unwrap_err()["kind"],
            "PluginConflict"
        );
        assert_eq!(
            call("plugin_run", run).unwrap_err()["kind"],
            "PluginConflict"
        );
        assert!(call(
            "plugin_change",
            json!({"id":"env.test","revision":disabled["revision"],
            "change":"remove","requestId":"remove","grants":[]})
        )
        .unwrap()
        .is_null());

        // 同名重新导入后，凭据只允许写入已经授权的当前模型修订。
        fixture(&path, |manifest| {
            manifest["api"] = json!("^2.1");
            manifest["permissions"]["required"] = json!(["host.info", "model.provider"]);
            manifest["modelProvider"] = json!({
                "endpoint":"https://example.invalid/test","auth":"bearer",
                "modelsOp":2,"requestOp":3,"eventOp":4
            });
        });
        let preview = call("plugin_inspect", json!({"path":path,"requestId":"inspect"})).unwrap();
        let model = call(
            "plugin_install",
            json!({"path":path,"requestId":"install","digest":preview["digest"],
            "expectedRevision":null,"grants":["host.info","model.provider"]}),
        )
        .unwrap();
        let dummy = "ipc-synthetic-model-token";
        let saved = set_key(&model, Some(dummy)).unwrap();
        assert_eq!(saved["hasModelKey"], true);
        assert_ne!(model["revision"], saved["revision"]);
        assert!(!saved.to_string().contains(dummy));
        assert!(!call("plugin_list", json!({}))
            .unwrap()
            .to_string()
            .contains(dummy));
        let conflict = set_key(&model, Some(dummy)).unwrap_err();
        assert_eq!(conflict["kind"], "PluginConflict");
        assert!(!conflict.to_string().contains(dummy));
        let cleared = set_key(&saved, None).unwrap();
        assert_eq!(cleared["hasModelKey"], false);
        assert_ne!(saved["revision"], cleared["revision"]);

        // 由非 OAuth 的服务插件走一遍实际 IPC。页面只能传账号别名与用户输入，
        // 即使伪造登录操作，也不能自己指定一个网址让宿主打开。
        fixture(&path, |manifest| {
            manifest["id"] = json!("local.keys");
            manifest["api"] = json!("^2.2");
            manifest["permissions"]["required"] =
                json!(["host.info", "account.use", "network:info"]);
            manifest["services"] = json!({
                "accounts":{"header":"X-Api-Key","prefix":""},
                "routes":[{"id":"info","name":"详情","endpoint":"https://example.invalid/status",
                           "method":"GET","useAccount":true}],
                "settings":[{"id":"verbose","label":"详细显示","kind":"toggle","default":true}]
            });
        });
        let preview = call("plugin_inspect", json!({"path":path,"requestId":"inspect"})).unwrap();
        let local = call(
            "plugin_install",
            json!({"path":path,"requestId":"install","digest":preview["digest"],
                "expectedRevision":null,"grants":["host.info","account.use","network:info"]}),
        )
        .unwrap();
        let update = |item: &Value, change: Value| {
            call(
                "plugin_configure",
                json!({"id":"local.keys","revision":item["revision"],
                "requestId":"edit", "change":change}),
            )
        };
        assert_eq!(local["services"]["settings"]["verbose"], true);
        assert!(call(
            "plugin_login",
            json!({"id":"local.keys","revision":local["revision"],
            "requestId":"login","label":"本机","url":"https://example.invalid"})
        )
        .is_err());
        assert!(update(&local, json!({"type":"settings","values":{"secret":"x"}})).is_err());
        let configured = update(
            &local,
            json!({"type":"settings","values":{"verbose":false}}),
        )
        .unwrap();
        let account = update(
            &configured,
            json!({"type":"addKey","label":"本机","key":dummy}),
        )
        .unwrap();
        let id = &account["services"]["activeAccount"];
        assert!(id.is_string());
        assert_eq!(account["services"]["accounts"][0]["label"], "本机");
        assert_eq!(account["services"]["settings"]["verbose"], false);
        assert!(!account.to_string().contains(dummy));
        assert!(!call("plugin_list", json!({}))
            .unwrap()
            .to_string()
            .contains(dummy));
        let remove = json!({"type":"removeAccount","accountId":id});
        assert_eq!(
            update(&configured, remove.clone()).unwrap_err()["kind"],
            "PluginConflict"
        );
        let removed = update(&account, remove).unwrap();
        assert_eq!(removed["services"]["accounts"], json!([]));
        assert!(removed["services"]["activeAccount"].is_null());
    }
}
