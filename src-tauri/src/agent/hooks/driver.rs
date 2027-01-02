//! 主循环把工具注册表投影成名字。插件只提议一步，宿主在独立确认后再照常派发。
use std::collections::HashSet;

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestedTool {
    pub name: String,
    pub arguments: serde_json::Map<String, Value>,
}

impl RequestedTool {
    pub(super) fn approval(&self) -> Value {
        // 与普通插件工具相同，保留数值原貌，避免 WebView 对大整数的舍入改变审批语义。
        json!({
            "name":self.name,
            "host":self.arguments.get("host").and_then(Value::as_str),
            "argumentsJson":format!("{:#}", Value::Object(self.arguments.clone())),
        })
    }
}

pub(super) fn check_role(role: &SubagentRole, names: &[&str]) -> Result<(), ()> {
    let mut unique = HashSet::new();
    if valid_label(&role.name)
        && valid_body(&role.instructions)
        && role
            .tools
            .iter()
            .all(|name| unique.insert(name) && names.contains(&name.as_str()))
    {
        Ok(())
    } else {
        Err(())
    }
}

impl WorkflowRound<'_> {
    /// 子任务只允许走专用的委派动作，不能借普通工具参数改派机器、选模型或续派。
    pub(super) fn driver_tools<'a>(&self, tools: &'a [ToolDefinition]) -> Vec<&'a str> {
        if !self.can_act() {
            return Vec::new();
        }
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .filter(|name| !matches!(*name, SUBTASK | "local_subagent") && valid_label(name))
            .collect()
    }

    pub(super) fn driver_input(
        &self,
        mode: &AgentMode,
        can_delegate: bool,
        names: &[&str],
    ) -> Value {
        let mut input = self.input(mode, can_delegate);
        input["event"] = json!(DRIVER);
        input["tools"] = json!(names);
        input["canCallTool"] = json!(!names.is_empty());
        input
    }

    pub(super) fn approved_call(
        &self,
        text: String,
        name: String,
        arguments: Value,
        result: Option<EngineResult>,
        approved_other_host: Option<String>,
    ) -> LlmMessage {
        let call = ToolCall {
            id: format!("call_{}", uuid::Uuid::new_v4().simple()),
            name,
            arguments,
        };
        if let Some(hooks) = self.hooks.active() {
            *hooks.workflow_call.lock() = Some(WorkflowCall {
                call: call.clone(),
                approved_other_host,
                result,
            });
        }
        let mut message = LlmMessage::assistant(text);
        message.tool_calls = Some(vec![call]);
        message
    }
}

impl PluginHooks {
    /// 只给用户确认的原始调用保留身份，不能把临时角色、意图确认转给另一个调用。
    pub(in crate::agent) fn is_workflow_call(&self, call: &ToolCall) -> bool {
        self.matches_call(&call.id, &call.name, &call.arguments)
    }

    fn matches_call(&self, id: &str, name: &str, params: &Value) -> bool {
        self.active().is_some_and(|hooks| {
            hooks
                .workflow_call
                .lock()
                .as_ref()
                .is_some_and(|request| request.matches(id, name, params))
        })
    }
}

/// role 不是模型能填写的新工具参数。只接纳本轮真正经过确认的角色。
pub(in crate::agent) fn approved_role(
    state: &AppState,
    parent_id: &str,
    call_id: Option<&str>,
    params: &Value,
) -> Result<Option<SubagentRole>, AppError> {
    let Some(role) = params.get("role") else {
        return Ok(None);
    };
    let approved = state
        .agent_tasks
        .read()
        .get(parent_id)
        .and_then(|task| task.extensions.as_ref())
        .is_some_and(|ext| call_id.is_some_and(|id| ext.hooks().matches_call(id, SUBTASK, params)));
    if !approved {
        return Err(AppError::Agent("临时子任务角色未获本次确认".into()));
    }
    serde_json::from_value(role.clone())
        .map(Some)
        .map_err(|_| AppError::Agent("临时子任务角色无效".into()))
}
