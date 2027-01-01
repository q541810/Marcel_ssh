//! 模式只能取走已有工具。模型实际收到的清单、预审、派发和本轮派生的子任务
//! 使用同一份结果。没有显式工具限制时保留子任务本身的角色差异。
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;

use super::{intercepted, HookEvent, Hooks, LoopOutcome, PluginHooks};
use crate::agent::{context::meter::ToolSchema, task::AgentMode};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeDecision {
    name: Option<String>,
    system: Option<String>,
    tools: Option<Vec<String>>,
}

pub(super) struct ModeTools {
    names: Arc<HashSet<String>>,
    inherit: bool,
}

#[derive(Default)]
pub(in crate::agent) struct RequestMode {
    pub system: String,
    pub tools: Option<ToolSchema>,
}

/// 后一个插件只能看到前一个插件允许的名字。实际顺序仍用宿主的顺序，
/// 不接受重复、越权、空白或未知值，特别是不能把空数组当成「没设限制」。
fn narrow(
    available: &mut Vec<&str>,
    system: &mut String,
    plugin: &str,
    decision: ModeDecision,
) -> Result<bool, LoopOutcome> {
    let invalid = || {
        intercepted(format!(
            "插件 {plugin} 返回了无效的模式或不可用的工具，请检查组合"
        ))
    };
    if decision
        .name
        .as_deref()
        .is_some_and(|s| !crate::plugins::valid_label(s))
        || decision
            .system
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
    {
        return Err(invalid());
    }
    if let Some(tools) = &decision.tools {
        let selected: HashSet<&str> = tools.iter().map(String::as_str).collect();
        if selected.len() != tools.len() {
            return Err(invalid());
        }
        available.retain(|name| selected.contains(*name));
        if available.len() != tools.len() {
            return Err(invalid());
        }
    }
    if decision.name.is_some() || decision.system.is_some() {
        system.push_str(&format!("\n\n[插件 {plugin} 的模式"));
        if let Some(name) = decision.name {
            system.push_str(" · ");
            system.push_str(&name);
        }
        system.push(']');
        if let Some(text) = decision.system {
            system.push('\n');
            system.push_str(&text);
        }
    }
    Ok(decision.tools.is_some())
}

impl Hooks {
    fn filters_tools(&self) -> bool {
        self.targets.contains_key(&HookEvent::AgentMode)
            || self.targets.contains_key(&HookEvent::ToolRegistry)
    }
}

