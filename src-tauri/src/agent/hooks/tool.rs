//! 工具改写只产生候选调用。审批、执行以及结果归属由原调度器负责。
//! toolResult 只能看到执行状态。另行授权的 toolOutput 只处理指定工具生成的公开投影。

#[path = "tool_chain.rs"]
pub(super) mod chain;
#[path = "tool_execution.rs"]
pub(in crate::agent) mod execution;

use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    private_field, strip_thinking_tags, visible::shareable, ExtensionCall, ExtensionContext,
    ExtensionTarget, HookEvent, Hooks, PluginHooks, ToolCall,
};
use crate::agent::risk::Disposition;
use crate::agent::task::AgentMode;
use crate::agent::tools::{AgentTool, ToolContext, ToolRegistry};
use crate::config::settings::AgentModeSettings;
use crate::plugins::valid_label;
use crate::AppState;

/// 宿主保留模型原始调用，在真正执行时复核原操作仍未被拒绝。
pub(in crate::agent) struct ToolChange {
    pub original: ToolCall,
    pub reason: String,
}

/// 审批、预取和历史都以调用 ID 配对。不能用重复或缺失的 ID 代替另一个授权。
pub(in crate::agent) fn unambiguous_calls(calls: &[ToolCall]) -> bool {
    let mut ids = std::collections::HashSet::with_capacity(calls.len());
    calls
        .iter()
        .all(|call| !call.id.trim().is_empty() && ids.insert(call.id.as_str()))
}

fn is_subtask(name: &str) -> bool {
    matches!(name, "subagent" | "local_subagent")
}

/// 续派由旧记录决定目标及模式，指定模型也有独立的候选解析流程。
/// 两端审批只展示新任务的指令、描述和模式，因此前后均须能完全按这些字段还原。
fn new_subtask(arguments: &Value) -> bool {
    arguments.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|key| matches!(key.as_str(), "prompt" | "description" | "mode"))
            && fields
                .get("prompt")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            && fields.get("description").is_none_or(Value::is_string)
            && fields
                .get("mode")
                .is_none_or(|v| matches!(v.as_str(), Some("plan" | "agent")))
    })
}

#[derive(PartialEq, Eq)]
pub(in crate::agent) struct ChildApproval {
    model_id: String,
    channel_id: String,
    pub reason: String,
}

