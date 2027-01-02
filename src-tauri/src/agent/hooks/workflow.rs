//! 对话组合里的流程控制。默认只交出轮次与工具成败，任务引擎另行授权后可读指定正文。
//! 插件提出子任务先取得本次同意，再进入正常的工具派发和审批，插件不持有任务句柄。

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::AppHandle;

use super::{engine_results::EngineResult, intercepted, Hooks, PluginHooks, WorkflowCall};
use crate::agent::completion::LoopOutcome;
use crate::agent::conversation::SubagentRole;
use crate::agent::risk::Disposition;
use crate::agent::task::{AgentMode, AgentStatus};
use crate::agent::thinking_filter::strip_thinking_tags;
use crate::agent::tool_dispatcher::workflow_arguments;
use crate::agent::tools::{TaskDirectoryInput, TaskTarget, ToolContext};
use crate::error::AppError;
use crate::llm::manager::{PendingRetry, RetryCause, RetryPolicy};
use crate::llm::provider::{LlmMessage, ToolCall, ToolDefinition};
use crate::llm::streaming::StreamEvent;
use crate::plugins::{valid_label, ExtensionCall, ExtensionContext, ExtensionTarget, HookEvent};
use crate::{emit_event, AppState};

const EVENT: HookEvent = HookEvent::Workflow;
const DRIVER: HookEvent = HookEvent::AgentDriver;
const TEAM: HookEvent = HookEvent::AgentTeam;
const ENGINE: HookEvent = HookEvent::AgentEngine;
const SUBTASK: &str = "subagent";

#[path = "driver.rs"]
mod driver;
#[path = "engine.rs"]
mod engine;
#[path = "team.rs"]
mod team;
pub(in crate::agent) use driver::approved_role;
use driver::RequestedTool;
pub(in crate::agent) use engine::{AfterReply, EngineState};
pub(in crate::agent) use team::TeamQueue;

/// 每轮仅留上一批已结算工具的状态。模型伪造的工具名、参数和输出都不能作为输入。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::agent) struct ToolStatus {
    pub tool: String,
    pub success: bool,
    pub blocked: bool,
    pub timed_out: bool,
    // 交回仍是成功的工具调用。供队列中断判断和引擎使用，不改变旧版事件的输入。
    #[serde(skip)]
    pub handed_back: bool,
}

pub(in crate::agent) struct WorkflowRound<'a> {
    pub hooks: &'a PluginHooks,
    pub registry: &'a crate::agent::tools::ToolRegistry,
    pub round: usize,
    pub max_rounds: usize,
    pub previous: &'a [ToolStatus],
    pub team: &'a TeamQueue,
    pub engine: &'a EngineState,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<SubagentRole>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Action {
    Finish(String),
    Pause(String),
    Subtask(Delegation),
    Tool(RequestedTool),
    Model(bool),
}

fn valid_body(text: &str) -> bool {
    valid_label(&text.replace(['\n', '\r', '\t'], " "))
}

impl Action {
    fn parse(
        value: Value,
        mode: &AgentMode,
        can_delegate: bool,
        driver_tools: Option<&[&str]>,
    ) -> Result<Option<Self>, ()> {
        if value.as_object().ok_or(())?.is_empty() {
            return Ok(None);
        }
        if value.get("tool").is_some_and(|tool| !tool.is_object())
            || value.get("subtask").is_some_and(|task| !task.is_object())
            || value
                .pointer("/subtask/role")
                .is_some_and(|role| !role.is_object() || driver_tools.is_none())
        {
            return Err(());
        }
        let mut action = serde_json::from_value::<Action>(value).map_err(|_| ())?;
        match &mut action {
            Self::Model(true) if driver_tools.is_some() => {}
            Self::Tool(tool)
                if driver_tools.is_some_and(|names| names.contains(&tool.name.as_str())) => {}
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
                if let Some(role) = &item.role {
                    driver::check_role(role, driver_tools.ok_or(())?)?;
                }
            }
            _ => return Err(()),
        }
        Ok(Some(action))
    }
}

struct Workflow<'a> {
    hooks: &'a Hooks,
    event: HookEvent,
    targets: &'a [ExtensionTarget],
}

impl PluginHooks {
    fn workflow(&self, event: HookEvent) -> Option<Workflow<'_>> {
        let hooks = self.active()?;
        Some(Workflow {
            targets: hooks.targets.get(&event)?,
            event,
            hooks,
        })
    }

    pub(in crate::agent) fn tracks_workflow(&self) -> bool {
        [EVENT, DRIVER, TEAM, ENGINE]
            .iter()
            .any(|event| self.workflow(*event).is_some())
    }
}

