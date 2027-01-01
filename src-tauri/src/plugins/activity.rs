//! 设备级展示策略。始终由宿主保有任务、作业和通知目标，插件只看匿名状态。
use std::{future::Future, time::Duration};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    valid_label, ExtensionCall, ExtensionContext, PluginError, PluginManager, ProviderKind, Result,
};

/// 提醒和列表都不能等到普通网络请求超时才可用。等待名额和嵌套调用也计入。
const DECISION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CompletionNotice {
    Original,
    Mute,
    Custom(String),
}

impl CompletionNotice {
    fn parse(value: Value) -> Result<Self> {
        let invalid = || PluginError::Invalid("通知插件返回了无效的显示方式".into());
        let Some(object) = value.as_object() else {
            return Err(invalid());
        };
        match object.len() {
            0 => Ok(Self::Original),
            1 if object.get("mute") == Some(&Value::Bool(true)) => Ok(Self::Mute),
            1 => {
                let body = object
                    .get("body")
                    .and_then(Value::as_str)
                    .filter(|text| valid_label(text))
                    .ok_or_else(invalid)?;
                Ok(Self::Custom(body.to_owned()))
            }
            _ => Err(invalid()),
        }
    }
}

// 区分两页允许的状态，重新序列化后再交付。此处没有任何 ID、命令、内容或地址字段。
#[derive(Serialize, Deserialize)]
#[serde(tag = "tab", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum TaskView {
    Agents { items: Vec<AgentCard> },
    Jobs { items: Vec<JobCard> },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentCard {
    status: AgentState,
    subtask: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AgentState {
    Planning,
    Executing,
    WaitingApproval,
    AwaitingParent,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobCard {
    status: JobState,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum JobState {
    Running,
    Completed,
    Failed,
    Killed,
    Interrupted,
}

#[derive(Debug, Serialize)]
pub(crate) struct TaskOrder {
    provider: String,
    order: Vec<usize>,
}

impl TaskOrder {
    fn parse(provider: String, value: Value, count: usize) -> Result<Self> {
        let invalid = || PluginError::Invalid("任务排序插件需要返回所有卡片的顺序".into());
        let Some(object) = value.as_object() else {
            return Err(invalid());
        };
        let order = match object.len() {
            0 => (0..count).collect(),
            1 => {
                let indices = object
                    .get("order")
                    .and_then(Value::as_array)
                    .filter(|items| items.len() == count)
                    .ok_or_else(invalid)?;
                let mut seen = vec![false; count];
                let mut order = Vec::with_capacity(count);
                for index in indices {
                    let i = index
                        .as_u64()
                        .and_then(|i| usize::try_from(i).ok())
                        .filter(|i| *i < count && !seen[*i])
                        .ok_or_else(invalid)?;
                    seen[i] = true;
                    order.push(i);
                }
                order
            }
            _ => return Err(invalid()),
        };
        Ok(Self { provider, order })
    }
}

impl PluginManager {
    /// None 只表示用户未选择插件。失效、撤权和无效结果均交由界面明确说明。
    async fn activity_decision<T>(
        &self,
        kind: ProviderKind,
        input: Value,
        before_guest: Option<BoxFuture<'_, Result<()>>>,
        decode: impl FnOnce(String, Value) -> Result<T>,
    ) -> Result<Option<T>> {
        tokio::time::timeout(DECISION_TIMEOUT, async {
            let binding = self.provider_binding(kind).await?;
            if binding.plugin_id.is_none() {
                return Ok(None);
            }
            let target = binding.target()?;
            let call = ExtensionCall::Provider(kind);
            let output = self
                .invoke_extension_checked(
                    &target,
                    call,
                    input,
                    ExtensionContext::default(),
                    before_guest,
                )
                .await?;
            let decision = decode(
                binding.name.unwrap_or_else(|| target.id.clone()),
                output.result,
            )?;
            self.verify_extension_target(&target, call).await?;
            Ok(Some(decision))
        })
        .await
        .map_err(|_| PluginError::Runtime("插件处理超时".into()))?
    }

    pub(crate) async fn completion_notice(
        &self,
        still_enabled: impl Future<Output = bool> + Send,
    ) -> Result<CompletionNotice> {
        let decision = self
            .activity_decision(
                ProviderKind::Notification,
                json!({ "event": "agentTaskDone" }),
                Some(Box::pin(async move {
                    // 等待后台名额期间用户可能已切回手机前台或关闭完成提醒。
                    still_enabled
                        .await
                        .then_some(())
                        .ok_or(PluginError::Cancelled)
                })),
                |_, value| CompletionNotice::parse(value),
            )
            .await?;
        Ok(decision.unwrap_or(CompletionNotice::Original))
    }

    pub(crate) async fn task_order(
        &self,
        view: TaskView,
        request_id: String,
    ) -> Result<Option<TaskOrder>> {
        let count = match &view {
            TaskView::Agents { items } => items.len(),
            TaskView::Jobs { items } => items.len(),
        };
        if count < 2 {
            return Ok(None);
        }
        let mut ticket = self.execution.start(request_id, None)?;
        let decision = ticket
            .wait(self.activity_decision(
                ProviderKind::TaskPolicy,
                json!(view),
                None,
                |provider, value| TaskOrder::parse(provider, value, count),
            ))
            .await?;
        ticket.before_commit()?;
        Ok(decision)
    }
}

#[cfg(test)]
mod tests;