impl PluginHooks {
    pub(in crate::agent) async fn request_mode(
        &self,
        mode: &AgentMode,
        tools: &ToolSchema,
        round: usize,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<RequestMode, LoopOutcome> {
        let event = HookEvent::AgentMode;
        let Some(hooks) = self.active() else {
            return Ok(RequestMode::default());
        };
        if !hooks.filters_tools() {
            // 没装模式插件时也要限制改写器使用本轮真正下发的工具，
            // 包括状态门控已经隐藏的历史工具。
            if self.plans_tools() {
                *hooks.mode_tools.lock() = Some(ModeTools {
                    names: tools.names(),
                    inherit: false,
                });
            }
            return Ok(RequestMode::default());
        }
        // 上一轮允许过的工具不能在本轮失败后继续使用。
        *hooks.mode_tools.lock() = None;
        let mut names: Vec<_> = tools
            .definitions()
            .iter()
            .map(|d| d.name.as_str())
            .collect();
        let mut system = String::new();
        let mut inherit = false;
        for target in hooks.targets.get(&event).into_iter().flatten() {
            let input = json!({"event":event,"mode":mode,"tools":names});
            let decision = Box::pin(hooks.control(target, event, input, cancel)).await?;
            inherit |= narrow(&mut names, &mut system, &target.id, decision)?;
        }
        let before = names.len();
        Box::pin(hooks.register_tools(mode, round, &mut names, cancel)).await?;
        // 只调整顺序时不改变子任务原有角色。若任何控制器收窄清单，则继承交集。
        inherit |= names.len() < before;
        let filtered = names
            .iter()
            .copied()
            .ne(tools.definitions().iter().map(|d| d.name.as_str()))
            .then(|| {
                let by_name: HashMap<_, _> = tools
                    .definitions()
                    .iter()
                    .map(|d| (d.name.as_str(), d))
                    .collect();
                ToolSchema::new(
                    names
                        .into_iter()
                        .map(|name| by_name[name].clone())
                        .collect(),
                )
            });
        *hooks.mode_tools.lock() = Some(ModeTools {
            names: filtered.as_ref().unwrap_or(tools).names(),
            inherit,
        });
        Ok(RequestMode {
            system,
            tools: filtered,
        })
    }

    /// 运行中的模式未形成完整决策时不派发任何工具。
    pub(in crate::agent) fn allows_tool(&self, name: &str) -> bool {
        self.active().is_none_or(|hooks| {
            (!hooks.filters_tools() && !self.plans_tools())
                || hooks
                    .mode_tools
                    .lock()
                    .as_ref()
                    .is_some_and(|mode| mode.names.contains(name))
        })
    }

    pub(in crate::agent) fn child_tools(&self) -> Option<Arc<HashSet<String>>> {
        let hooks = self.active()?;
        if !hooks.filters_tools() {
            return None;
        }
        match &*hooks.mode_tools.lock() {
            Some(mode) => mode.inherit.then(|| mode.names.clone()),
            None => Some(Arc::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::{ToolAudience, ToolRegistry};

    #[test]
    fn mode_intersects_in_host_order_and_never_widens_previous_filters() {
        let mut names = vec!["bash", "read_file", "write_file"];
        let mut system = String::new();
        let decision = serde_json::from_value(json!({
            "name":"检查","system":"查看所选项目","tools":["read_file","bash"]
        }))
        .unwrap();
        assert_eq!(
            narrow(&mut names, &mut system, "first", decision).ok(),
            Some(true)
        );
        assert_eq!(names, ["bash", "read_file"]);
        assert!(system.contains("检查") && system.contains("查看所选项目"));
        for malformed in [
            json!({"tools":["read_file","read_file"]}),
            json!({"tools":["write_file"]}),
            json!({"tools":["unknown"]}),
            json!({"name":"名\n字"}),
            json!({"system":"  "}),
        ] {
            let decision = serde_json::from_value(malformed).unwrap();
            assert!(narrow(&mut names.clone(), &mut system, "next", decision).is_err());
        }
        for malformed in [
            json!({"mode":"auto"}),
            json!({"allow":true}),
            json!({"tools":true}),
        ] {
            assert!(serde_json::from_value::<ModeDecision>(malformed).is_err());
        }
        assert_eq!(
            narrow(
                &mut names,
                &mut system,
                "empty",
                serde_json::from_value(json!({"tools":[]})).unwrap()
            )
            .ok(),
            Some(true)
        );
        assert!(names.is_empty());
    }

    #[test]
    fn child_scope_drops_commands_for_both_hosts_and_never_enables_plan_writes() {
        let scope = HashSet::from(["read_file".into(), "write_file".into(), "subagent".into()]);
        let mut child =
            ToolRegistry::build_for_plan_mode(ToolAudience::Sub, &[], &Default::default());
        child.limit_to_parent_tools(&scope);
        assert!(child.get("read_file").is_some());
        assert!(child.get("write_file").is_none());
        assert!(child.get("bash").is_none());
        assert!(child.get("subagent").is_none());
        assert!(child.get("hand_back").is_some());
        #[cfg(any(desktop, target_os = "android"))]
        {
            let mut local =
                ToolRegistry::build_mut_for_mode(ToolAudience::LocalSub, &[], &Default::default());
            local.limit_to_parent_tools(&scope);
            assert!(local.get("local_read_file").is_some());
            assert!(local.get("local_write_file").is_some());
            assert!(local.get("local_edit_file").is_none());
            assert!(local.get("local_bash").is_none());
            assert!(local.get("hand_back").is_some());
        }
    }
}