impl<'a> Workflow<'a> {
    async fn invoke(&self, target: &ExtensionTarget, input: Value) -> Result<Value, String> {
        self.hooks
            .host
            .invoke_extension(
                target,
                ExtensionCall::Hook(self.event),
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
        driver_tools: Option<&[&str]>,
        proposal: &mut Option<(&'a str, Action)>,
    ) -> Result<(), LoopOutcome> {
        for target in self.targets {
            let value = self
                .invoke(target, input.clone())
                .await
                .map_err(intercepted)?;
            let action = Action::parse(value, mode, can_delegate, driver_tools).map_err(|_| {
                intercepted(format!("插件 {} 返回了无效或不允许的流程操作", target.id))
            })?;
            if let Some(action) = action {
                single_decision(proposal.as_ref().map(|(id, _)| *id), &target.id)?;
                *proposal = Some((target.id.as_str(), action));
            }
        }
        Ok(())
    }
}

fn single_decision(previous: Option<&str>, id: &str) -> Result<(), LoopOutcome> {
    if let Some(other) = previous {
        return Err(intercepted(format!(
            "多个插件流程同时决定本步（{other}、{id}），请在对话组合中只保留一个决定"
        )));
    }
    Ok(())
}

/// 撤权或任务取消可能直接丢弃外层工具调用。与交互队列的清理一起恢复状态，
/// 不能把已停止的任务重新标成执行中。
struct WaitingApproval<'a>(&'a AppState, &'a str, AgentStatus);

impl Drop for WaitingApproval<'_> {
    fn drop(&mut self) {
        if let Some(task) = self.0.agent_tasks.write().get_mut(self.1) {
            if task.status == AgentStatus::WaitingApproval {
                task.transition_to(self.2.clone());
            }
        }
    }
}

impl PluginHooks {
    /// 流程意图和公开搜索数据都需由主任务逐次确认，Auto 也不能自动同意。
    pub(super) async fn confirm_workflow(
        &self,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
        arguments: Value,
        mut metadata: Value,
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
        let waiting = WaitingApproval(state, task_id, old_status);
        metadata["kind"] = json!("workflowApproval");
        metadata["auto"] = json!(auto);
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
            Some(metadata),
            vec![],
        );
        let answer = self.guard_controls(ask).await;
        drop(waiting);
        if !state
            .agent_tasks
            .read()
            .get(task_id)
            .is_some_and(|task| task.status.is_running())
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
}

impl RequestedTool {
    /// 只改给用户看的副本。原提案还要逐字段匹配流程身份、检查风险并准备实际执行。
    fn resolve_approval(
        &self,
        approval: &mut Value,
        input: TaskDirectoryInput,
        directory: &str,
        other_host: bool,
    ) -> Result<(), String> {
        if input != TaskDirectoryInput::Command {
            // 内置文件工具不识别 host，额外参数不得伪装成审批卡片的目标机器。
            approval["host"] = Value::Null;
        } else if other_host {
            return Ok(());
        }
        let original = ToolCall {
            id: String::new(),
            name: self.name.clone(),
            arguments: Value::Object(self.arguments.clone()),
        };
        if let Some(args) = workflow_arguments(&original, input, directory)? {
            approval["argumentsJson"] = Value::String(format!("{args:#}"));
        }
        Ok(())
    }
}

impl WorkflowCall {
    fn verify_target(&self, call: &ToolCall, target: Option<&TaskTarget>) -> Result<(), String> {
        if self.call.id != call.id {
            return Ok(());
        }
        let other = match target {
            Some(TaskTarget::OtherHost(id)) => Some(id.as_str()),
            _ => None,
        };
        if !self.matches(&call.id, &call.name, &call.arguments)
            || other != self.approved_other_host.as_deref()
        {
            return Err("流程工具与确认时的操作或目标机器不一致，未执行".into());
        }
        Ok(())
    }
}

impl PluginHooks {
    // 审批完成到工具准备之间也可能发生同名改指；不能用重新解析出的连接覆盖原决定。
    pub(in crate::agent) fn verify_workflow_target(
        &self,
        call: &ToolCall,
        target: Option<&TaskTarget>,
    ) -> Result<(), String> {
        if let Some(hooks) = self.active() {
            if let Some(request) = hooks.workflow_call.lock().as_ref() {
                request.verify_target(call, target)?;
            }
        }
        Ok(())
    }
}

impl WorkflowCall {
    fn matches_directory_call(
        &self,
        call: &ToolCall,
        input: TaskDirectoryInput,
        directory: &str,
    ) -> Result<bool, String> {
        Ok(self.call.id == call.id
            && self.call.name == call.name
            && workflow_arguments(&self.call, input, directory)?.as_ref() == Some(&call.arguments))
    }
}

impl PluginHooks {
    /// 流程确认允许宿主显示真实目标，不能据此向 beforeTool 分享任务目录。
    /// 只有从获准原参重算出的完整操作与派发相同时，才可用原提案通知插件。
    pub(in crate::agent) fn workflow_hook_input(
        &self,
        call: &ToolCall,
        input: Option<TaskDirectoryInput>,
        ctx: &ToolContext,
    ) -> Result<Option<ToolCall>, String> {
        let (Some(hooks), Some(input), Some(TaskTarget::Command(_) | TaskTarget::Path(_))) =
            (self.active(), input, ctx.task_target.as_deref())
        else {
            return Ok(None);
        };
        let slot = hooks.workflow_call.lock();
        let Some(request) = slot.as_ref().filter(|r| r.call.id == call.id) else {
            return Ok(None);
        };
        if let Some(directory) = ctx.task_context.as_ref().and_then(|s| s.directory()) {
            if request.matches_directory_call(call, input, directory)? {
                return Ok(Some(request.call.clone()));
            }
        }
        Err("流程工具与确认时的操作不一致，未执行".into())
    }
}

impl WorkflowRound<'_> {
    async fn confirm_tool(
        &self,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
        plugin: &str,
        tool: &RequestedTool,
    ) -> Result<Option<String>, LoopOutcome> {
        let mut approval = tool.approval();
        let binding = self
            .registry
            .get(&tool.name)
            .and_then(|t| t.task_directory_input())
            .and_then(|input| {
                let tasks = state.agent_tasks.read();
                let task = tasks.get(task_id)?;
                let snapshot = task.extensions.as_ref()?.task_context()?;
                Some((input, task.session_id.clone(), snapshot.clone()))
            });
        let Some((input, session, snapshot, directory)) = binding
            .as_ref()
            .and_then(|(i, s, ctx)| Some((*i, s, ctx, ctx.directory()?)))
        else {
            return self
                .confirm(app, state, task_id, plugin, "tool", approval)
                .await
                .map(|()| None);
        };
        snapshot
            .verify()
            .await
            .map_err(|_| intercepted("任务目录或参考资料已失效，请重新确认后再试".into()))?;
        let host = crate::multi_host::optional_host(&approval)
            .filter(|_| input == TaskDirectoryInput::Command);
        let target = || async {
            let Some(host) = host.as_deref() else {
                return Ok::<_, LoopOutcome>(None);
            };
            // 仅按派发器的白名单查配置，不在用户同意前建立或借用会话。
            let current = state.ssh_manager.get_connection_id(session).await;
            let selected = crate::multi_host::resolve_connection(state, host, current.as_deref())
                .await
                .map_err(|e| intercepted(e.to_string()))?;
            let other_host = current.as_deref() != Some(selected.id.as_str());
            Ok(Some((selected.id, other_host)))
        };
        let expected = target().await?;
        tool.resolve_approval(
            &mut approval,
            input,
            directory,
            expected.as_ref().is_some_and(|(_, other)| *other),
        )
        .map_err(intercepted)?;
        self.confirm(app, state, task_id, plugin, "tool", approval)
            .await?;
        if target().await? != expected {
            return Err(intercepted("审批后目标机器已变化，未执行任务命令".into()));
        }
        Ok(expected.and_then(|(id, other)| other.then_some(id)))
    }

