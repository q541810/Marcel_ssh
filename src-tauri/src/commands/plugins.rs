//! 本机文件选择器 → Rust 检查 → 展示清单 → 重读并核对 → 试启动 → 原子安装。
//! 只返回清单和手动试运行的文本，不把可执行字节、路径或系统凭据传给插件。
use tauri::{AppHandle, State};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::error::AppError;
use crate::plugins::{
    Change, Installed, PluginError, PluginManager, Preview, RunResult, MAX_PACKAGE_BYTES,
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

#[tauri::command]
pub async fn plugin_inspect<R: tauri::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    path: String,
    request_id: String,
) -> Result<Preview, AppError> {
    Ok(manager
        .inspect(read_package(&app, &path), request_id)
        .await?)
}

#[tauri::command]
pub async fn plugin_install<R: tauri::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManager>,
    path: String,
    digest: String,
    expected_revision: Option<String>,
    grants: Vec<String>,
    request_id: String,
) -> Result<Installed, AppError> {
    Ok(manager
        .install(
            read_package(&app, &path),
            digest,
            expected_revision,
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
    fn fixture(path: &std::path::Path, with_model: bool) {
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
        if with_model {
            manifest["api"] = json!("^2.1");
            manifest["permissions"]["required"] = json!(["host.info", "model.provider"]);
            manifest["modelProvider"] = json!({
                "endpoint":"https://example.invalid/test","auth":"bearer",
                "modelsOp":2,"requestOp":3,"eventOp":4
            });
        }
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", opts).unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.start_file("plugin.wasm", opts).unwrap();
        zip.write_all(&wasm).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn local_zip_through_tauri_enforces_grant_and_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("环境 插件.marcel-plugin");
        fixture(&path, false);
        let app = mock_builder()
            .manage(PluginManager::new(dir.path()))
            .invoke_handler(tauri::generate_handler![
                plugin_list,
                plugin_inspect,
                plugin_install,
                plugin_change,
                plugin_set_model_key,
                plugin_run,
                plugin_cancel
            ])
            .build(mock_context(noop_assets()))
            .unwrap();
        let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let call = |cmd: &str, args: Value| {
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
        };
        let preview = call("plugin_inspect", json!({"path":path,"requestId":"inspect"})).unwrap();
        assert_eq!(preview["manifest"]["id"], "env.test");
        assert_eq!(preview["downgrade"], false);
        let mut install = json!({"path":path,"requestId":"install","digest":preview["digest"],
            "expectedRevision":null,"grants":[]});
        assert!(call("plugin_install", install.clone()).is_err());
        assert_eq!(call("plugin_list", json!({})).unwrap(), json!([]));
        install["grants"] = json!(["host.info"]);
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
        fixture(&path, true);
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
    }
}
