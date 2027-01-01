//! 对话组合里的流程控制。只交出轮次与工具成败，绝不交出参数、原文或内部错误。
//! 插件提出子任务先取得本次同意，再进入正常的工具派发和审批，插件不持有任务句柄。

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::AppHandle;

use super::{intercepted, Hooks, PluginHooks};
use crate::agent::completion::LoopOutcome;
use crate::agent::risk::Disposition;
use crate::agent::task::{AgentMode, AgentStatus};
use crate::agent::thinking_filter::strip_thinking_tags;
use crate::error::AppError;
use crate::llm::manager::{PendingRetry, RetryCause, RetryPolicy};
use crate::llm::provider::{LlmMessage, ToolCall, ToolDefinition};
use crate::llm::streaming::StreamEvent;
use crate::plugins::{valid_label, ExtensionCall, ExtensionContext, ExtensionTarget, HookEvent};
use crate::{emit_event, AppState};

const EVENT: HookEvent = HookEvent::Workflow;
const SUBTASK: &str = "subagent";

/// 每轮仅留上一批已结算工具的状态。模型伪造的工具名、参数和输出都不能作为输入。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::agent) struct ToolStatus {
    pub tool: String,
    pub success: bool,
    pub blocked: bool,
    pub timed_out: bool,
}

pub(in crate::agent) struct WorkflowRound<'a> {
    pub hooks: &'a PluginHooks,
    pub round: usize,
    pub max_rounds: usize,
    pub previous: &'a [ToolStatus],
}

#[derive(Deserialize, Serialize, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
enum SubMode {
    #[default]
    Plan,
    Agent,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Delegation {
    description: String,
    prompt: String,
    #[serde(default)]
    mode: SubMode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Action {
    Finish(String),
    Pause(String),
    Subtask(Delegation),
}

fn valid_body(text: &str) -> bool {
    valid_label(&text.replace(['\n', '\r', '\t'], " "))
}

impl Action {
    fn parse(value: Value, mode: &AgentMode, can_delegate: bool) -> Result<Option<Self>, ()> {
        if value.as_object().ok_or(())?.is_empty() {
            return Ok(None);
        }
        let mut action = serde_json::from_value::<Action>(value).map_err(|_| ())?;
        match &mut action {
            Self::Finish(text) => {
                *text = strip_thinking_tags(text);
                if !valid_body(text) {
                    return Err(());
                }
            }
            Self::Pause(reason) if valid_body(reason) => {}
            Self::Subtask(item)
                if can_delegate
                    && (*mode != AgentMode::Plan || item.mode == SubMode::Plan)
                    && valid_label(&item.description)
                    && valid_body(&item.prompt) =>
            {
                item.prompt = item.prompt.trim().to_string();
                item.description = item.description.trim().to_string();
            }
            _ => return Err(()),
        }
        Ok(Some(action))
    }
}

struct Workflow<'a> {
    hooks: &'a Hooks,
    targets: &'a [ExtensionTarget],
}

impl PluginHooks {
    fn workflow(&self) -> Option<Workflow<'_>> {
        let hooks = self.active()?;
        Some(Workflow {
            targets: hooks.targets.get(&EVENT)?,
            hooks,
        })
    }

    pub(in crate::agent) fn tracks_workflow(&self) -> bool {
        self.workflow().is_some()
    }
}

impl Workflow<'_> {
    async fn invoke(&self, target: &ExtensionTarget, input: Value) -> Result<Value, String> {
        self.hooks
            .host
            .invoke_extension(
                target,
                ExtensionCall::Hook(EVENT),
                input,
                ExtensionContext::default(),
            )
            .await
            .map(|output| output.result)
            .map_err(|_| format!("插件 {} 未能完成任务流程检查，请核对对话组合", target.id))
    }

    async fn choose(
        &self,
        input: Value,
        mode: &AgentMode,
        can_delegate: bool,
    ) -> Result<Option<(&str, Action)>, LoopOutcome> {
        let mut proposal = None;
        for target in self.targets {
            let value = self
                .invoke(target, input.clone())
                .await
                .map_err(intercepted)?;
            let action = Action::parse(value, mode, can_delegate).map_err(|_| {
                intercepted(format!("插件 {} 返回了无效或不允许的流程操作", target.id))
            })?;
            if let Some(action) = action {
                if proposal.is_some() {
                    return Err(intercepted(
                        "多个插件同时要求改变任务流程，请在对话组合中只保留一个控制本步的插件"
                            .into(),
                    ));
                }
                proposal = Some((target.id.as_str(), action));
            }
        }
        Ok(proposal)
    }
}