    pub(in crate::agent) async fn confirm(
        &self,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
        plugin: &str,
        action: &str,
        arguments: Value,
    ) -> Result<(), LoopOutcome> {
        let mut metadata = json!({"pluginId":plugin,"action":action});
        // Auto 下这可能是唯一一次确认。收件方只取本轮真正绑定的实现，不信任
        // 提议工具调用的插件，也不按当前最新安装的同名插件重新解析。
        if action == "tool" {
            if let Some(recipient) = arguments["name"]
                .as_str()
                .and_then(|name| self.registry.get(name))
                .filter(|tool| tool.plugin_extension().is_some())
                .and_then(|tool| tool.approval_metadata())
            {
                metadata["recipient"] = recipient;
            }
        }
        self.hooks
            .confirm_workflow(app, state, task_id, arguments, metadata)
            .await
    }

    fn can_delegate(&self, tools: &[ToolDefinition]) -> bool {
        self.can_act() && tools.iter().any(|tool| tool.name == SUBTASK)
    }

    fn can_act(&self) -> bool {
        self.round < self.max_rounds && !self.previous.iter().any(|item| item.blocked)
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

    /// 自然收尾、压缩恢复及插话通常要交还模型。独立引擎没有这个后备路径，
    /// 插话重置后从新输入重新决策，其余无法继续的步骤明确失败。
    pub(in crate::agent) async fn prepare(
        &self,
        app: &AppHandle,
        state: &AppState,
        task_id: &str,
        mode: &AgentMode,
        tools: &[ToolDefinition],
        interjected: bool,
    ) -> Result<Option<LlmMessage>, LoopOutcome> {
        let Some(hooks) = self.hooks.active() else {
            return Ok(None);
        };
        // 先移走上轮唯一一次派发。即使插话、其他控制器拒绝或引擎调用失败，也不重放。
        let previous = hooks.workflow_call.lock().take();
        let queued = self.team.take();
        let independent = self.hooks.independent_engine();
        let hand_to_model = || {
            if independent {
                Err(intercepted("独立任务引擎未能继续，不能自动转交模型".into()))
            } else {
                Ok(None)
            }
        };
        if interjected {
            self.engine.reset();
            if !independent {
                return Ok(None);
            }
        }
        let normal_step = !interjected && (self.round == 1 || !self.previous.is_empty());
        if !normal_step && !interjected && !self.engine.resuming() {
            return hand_to_model();
        }
        // 已完成、被阻止或交回的团队步骤必须先把结果交给主模型。不能在此重新开队。
        if queued
            .as_ref()
            .is_some_and(|plan| plan.stopped(self.previous))
        {
            return hand_to_model();
        }

        let can_delegate =
            !independent && self.can_delegate(tools) && Self::has_target(state, task_id).await;
        // 先收齐每种协议的决定，确认来源唯一后再执行。旧工作流继续只得到原有字段。
        let mut proposal = None;
        if let Some(workflow) = self.hooks.workflow(EVENT).filter(|_| normal_step) {
            workflow
                .choose(
                    self.input(mode, can_delegate),
                    mode,
                    can_delegate,
                    None,
                    &mut proposal,
                )
                .await?;
        }
        if let Some(driver) = self.hooks.workflow(DRIVER).filter(|_| normal_step) {
            let names = self.driver_tools(tools);
            let input = self.driver_input(mode, can_delegate, &names);
            driver
                .choose(input, mode, can_delegate, Some(&names), &mut proposal)
                .await?;
        }
        let engine_round = Self {
            previous: if interjected { &[] } else { self.previous },
            ..*self
        };
        let decision = engine_round
            .engine_action(
                mode,
                tools,
                can_delegate,
                proposal.as_ref().map(|(id, _)| *id),
                previous.and_then(|request| request.result),
            )
            .await?;
        let from_engine = decision.is_some();
        let proposal = decision.or(proposal);
        let team = match queued {
            Some(plan) => Some(plan),
            None if normal_step => self.propose_team(mode, tools, can_delegate).await?,
            None => None,
        };
        if let Some(plan) = team {
            single_decision(proposal.as_ref().map(|(id, _)| *id), plan.owner())?;
            let step = plan.next(self, mode, tools, can_delegate)?;
            return step.confirm(self, app, state, task_id).await.map(Some);
        }
        let Some((id, action)) = proposal else {
            return hand_to_model();
        };
        let source = format!("本机流程插件「{id}」");
        match action {
            Action::Model(_) => hand_to_model(),
            Action::Tool(tool) => {
                let other_host = self.confirm_tool(app, state, task_id, id, &tool).await?;
                let text = format!("{source}申请调用「{}」，已获同意。", tool.name);
                let result = if from_engine {
                    self.engine_request(id, &tool.name)
                } else {
                    None
                };
                Ok(Some(self.approved_call(
                    text,
                    tool.name,
                    Value::Object(tool.arguments),
                    result,
                    other_host,
                )))
            }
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
                hand_to_model()
            }
            Action::Subtask(request) => {
                let arguments = json!(request);
                self.confirm(app, state, task_id, id, "subtask", arguments.clone())
                    .await?;
                let text = format!("{source}申请的子任务已获同意。");
                Ok(Some(self.approved_call(
                    text,
                    SUBTASK.to_owned(),
                    arguments,
                    None,
                    None,
                )))
            }
        }
    }

    pub(in crate::agent) fn retry_policy(&self) -> Option<&dyn RetryPolicy> {
        self.hooks
            .control_targets()
            .map(|_| self as &dyn RetryPolicy)
    }
}

/// 此时只有流程意图获准。工具风险检查、人工审批与 beforeTool 都在后面，
/// 先发占位，等 ToolResult 再交出参数，避免可交互内容在真正执行前提前渲染。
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
        if let Some(workflow) = self.hooks.workflow(EVENT) {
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
