use crate::{error::AppError, AppState};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShareMode {
    Off,
    Read,
    Write,
}

/// Deliberately does not include open (returns an OS descriptor) or verify
/// (takes an internal cache path). Neither belongs in WebView.
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Control {
    Status,
    Activate,
    Create {
        name: String,
    },
    Restore {
        name: String,
        uri: String,
    },
    Rename {
        id: String,
        name: String,
    },
    ViewFile {
        id: String,
        path: String,
    },
    Stop {
        id: String,
    },
    Default {
        id: String,
    },
    Delete {
        id: String,
    },
    Measure {
        id: String,
    },
    ShowDocuments {
        id: String,
        enabled: bool,
    },
    PhoneMount {
        id: String,
        enabled: bool,
    },
    ShareFolder {
        id: String,
        path: String,
        name: String,
        mode: ShareMode,
    },
    Backup {
        id: String,
        uri: String,
    },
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

/// Directory access comes from Android's persisted tree grants. The frontend
/// cannot supply a URI or ask for an arbitrary phone path to be opened.
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum PhoneRequest {
    List,
    Add {
        writable: bool,
    },
    Forget {
        id: String,
    },
    Children {
        id: String,
        entry: Option<String>,
    },
    Select {
        id: String,
        entry: String,
    },
    View {
        id: String,
        entry: String,
    },
    Create {
        id: String,
        entry: Option<String>,
        name: String,
    },
}

#[tauri::command]
pub async fn linux_phone_folders(request: PhoneRequest) -> Result<serde_json::Value, AppError> {
    #[cfg(target_os = "android")]
    {
        let mut input = serde_json::json!(request);
        input["action"] = serde_json::json!("phoneFolders");
        crate::linux_runtime::request(input).await
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = request;
        Err(AppError::Other("请在安卓设备上访问手机文件夹".into()))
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
            serde_json::json!({"action":"viewFile","id":"env","path":"/root/file","writable":true}),
            serde_json::json!({"action":"viewFile","id":"env","uri":"content://another/file"}),
            serde_json::json!({"action":"shareFolder","id":"guest","path":"/","name":"Home","mode":"owner"}),
            serde_json::json!({"action":"showDocuments","id":"guest","enabled":true,"root":"/"}),
        ] {
            assert!(serde_json::from_value::<Control>(value).is_err());
        }
    }

    #[test]
    fn phone_choices_cannot_inject_uris_or_skip_the_picker() {
        for payload in [
            serde_json::json!({"op":"add","writable":true,"uri":"content://another/root"}),
            serde_json::json!({"op":"select","entry":"file"}),
            serde_json::json!({"op":"pick","folder":"favorite"}),
            serde_json::json!({"op":"create","id":"tree","name":"file","path":"/etc"}),
        ] {
            assert!(serde_json::from_value::<PhoneRequest>(payload).is_err());
        }
    }

    #[test]
    fn policy_requests_do_not_change_the_wire_names() {
        for payload in [
            serde_json::json!({"action":"showDocuments","id":"guest","enabled":false}),
            serde_json::json!({"action":"shareFolder","id":"guest","path":"/root/project","name":"Project","mode":"read"}),
            serde_json::json!({"action":"viewFile","id":"guest","path":"/root/报告.pdf"}),
        ] {
            let request = serde_json::from_value::<Control>(payload.clone()).unwrap();
            assert_eq!(serde_json::to_value(&request).unwrap(), payload);
        }
    }
}