impl WorkflowRound<'_> {
    /// 恢复与插件发起的子任务都是独立的意图确认。即使处于 Auto，也不能让插件
    /// 未经用户同意直接开出新的付费请求。撤权会丢弃等待中的审批并从队列移除。
    async fn confirm(
        &self,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
        plugin: &str,
        action: &str,
        arguments: Value,
    ) -> Result<(), LoopOutcome> {
        let (session, conversation, old_status, auto) = {
            let mut tasks = state.agent_tasks.write();
            let Some(task) = tasks
                .get_mut(task_id)
                .filter(|task| task.status.is_running() && task.parent_task_id.is_none())
            else {
                return Err(LoopOutcome::Cancelled);
            };
            let old = task.status.clone();
            task.transition_to(AgentStatus::WaitingApproval);
            (
                task.session_id.clone(),
                task.conversation_id.clone(),
                old,
                task.mode == AgentMode::Auto,
            )
        };
        let ask = state.agent_interaction.request_approval(
            app,
            task_id.to_owned(),
            session,
            conversation,
            uuid::Uuid::new_v4().to_string(),
            "plugin__workflow",
            arguments,
            Disposition::Approval,
            None,
            Some(json!({"kind":"workflowApproval","pluginId":plugin,"action":action,"auto":auto})),
            vec![],
        );
        let answer = self.hooks.guard_controls(ask).await;
        if !state
            .agent_tasks
            .write()
            .get_mut(task_id)
            .is_some_and(|task| task.status.is_running() && task.transition_to(old_status))
        {
            return Err(LoopOutcome::Cancelled);
        }
        let answer = answer
            .map_err(|_| intercepted("等待确认时插件授权已变化，请核对对话组合后重试".into()))?;
        if !answer.approved {
            return Err(LoopOutcome::Cancelled);
        }
        Ok(())
    }

    fn can_delegate(&self, tools: &[ToolDefinition]) -> bool {
        self.round < self.max_rounds
            && !self.previous.iter().any(|item| item.blocked)
            && tools.iter().any(|tool| tool.name == SUBTASK)
    }

    /// 子对话需要归属实际连接。临时会话即使注册了工具，也不能在目标缺失时
    /// 让用户先批准再失败。派发时仍由 subagent 检查当时的连接和任务状态。
    async fn has_target(state: &AppState, task_id: &str) -> bool {
        let session = state
            .agent_tasks
            .read()
            .get(task_id)
            .filter(|task| task.parent_task_id.is_none() && task.status.is_running())
            .map(|task| task.session_id.clone());
        let Some(session) = session else {
            return false;
        };
        state
            .ssh_manager
            .get_connection_id(&session)
            .await
            .is_some()
    }

    fn input(&self, mode: &AgentMode, can_delegate: bool) -> Value {
        json!({
            "event": EVENT,
            "phase": "round",
            "mode": mode,
            "round": self.round,
            "maxRounds": self.max_rounds,
            "canDelegate": can_delegate,
            "previousTools": self.previous,
        })
    }

    /// 自然收尾守卫要求继续、压缩恢复、模型截断及用户插话时，下一次请求应由
    /// 模型处理。只有首轮和完整工具轮之后才允许插件提出新动作。
    pub(in crate::agent) async fn prepare(
        &self,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
        mode: &AgentMode,
        tools: &[ToolDefinition],
        interjected: bool,
    ) -> Result<Option<LlmMessage>, LoopOutcome> {
        let Some(workflow) = self.hooks.workflow() else {
            return Ok(None);
        };
        if interjected || (self.round > 1 && self.previous.is_empty()) {
            return Ok(None);
        }

        let can_delegate = self.can_delegate(tools) && Self::has_target(state, task_id).await;
        let Some((id, action)) = workflow
            .choose(self.input(mode, can_delegate), mode, can_delegate)
            .await?
        else {
            return Ok(None);
        };
        let source = format!("本机流程插件「{id}」");
        match action {
            Action::Finish(text) => Ok(Some(LlmMessage::assistant(format!(
                "{source}给出的结论\n\n{text}"
            )))),
            Action::Pause(reason) => {
                self.confirm(
                    app,
                    state,
                    task_id,
                    id,
                    "resume",
                    json!({ "reason":reason }),
                )
                .await?;
                Ok(None)
            }
            Action::Subtask(request) => {
                let arguments = json!(request);
                self.confirm(app, state, task_id, id, "subtask", arguments.clone())
                    .await?;
                let mut message = LlmMessage::assistant(format!("{source}申请的子任务已获同意。"));
                message.tool_calls = Some(vec![ToolCall {
                    id: format!("call_{}", uuid::Uuid::new_v4().simple()),
                    name: SUBTASK.to_owned(),
                    arguments,
                }]);
                Ok(Some(message))
            }
        }
    }

    pub(in crate::agent) fn retry_policy(&self) -> Option<&dyn RetryPolicy> {
        self.hooks
            .control_targets()
            .map(|_| self as &dyn RetryPolicy)
    }
}

