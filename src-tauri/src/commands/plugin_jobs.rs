//! 仅宿主的插件管理页能启动和控制长任务。检查点留在 Rust 侧。
use tauri::State;

use crate::error::AppError;
use crate::plugins::{JobAction, PluginJob, PluginManager};

#[tauri::command]
pub async fn plugin_jobs(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
) -> Result<Vec<PluginJob>, AppError> {
    Ok(manager.jobs(id, revision).await?)
}

#[tauri::command]
pub async fn plugin_job_change(
    manager: State<'_, PluginManager>,
    id: String,
    revision: String,
    job_id: String,
    attempt: Option<String>,
    action: JobAction,
    input: Option<String>,
) -> Result<Vec<PluginJob>, AppError> {
    Ok(manager
        .change_job(id, revision, job_id, attempt, action, input)
        .await?)
}
