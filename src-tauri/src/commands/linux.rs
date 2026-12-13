use crate::{error::AppError, AppState};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

/// Deliberately does not include open (returns an OS descriptor) or verify
/// (takes an internal cache path). Neither belongs in WebView.
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Control {
    Status,
    Activate,
    Create { name: String },
    Restore { name: String, uri: String },
    Rename { id: String, name: String },
    Stop { id: String },
    Default { id: String },
    Delete { id: String },
    Measure { id: String },
    Backup { id: String, uri: String },
    Uninstall,
}

#[tauri::command]
pub async fn linux_control(
    state: State<'_, AppState>,
    request: Control,
) -> Result<serde_json::Value, AppError> {
    #[cfg(target_os = "android")]
    {
        let result = crate::linux_runtime::request(serde_json::json!(request)).await?;
        if let Control::Stop { id } | Control::Delete { id } = request {
            state
                .ssh_manager
                .disconnect_headless(&format!("device:linux:{id}"))
                .await;
        }
        Ok(result)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (state, request);
        Ok(serde_json::json!({"state":"unsupported"}))
    }
}

#[tauri::command]
pub async fn linux_connect(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    session_id: Option<String>,
) -> Result<String, AppError> {
    #[cfg(target_os = "android")]
    {
        let env = crate::linux_runtime::environment(Some(&id)).await?;
        state
            .ssh_manager
            .open_linux(&env, Some(app), session_id)
            .await
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, state, id, session_id);
        Err(AppError::Other("请在安卓设备上打开本机 Linux".into()))
    }
}

#[tauri::command]
pub async fn linux_package(
    app: AppHandle,
    action: String,
    uri: Option<String>,
) -> Result<serde_json::Value, AppError> {
    #[cfg(target_os = "android")]
    {
        crate::updater::package_action(app, action, uri).await
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, action, uri);
        Err(AppError::Update("此组件仅适用于安卓".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ui_cannot_request_native_fds_or_unverified_cache_paths() {
        for value in [
            serde_json::json!({"action":"open","id":"env"}),
            serde_json::json!({"action":"verify","path":"secret"}),
        ] {
            assert!(serde_json::from_value::<Control>(value).is_err());
        }
    }
}
