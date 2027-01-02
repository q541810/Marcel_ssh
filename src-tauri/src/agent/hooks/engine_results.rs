//! 引擎每步最多提议一个工具。回传资格附在已确认的那次派发上，不扫描历史，
//! 也不根据模型可伪造的工具名、调用 ID 或正文重新找回结果。
use super::tool::execution::projection;
use super::workflow::WorkflowRound;
use super::*;
use crate::agent::tools::{plugin::plugin_tool_name, AgentTool};

#[derive(PartialEq)]
enum Stage {
    Requested,
    Approved,
    Confirmed,
}

pub(super) struct EngineResult {
    round: usize,
    tool: Arc<dyn AgentTool>,
    text: String,
    stage: Stage,
}

impl WorkflowRound<'_> {
    pub(super) fn engine_request(&self, owner: &str, name: &str) -> Option<EngineResult> {
        let hooks = self.hooks.active()?;
        let access = hooks.engine_access.as_ref()?;
        if access.target.id != owner || access.tools.is_empty() {
            return None;
        }
        let tool = self.registry.get(name)?;
        if tool.command_host().is_some() {
            return None;
        }
        let alias = match tool.plugin_extension() {
            Some((source, ExtensionCall::Tool(id)))
                if tool.shared_tool_host().is_some()
                    && hooks.host.permits_hook(source, HookEvent::AgentEngine)
                    && name == plugin_tool_name(&source.id, id) =>
            {
                Some(format!("plugin:{}:{id}", source.id))
            }
            // 提供方接管的同名工具以及需要再次确认才能分享的文件搜索不在此列。
            None if matches!(name, "job_list" | "web_search" | "http_get")
                && tool
                    .query_binding()
                    .is_none_or(|(_, b)| b.plugin_id.is_none()) =>
            {
                None
            }
            _ => return None,
        };
        access
            .tools
            .iter()
            .any(|key| key == name || Some(key) == alias.as_ref())
            .then_some(EngineResult {
                round: self.round,
                tool,
                text: String::new(),
                stage: Stage::Requested,
            })
    }
}

impl Hooks {
    pub(super) fn expects_engine_result(&self, name: &str) -> bool {
        self.engine_access
            .as_ref()
            .is_some_and(|a| !a.tools.is_empty())
            && self.workflow_call.lock().as_ref().is_some_and(|request| {
                request.call.name == name
                    && request
                        .result
                        .as_ref()
                        .is_some_and(|r| r.stage == Stage::Approved)
            })
    }
}

impl PluginHooks {
    /// 在最终派发边界核对完整调用，避免同名工具的其它请求取得这次回传资格。
    pub(super) fn approve_engine_dispatch(&self, call: &ToolCall) {
        let Some(hooks) = self.active().filter(|h| h.engine_access.is_some()) else {
            return;
        };
        let mut slot = hooks.workflow_call.lock();
        if let Some(result) = slot
            .as_mut()
            .filter(|request| request.matches(&call.id, &call.name, &call.arguments))
            .and_then(|request| request.result.as_mut())
            .filter(|r| r.stage == Stage::Requested)
        {
            result.stage = Stage::Approved;
        }
    }

    /// 加工和补充说明均通过组合复核后，只从本次派发的宿主原始字段构造公开投影。
    pub(in crate::agent) fn remember_engine_result(
        &self,
        call: &ToolCall,
        tool: &dyn AgentTool,
        metadata: &Value,
    ) {
        let Some(hooks) = self.active().filter(|h| h.engine_access.is_some()) else {
            return;
        };
        let mut slot = hooks.workflow_call.lock();
        let Some(result) = slot
            .as_mut()
            .filter(|request| request.matches(&call.id, &call.name, &call.arguments))
            .and_then(|request| request.result.as_mut())
            .filter(|r| r.stage == Stage::Approved && std::ptr::addr_eq(r.tool.as_ref(), tool))
        else {
            return;
        };
        if let Some(text) = projection(tool.name(), metadata, tool.plugin_extension().is_some()) {
            result.text = text;
            result.stage = Stage::Confirmed;
        }
    }
}

impl EngineResult {
    pub(super) fn matches(&self, round: &WorkflowRound<'_>) -> bool {
        let [status] = round.previous else {
            return false;
        };
        self.stage == Stage::Confirmed
            && self.round + 1 == round.round
            && status.success
            && !status.blocked
            && !status.timed_out
            && !status.handed_back
            && status.tool == self.tool.name()
            && round.hooks.allows_tool(&status.tool)
            && round
                .registry
                .get(&status.tool)
                .is_some_and(|tool| Arc::ptr_eq(&self.tool, &tool))
    }

    pub(super) fn contents(&self) -> (&str, &str) {
        (self.tool.name(), &self.text)
    }

    /// shareOutput 与 output.share 由原工具快照同时核验，换包或改授权必换修订。
    /// 原修订须覆盖接收方的排队及执行；进入脚本前再查一次，防止跨进程撤权。
    pub(super) async fn invoke(
        &self,
        hooks: &PluginHooks,
        target: &ExtensionTarget,
        input: Value,
    ) -> Result<Value, String> {
        let changed = || {
            format!(
                "插件 {} 的任务引擎或来源工具已失效，请检查组合与共享授权",
                target.id
            )
        };
        let (host, _) = hooks.control_targets().ok_or_else(changed)?;
        // 排队期间其他进程的撤权不会触发本地票据。交付前复核整组，再核对实际来源。
        let source = self.tool.plugin_extension();
        let binding = self.tool.query_binding();
        let verify = async {
            hooks
                .verify_controls()
                .await
                .map_err(|_| crate::plugins::PluginError::Conflict)?;
            if let Some((target, call)) = source {
                host.verify_extension_target(target, call).await?;
            } else if let Some((manager, selection)) = binding {
                manager
                    .while_builtin(selection, std::future::ready(()))
                    .await?;
            }
            Ok(())
        };
        let invoke = Box::pin(host.invoke_extension_checked(
            target,
            ExtensionCall::Hook(HookEvent::AgentEngine),
            input,
            ExtensionContext::default(),
            Some(Box::pin(verify)),
        ));
        let output = match source {
            Some((target, ExtensionCall::Tool(id))) => host
                .while_tool(target, id, invoke)
                .await
                .map_err(|_| changed())?,
            Some(_) => return Err(changed()),
            None => match binding {
                Some((manager, selection)) => manager
                    .while_builtin(selection, invoke)
                    .await
                    .map_err(|_| changed())?,
                None => invoke.await,
            },
        };
        output.map(|output| output.result).map_err(|_| changed())
    }
}
