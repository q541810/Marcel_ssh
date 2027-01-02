//! 宿主选择任务目标；插件只能申请设置或清除已展示的目录和文本。
use serde::Deserialize;
use tauri::State;

use crate::agent::extensions::TaskContextTarget;
use crate::error::AppError;
use crate::plugins::{PluginError, PluginManager};
use crate::AppState;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskContextRequest {
    permit: String,
    id: String,
    revision: String,
    entry: String,
    session_id: String,
    connection_id: String,
    conversation_id: String,
    input: String,
}

#[tauri::command]
pub async fn plugin_task_context(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    request: TaskContextRequest,
) -> Result<String, AppError> {
    let TaskContextRequest {
        permit,
        id,
        revision,
        entry,
        session_id,
        connection_id,
        conversation_id,
        input,
    } = request;
    let manager = manager.for_ui(Some(&permit), &conversation_id)?;
    let target = TaskContextTarget::new(&state, &session_id, &conversation_id);
    manager
        .apply_task_context(
            id,
            revision,
            entry,
            &input,
            (&session_id, &conversation_id),
            || async {
                let live = target.resolve(None).await?;
                if live.0 != connection_id {
                    return Err(PluginError::Conflict);
                }
                Ok(live)
            },
        )
        .await?;
    Ok(r#"{"ack":true}"#.into())
}
