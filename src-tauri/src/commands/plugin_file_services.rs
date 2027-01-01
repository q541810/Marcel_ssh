//! 桌面和手机共用的文件服务确认。只有宿主持有会话和连接代次，WASM 只收到 input。
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;

use crate::error::AppError;
use crate::plugins::{PluginError, PluginManager, ProviderBinding, ProviderKind, Result};
use crate::AppState;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileServiceReview {
    session_id: String,
    generation: String,
    kind: ProviderKind,
    plugin_id: String,
    name: String,
    selection: String,
    revision: String,
}

fn changed() -> PluginError {
    PluginError::Conflict
}

async fn generation(state: &AppState, session_id: &str) -> Result<String> {
    state
        .ssh_manager
        .get_connection(session_id)
        .await
        .filter(|connection| !connection.headless)
        .map(|connection| connection.generation.to_string())
        .ok_or_else(|| PluginError::Denied("连接已断开，请重新连接并选择文件".into()))
}

async fn check(
    state: &AppState,
    manager: &PluginManager,
    session_id: &str,
    kind: ProviderKind,
    expected: Option<&FileServiceReview>,
) -> Result<(ProviderBinding, Option<FileServiceReview>)> {
    if !matches!(
        kind,
        ProviderKind::FilePreview | ProviderKind::FileEdit | ProviderKind::FileTransfer
    ) {
        return Err(PluginError::Denied("不支持此文件服务".into()));
    }
    let binding = manager.provider_binding(kind).await?;
    let current = if binding.plugin_id.is_some() {
        let target = binding.target()?;
        Some(FileServiceReview {
            session_id: session_id.to_owned(),
            generation: generation(state, session_id).await?,
            kind,
            plugin_id: target.id,
            name: binding.name.clone().ok_or_else(changed)?,
            selection: binding.selection.clone(),
            revision: target.revision,
        })
    } else {
        None
    };
    if expected.is_some() && current.as_ref() != expected {
        return Err(changed());
    }
    Ok((binding, current))
}

/// 确认前读取当前接收方。等待用户检查结果或选择保存位置时不占用插件运行名额，
/// 采纳改动、进入传输队列前用同一份 expected 复核。
#[tauri::command]
pub async fn plugin_check_file_service(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    session_id: String,
    kind: ProviderKind,
    expected: Option<FileServiceReview>,
) -> std::result::Result<Option<FileServiceReview>, AppError> {
    Ok(
        check(&state, &manager, &session_id, kind, expected.as_ref())
            .await?
            .1,
    )
}

#[tauri::command]
pub async fn plugin_file_service(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    expected: FileServiceReview,
    request_id: String,
    input: Value,
) -> std::result::Result<Value, AppError> {
    let (binding, _) = check(
        &state,
        &manager,
        &expected.session_id,
        expected.kind,
        Some(&expected),
    )
    .await?;
    let connected = async || {
        if generation(&state, &expected.session_id).await? != expected.generation {
            return Err(changed());
        }
        Ok(())
    };
    let result = manager
        .run_file_service(&binding, input, request_id, Box::pin(connected()))
        .await?;
    connected().await?;
    Ok(result)
}