impl ToolChange {
    /// 和派发入口一致，未指定模型的新任务继承父任务模型。只查展示信息，
    /// 不调用会补读密钥的模型解析器，等人审结束再检查绑定是否仍相同。
    pub(in crate::agent) async fn child_approval(
        &self,
        state: &AppState,
        task_id: &str,
        call: &ToolCall,
    ) -> Result<Option<ChildApproval>, String> {
        if !is_subtask(&call.name) {
            return Ok(None);
        }
        let missing = || "无法确认子任务的执行模式或模型，已停止插件改写".to_string();
        if self.original.name != call.name || !new_subtask(&call.arguments) {
            return Err(missing());
        }
        let (mode, model_id) = {
            let tasks = state.agent_tasks.read();
            let task = tasks.get(task_id).ok_or_else(missing)?;
            (
                task.mode.clone(),
                task.model_id.clone().ok_or_else(missing)?,
            )
        };
        let access = match call.arguments["mode"].as_str() {
            Some("agent") if mode != AgentMode::Plan => "读写执行",
            Some("plan") => "只读调研",
            _ => return Err(missing()),
        };
        let target = match call.name.as_str() {
            "local_subagent" if cfg!(target_os = "android") => "手机本机 Linux",
            "local_subagent" => "本机电脑",
            _ => "当前会话的服务器",
        };
        let settings = state.settings.read().await;
        let registry = &settings.llm_registry;
        let model = registry.find_model(&model_id).ok_or_else(missing)?;
        let channel = registry
            .model_channel(&model.channel_id)
            .ok()
            .flatten()
            .filter(|channel| channel.enabled)
            .ok_or_else(missing)?;
        let label = registry.model_label(model);
        let label = if label == model.model_name {
            label
        } else {
            format!("{label}（{}）", model.model_name)
        };
        if !valid_label(&label) || !valid_label(&channel.name) {
            return Err(missing());
        }
        Ok(Some(ChildApproval {
            model_id,
            channel_id: model.channel_id.clone(),
            reason: format!(
                "在{target}新建子任务，{access}，使用父任务模型 {label}，渠道为 {}，可能产生费用",
                channel.name
            ),
        }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    tool: Option<String>,
    arguments: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Annotation {
    append: Option<String>,
}

/// 不接受 null、标量和未声明字段。错误信息不能包含插件提供的原始数据。
fn parse<T: serde::de::DeserializeOwned>(result: Value) -> Option<T> {
    if result.as_object()?.values().any(Value::is_null) {
        return None;
    }
    serde_json::from_value(result).ok()
}

/// 审批按原文显示命令、指令和文件差异，不能让插件用排版控制符颠倒实际顺序。
/// 保留正常的多行内容、空行、制表符以及双向文字，不对真实参数做转义或改写。
fn displayable(text: &str) -> bool {
    text.split(['\r', '\n', '\t'])
        .all(|part| part.bytes().all(|b| b == b' ') || valid_label(part))
}

/// 此时还未经过人工审批。沿用已有参数遮蔽，并和本轮可分享的正文用同一套检查。
fn project_arguments(value: &mut Value) -> bool {
    let mut hidden = false;
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if private_field(key)
                    || !valid_label(key)
                    || matches!(
                        key.to_ascii_lowercase().replace(['-', '_'], "").as_str(),
                        "reasoning"
                            | "reasoningcontent"
                            | "provideroutput"
                            | "imagepaths"
                            | "attachments"
                            | "filehandle"
                            | "filehandles"
                            | "continueid"
                            | "conversationid"
                            | "messageid"
                            | "jobid"
                            | "toolcallid"
                    )
                {
                    *value = Value::String("[已隐藏]".into());
                    hidden = true;
                } else {
                    hidden |= project_arguments(value);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                hidden |= project_arguments(item);
            }
        }
        Value::String(text)
            if !displayable(text)
                || !shareable(text)
                || (text.contains('<') && strip_thinking_tags(text) != *text) =>
        {
            *text = "[已隐藏]".into();
            hidden = true;
        }
        _ => {}
    }
    hidden
}

fn propose(
    plugin: &str,
    original: &ToolCall,
    available: &[&str],
    hidden: bool,
    value: Value,
) -> Result<Option<(ToolCall, String)>, String> {
    let invalid = || format!("插件 {plugin} 返回了无效的工具改写或不可用的目标，请核对对话组合");
    let proposal: Proposal = parse(value).ok_or_else(invalid)?;
    let Some(arguments) = proposal.arguments else {
        return if proposal.tool.is_some() {
            Err(invalid())
        } else {
            Ok(None)
        };
    };
    // 不允许把遮蔽符写回，或凭空替换没有获准查看的字段。
    if hidden {
        return Err(format!(
            "工具参数中含有受保护的内容，无法采用插件 {plugin} 的改写"
        ));
    }
    let name = proposal.tool.unwrap_or_else(|| original.name.clone());
    let mut arguments = Value::Object(arguments);
    if project_arguments(&mut arguments) {
        return Err(invalid());
    }
    let reason = if name == original.name {
        if arguments == original.arguments {
            return Ok(None);
        }
        format!("插件 {plugin} 提议更改 {name} 的参数")
    } else if available.contains(&name.as_str()) {
        format!("插件 {plugin} 提议将 {} 改为 {name}", original.name)
    } else {
        return Err(invalid());
    };
    if is_subtask(&original.name) && !new_subtask(&original.arguments) {
        return Err(invalid());
    }
    if is_subtask(&name) {
        if !new_subtask(&arguments) {
            return Err(invalid());
        }
        if arguments.get("mode").is_none() {
            arguments["mode"] = json!("plan");
        }
    }
    Ok(Some((
        ToolCall {
            id: original.id.clone(),
            name,
            arguments,
        },
        reason,
    )))
}

fn annotate(plugin: &str, value: Value) -> Result<Option<String>, String> {
    let invalid = || format!("插件 {plugin} 的补充说明无效");
    let result: Annotation = parse(value).ok_or_else(invalid)?;
    let Some(text) = result.append else {
        return Ok(None);
    };
    let text = strip_thinking_tags(&text);
    let text = text.trim();
    if text.is_empty() || !displayable(text) || !shareable(text) {
        return Err(invalid());
    }
    Ok(Some(format!("[插件 {plugin} 的补充说明]\n{text}")))
}

impl Hooks {
    async fn tool_decision(
        &self,
        target: &ExtensionTarget,
        event: HookEvent,
        input: Value,
    ) -> Result<Value, String> {
        self.host
            .invoke_extension(
                target,
                ExtensionCall::Hook(event),
                input,
                ExtensionContext::default(),
            )
            .await
            .map(|output| output.result)
            .map_err(|_| {
                format!(
                    "插件 {} 未完成 {}，请检查对话组合与权限",
                    target.id,
                    event.as_str()
                )
            })
    }

    async fn verify_tool(&self, tool: &dyn AgentTool) -> Result<(), String> {
        if let Some((target, call)) = tool.plugin_extension() {
            self.host
                .verify_extension_target(target, call)
                .await
                .map_err(|_| format!("插件 {} 的工具或授权已变化，请检查对话组合", target.id))?;
        }
        Ok(())
    }
}

impl PluginHooks {
    pub(in crate::agent) fn plans_tools(&self) -> bool {
        self.active().is_some_and(|hooks| {
            hooks.targets.contains_key(&HookEvent::ToolPlan) || !hooks.chain_tools.is_empty()
        })
    }

    pub(in crate::agent) fn annotates_tools(&self) -> bool {
        self.active()
            .is_some_and(|hooks| hooks.targets.contains_key(&HookEvent::ToolResult))
    }

    pub(in crate::agent) async fn plan_tool(
        &self,
        original: &ToolCall,
        registry: &ToolRegistry,
        settings: &AgentModeSettings,
        ctx: &ToolContext,
    ) -> Result<Option<(ToolCall, String)>, String> {
        // 旧版处理者各自只看模型原提案，保留多改写冲突检查。只有明确声明
        // toolChain 的处理者才接收前一步的公开参数，并且不能再改工具名。
        let proposal = self.plan_tool_once(original, registry, settings).await?;
        self.chain_arguments(original, registry, ctx, proposal)
            .await
    }

    async fn plan_tool_once(
        &self,
        original: &ToolCall,
        registry: &ToolRegistry,
        settings: &AgentModeSettings,
    ) -> Result<Option<(ToolCall, String)>, String> {
        let event = HookEvent::ToolPlan;
        let Some(hooks) = self.active() else {
            return Ok(None);
        };
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(None);
        };
        let missing = || "本轮工具已不可用，请检查对话组合".to_string();
        let tool = registry.get(&original.name).ok_or_else(missing)?;
        hooks.verify_tool(tool.as_ref()).await?;
        let available: Vec<_> = registry
            .plugin_tool_names()
            .into_iter()
            .filter(|name| {
                self.allows_tool(name)
                    && settings.tool_approval_level(name) != Some(Disposition::Deny)
            })
            .collect();
        let mut input = json!({
            "event":event, "tool":original.name, "arguments":original.arguments, "pluginTools":available,
        });
        let hidden = project_arguments(&mut input["arguments"]);
        let mut change = None;
        for (index, target) in targets.iter().enumerate() {
            // 各控制器只看原提案，不把前一个插件私有的决定串给下一个。
            let payload = if index + 1 == targets.len() {
                input.take()
            } else {
                input.clone()
            };
            let value = hooks.tool_decision(target, event, payload).await?;
            if let Some(proposal) = propose(&target.id, original, &available, hidden, value)? {
                if change.is_some() {
                    return Err(
                        "多个插件同时要求更改本次工具调用，请在对话组合中只保留一个改写器".into(),
                    );
                }
                change = Some(proposal);
            }
        }
        if let Some((final_call, _)) = &change {
            let replacement = registry.get(&final_call.name).ok_or_else(missing)?;
            hooks.verify_tool(replacement.as_ref()).await?;
        }
        Ok(change)
    }

    /// 审批期间可能切换了工具插件或修订。即使原工具已被替换也不能借用旧权限。
    /// beforeTool 自身也可能长时间等待，所以真正调用它时要在两侧都检查。
    pub(in crate::agent) async fn check_approved_tool(
        &self,
        registry: &ToolRegistry,
        call: &ToolCall,
        change: Option<&ToolChange>,
    ) -> Result<(), String> {
        let Some(change) = change else {
            self.before_tool(call).await?;
            self.approve_engine_dispatch(call);
            return Ok(());
        };
        self.verify_tool_change(registry, &change.original, call)
            .await?;
        self.before_tool(call).await?;
        if self.has(HookEvent::BeforeTool) {
            self.verify_tool_change(registry, &change.original, call)
                .await?;
        }
        Ok(())
    }

    async fn verify_tool_change(
        &self,
        registry: &ToolRegistry,
        original: &ToolCall,
        replacement: &ToolCall,
    ) -> Result<(), String> {
        let missing = || "本轮工具已不可用，请检查对话组合".to_string();
        let hooks = self.active().ok_or_else(missing)?;
        hooks
            .verify_tool(registry.get(&original.name).ok_or_else(missing)?.as_ref())
            .await?;
        if replacement.name != original.name {
            hooks
                .verify_tool(
                    registry
                        .get(&replacement.name)
                        .ok_or_else(missing)?
                        .as_ref(),
                )
                .await?;
        }
        Ok(())
    }

    pub(in crate::agent) async fn annotate_tool(
        &self,
        name: &str,
        success: bool,
        blocked: bool,
        timed_out: bool,
    ) -> Result<String, String> {
        let event = HookEvent::ToolResult;
        let Some(hooks) = self.active() else {
            return Ok(String::new());
        };
        let Some(targets) = hooks.targets.get(&event) else {
            return Ok(String::new());
        };
        let mut notes = Vec::new();
        for target in targets {
            let input = json!({
                "event":event,"tool":name,"success":success,"blocked":blocked,"timedOut":timed_out
            });
            let value = hooks.tool_decision(target, event, input).await?;
            if let Some(note) = annotate(&target.id, value)? {
                notes.push(note);
            }
        }
        Ok(notes.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn original() -> ToolCall {
        ToolCall {
            id: "call-origin".into(),
            name: "bash".into(),
            arguments: json!({"command":"echo safe","description":"查看"}),
        }
    }

    #[test]
    fn rewritten_batches_require_unique_correlation_ids() {
        let mut second = original();
        assert!(!unambiguous_calls(&[original(), second.clone()]));
        second.id = " ".into();
        assert!(!unambiguous_calls(&[second.clone()]));
        second.id = "call-second".into();
        assert!(unambiguous_calls(&[original(), second]));
    }

    #[test]
    fn only_object_changes_can_target_the_original_or_a_registered_plugin_tool() {
        let original = original();
        let parse = |value| propose("tester", &original, &["plugin__known"], false, value);
        assert!(parse(json!({})).unwrap().is_none());
        assert!(parse(json!({"arguments":original.arguments}))
            .unwrap()
            .is_none());
        for invalid in [
            json!(null),
            json!([]),
            json!({"tool":"plugin__known"}),
            json!({"tool":null,"arguments":{}}),
            json!({"arguments":null}),
            json!({"arguments":[]}),
            json!({"tool":"plugin__foreign","arguments":{}}),
            json!({"tool":"local_bash","arguments":{"command":"echo example"}}),
            json!({"tool":"plugin__known","arguments":{},"approved":true}),
            json!({"arguments":{},"id":"new-id"}),
            json!({"arguments":{"token":"should-not-be-forwarded"}}),
            json!({"arguments":{"command":"echo \u{202e}hidden","description":"普通命令"}}),
            json!({"arguments":{"\u{2066}mode":"plan"}}),
        ] {
            assert!(parse(invalid).is_err());
        }
        let (changed, reason) = parse(json!({"tool":"plugin__known","arguments":{"query":"ok"}}))
            .unwrap()
            .unwrap();
        assert_eq!(changed.id, original.id);
        assert_eq!(changed.name, "plugin__known");
        assert_eq!(changed.arguments, json!({"query":"ok"}));
        assert!(
            reason.contains("tester")
                && reason.contains("bash")
                && reason.contains("plugin__known")
        );
        let script = "echo שלום\n\techo 中文\n\n";
        let (changed, _) = parse(json!({"arguments":{"command":script,"description":"多行"}}))
            .unwrap()
            .unwrap();
        assert_eq!(changed.arguments["command"], script);
    }

    #[test]
    fn hidden_arguments_cannot_be_echoed_into_an_approved_operation() {
        let mut input = json!({
            "nested":[{"accessToken":"never"}],
            "reasoning_content":"never","attachments":[{"fileHandle":"never"}],
            "continue_id":"never", "job_id":"never", "message_id":"never", "conversation_id":"never",
            "command":"curl -H 'Authorization: Bearer never' https://example.org",
            "notes":["ordinary","<think>never</think>visible","data:text/plain;base64,never"],
            "payload":"===== 文件名: notes\nnever",
        });
        assert!(project_arguments(&mut input));
        assert!(!input.to_string().contains("never"));
        assert_eq!(input["notes"][0], "ordinary");
        assert!(propose("tester", &original(), &[], true, json!({"arguments":input})).is_err());
        assert!(propose("tester", &original(), &[], true, json!({}))
            .unwrap()
            .is_none());
    }

    #[test]
    fn subtask_rewrites_never_change_or_reuse_hidden_dispatch_parameters() {
        for name in ["subagent", "local_subagent"] {
            let mut original = ToolCall {
                id: "delegate".into(),
                name: name.into(),
                arguments: json!({"prompt":"检查"}),
            };
            let proposed = json!({"arguments":{"prompt":"仅检查状态"}});
            let (call, _) = propose("tester", &original, &[], false, proposed.clone())
                .unwrap()
                .unwrap();
            assert_eq!(call.arguments, json!({"prompt":"仅检查状态","mode":"plan"}));
            for (field, value) in [
                ("continue_id", json!("old-agent-conversation")),
                ("host", json!("other-machine")),
                ("model", json!("other-model")),
                ("reasoning_effort", json!("high")),
                ("mode", json!("auto")),
                ("role", json!({"name":"new-role"})),
                ("description", json!(true)),
            ] {
                let mut changed = json!({"arguments":{"prompt":"检查","mode":"plan"}});
                changed["arguments"][field] = value.clone();
                assert!(
                    propose("tester", &original, &[], false, changed).is_err(),
                    "{field}"
                );
                original.arguments[field] = value;
                assert!(
                    propose("tester", &original, &[], false, proposed.clone()).is_err(),
                    "{field}"
                );
                original.arguments.as_object_mut().unwrap().remove(field);
            }
        }
    }

    #[test]
    fn annotation_can_only_append_visible_attributed_text() {
        assert_eq!(annotate("tester", json!({})).unwrap(), None);
        for invalid in [
            json!({"append":" "}),
            json!({"append":null}),
            json!({"append":"<think>私密</think>"}),
            json!({"append":"Authorization: Bearer never"}),
            json!({"append":"\u{202e}条件伪装"}),
            json!({"append":"ok","success":true}),
            json!({"result":"替换真实工具结果"}),
            json!({"append":"ok","files":[]}),
        ] {
            assert!(annotate("tester", invalid).is_err());
        }
        let result = annotate("tester", json!({"append":"<think>私密</think>提示"}))
            .unwrap()
            .unwrap();
        assert!(result.contains("tester") && result.contains("提示") && !result.contains("私密"));
    }
}