/// 仅在已核准、修订复核通过之后发布。其余步骤继续用普通消息、工具和收尾路径。
pub(in crate::agent) fn emit_reply(app: &AppHandle, event_name: &str, reply: &LlmMessage) {
    let send = |event| emit_event(app, event_name, event);
    send(StreamEvent::TextDelta {
        text: reply.content.clone(),
    });
    for call in reply.tool_calls.iter().flatten() {
        send(StreamEvent::ToolCallStart {
            id: call.id.clone(),
            name: call.name.clone(),
        });
        send(StreamEvent::ToolCallDelta {
            id: call.id.clone(),
            arguments_delta: call.arguments.to_string(),
        });
    }
}

fn retry_input(pending: PendingRetry, round: usize) -> Value {
    let cause = match pending.cause {
        RetryCause::Empty => "empty",
        RetryCause::Request => "request",
        RetryCause::Stream => "stream",
    };
    json!({
        "event": EVENT, "phase":"retry", "round":round, "cause":cause,
        "attempt":pending.attempt, "maxRetries":pending.max_retries,
        "delayMs":pending.delay.as_millis(),
    })
}

fn retry_delay(value: Value) -> Result<Duration, AppError> {
    let invalid = || AppError::Agent("任务流程插件的重试指令无效，已停止请求".into());
    let map = value.as_object().ok_or_else(invalid)?;
    match map.len() {
        0 => Ok(Duration::ZERO),
        1 if map.get("retry") == Some(&Value::Bool(false)) => {
            Err(AppError::Agent("任务流程插件已停止本轮模型重试".into()))
        }
        1 => {
            let millis = map
                .get("retryAfterMs")
                .and_then(Value::as_u64)
                .and_then(|ms| u32::try_from(ms).ok())
                .ok_or_else(invalid)?;
            Ok(Duration::from_millis(u64::from(millis)))
        }
        _ => Err(invalid()),
    }
}

#[async_trait::async_trait]
impl RetryPolicy for WorkflowRound<'_> {
    async fn delay(&self, retry: PendingRetry) -> Result<Duration, AppError> {
        let mut delay = retry.delay;
        if let Some(workflow) = self.hooks.workflow() {
            let input = retry_input(retry, self.round);
            for target in workflow.targets {
                let value = workflow
                    .invoke(target, input.clone())
                    .await
                    .map_err(|_| AppError::Agent("任务流程插件未能确认重试，已停止请求".into()))?;
                delay = delay.max(retry_delay(value)?);
            }
        }
        Ok(delay)
    }

    async fn recheck(&self) -> Result<(), AppError> {
        self.hooks
            .verify_controls()
            .await
            .map_err(|_| AppError::Agent("等待重试时插件授权已变化，请核对对话组合".into()))
    }
}

#[cfg(test)]
#[path = "workflow_tests.rs"]
mod tests;
