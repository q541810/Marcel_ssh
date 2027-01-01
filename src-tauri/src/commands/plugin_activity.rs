use tauri::State;

use crate::error::AppError;
use crate::plugins::{PluginManager, TaskOrder, TaskView};

/// 只接受任务中心的匿名卡片。插件不能用返回值发起宿主操作。
#[tauri::command]
pub(crate) async fn plugin_task_order(
    manager: State<'_, PluginManager>,
    view: TaskView,
    request_id: String,
) -> Result<Option<TaskOrder>, AppError> {
    Ok(manager.task_order(view, request_id).await?)
}
