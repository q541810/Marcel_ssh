//! 已选组合按顺序参与具名的内置查询。只串联经核对的公开参数，
//! 宿主保留原工具、调用 ID、执行目标以及搜索目录，最终仍走原审批和风险检查。

use super::execution::public_text;
use super::{
    parse, project_arguments, AgentTool, ExtensionTarget, HookEvent, Hooks, PluginHooks, ToolCall,
    ToolContext, ToolRegistry,
};
use crate::agent::tools::{plugin::PluginAccess, plugin_web::public_address};
use crate::plugins::{validate_builtin_arguments, Installed};
use crate::AppState;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use tauri::Manager;

#[path = "tool_search.rs"]
mod search;
pub(in crate::agent) use search::search_projection;

const EVENT: HookEvent = HookEvent::ToolChain;
const SEARCH: &str = "search_files";

pub(in crate::agent::hooks) struct ChainGrant {
    tools: Vec<String>,
    // 展示当轮授权，不从当前最新的同名插件重新读取。
    recipient: Option<Value>,
}

impl ChainGrant {
    pub(in crate::agent::hooks) fn new(item: &Installed, tools: &[String]) -> Self {
        let recipient = tools
            .iter()
            .any(|name| name == SEARCH)
            .then(|| PluginAccess::hook_approval(item, "toolChain", "搜索文件处理链"));
        Self {
            tools: tools.to_vec(),
            recipient,
        }
    }
}

impl Hooks {
    fn chains_tool(&self, target: &ExtensionTarget, tool: &str) -> bool {
        self.chain_tools
            .get(&target.id)
            .is_some_and(|grant| grant.tools.iter().any(|name| name == tool))
    }

    pub(super) fn chain_targets<'a>(
        &'a self,
        tool: &'a str,
    ) -> impl Iterator<Item = &'a ExtensionTarget> {
        self.targets
            .get(&EVENT)
            .into_iter()
            .flatten()
            .filter(move |target| self.chains_tool(target, tool))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Before {
    arguments: Option<serde_json::Map<String, Value>>,
    deny: Option<String>,
}

/// grep -E 常见的元字符转义也包含反斜杠。只为隐私检查还原转义，
/// 交给审批、插件和 grep 的始终是原表达式。
fn public_pattern(pattern: &str, regex: bool) -> bool {
    if !regex || !pattern.contains('\\') {
        return public_text(pattern);
    }
    if pattern.contains(":\\") {
        return false;
    }
    let mut chars = pattern.chars();
    let mut plain = String::with_capacity(pattern.len());
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            plain.push(ch);
            continue;
        }
        let Some(escaped) = chars.next() else {
            return false;
        };
        if !".^$[](){}*+?|-<>bBsSwWdD".contains(escaped) {
            return false;
        }
        plain.push(escaped);
    }
    public_text(&plain)
}

/// 只允许本工具声明的参数。第一位插件接收前和逐层交给下一位前都要检查，
/// 不能靠最后一位修正一次超范围改写。
fn valid_arguments(tool: &dyn AgentTool, arguments: &mut Value) -> bool {
    if arguments.get("host").is_some()
        || arguments.get("directory").is_some()
        || validate_builtin_arguments(&tool.parameters_schema(), arguments).is_err()
        || project_arguments(arguments)
        || arguments.as_object().is_none_or(|fields| {
            fields
                .values()
                .any(|v| v.is_number() && v.as_u64().is_none())
        })
    {
        return false;
    }
    match tool.name() {
        SEARCH => arguments["pattern"]
            .as_str()
            .is_some_and(|pattern| public_pattern(pattern, arguments["regex"] == true)),
        "web_search" => arguments["query"].as_str().is_some_and(public_text),
        "http_get" => {
            let safe = |raw: &Value| {
                raw.as_str()
                    .is_some_and(|url| public_address(url) && public_text(url))
            };
            match (arguments.get("url"), arguments.get("urls")) {
                (Some(url), None) => safe(url),
                (None, Some(Value::Array(urls))) => {
                    !urls.is_empty()
                        && urls.iter().all(safe)
                        && (urls.len() == 1 || arguments["offset"].as_u64().unwrap_or(0) == 0)
                }
                _ => false,
            }
        }
        "job_list" => true,
        _ => false,
    }
}

impl PluginHooks {
    /// 旧 toolPlan 可改写任意工具。具名处理链仅暂缓可能被改写的工具预览，
    /// 保留其他卡片（尤其是 HTML）的逐段展示。
    pub(in crate::agent) fn tool_previews(
        &self,
        registry: &ToolRegistry,
        mut names: Arc<HashSet<String>>,
    ) -> Arc<HashSet<String>> {
        let Some(hooks) = self.active() else {
            return names;
        };
        if hooks.targets.contains_key(&HookEvent::ToolPlan) {
            return Arc::default();
        }
        for grant in hooks.chain_tools.values() {
            for name in &grant.tools {
                if names.contains(name)
                    && registry
                        .get(name)
                        .is_some_and(|tool| tool.plugin_extension().is_none())
                {
                    Arc::make_mut(&mut names).remove(name);
                }
            }
        }
        names
    }

    async fn confirm_search(
        &self,
        ctx: &ToolContext,
        targets: &[&ExtensionTarget],
        mut arguments: Value,
    ) -> Result<(), String> {
        let missing = || "无法确认搜索数据的接收方，已停止分享".to_string();
        let hooks = self.active().ok_or_else(missing)?;
        let first = targets.first().ok_or_else(missing)?;
        let recipients = targets
            .iter()
            .map(|target| hooks.chain_tools.get(&target.id)?.recipient.as_ref())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(missing)?;
        arguments["name"] = json!(SEARCH);
        arguments["plugins"] = json!(targets.iter().map(|target| &target.id).collect::<Vec<_>>());
        let metadata = json!({
            "pluginId":first.id, "action":"toolChain", "recipients":recipients,
        });
        let state = ctx.app_handle.try_state::<AppState>().ok_or_else(missing)?;
        let task = ctx.task_id.as_deref().ok_or_else(missing)?;
        self.confirm_workflow(&ctx.app_handle, &state, task, arguments, metadata)
            .await
            .map_err(|_| "未获准向插件分享本次搜索数据".to_string())
    }

    pub(super) async fn chain_arguments(
        &self,
        original: &ToolCall,
        registry: &ToolRegistry,
        ctx: &ToolContext,
        proposal: Option<(ToolCall, String)>,
    ) -> Result<Option<(ToolCall, String)>, String> {
        let Some(hooks) = self.active().filter(|hooks| !hooks.chain_tools.is_empty()) else {
            return Ok(proposal);
        };
        let current = proposal.as_ref().map_or(original, |(call, _)| call);
        let name = current.name.as_str();
        let targets: Vec<_> = hooks.chain_targets(name).collect();
        if targets.is_empty() || name != original.name {
            return Ok(proposal);
        }
        let tool = registry
            .get(name)
            .ok_or("本轮工具已不可用，请检查对话组合")?;
        if tool.plugin_extension().is_some() || tool.command_host().is_some() {
            return Ok(proposal);
        }
        let mut arguments = current.arguments.clone();
        let fields = arguments.as_object_mut().ok_or("工具调用缺少有效参数")?;
        let host = fields.remove("host");
        let directory = (name == SEARCH)
            .then(|| fields.remove("directory"))
            .flatten();
        if !valid_arguments(tool.as_ref(), &mut arguments) {
            return Err(format!(
                "{name} 参数无效或包含不宜分享的内容，未交给插件处理"
            ));
        }
        if name == SEARCH {
            let pretty =
                serde_json::to_string_pretty(&arguments).map_err(|_| "无法展示待分享的搜索参数")?;
            self.confirm_search(
                ctx,
                &targets,
                json!({"phase":"before","argumentsJson":pretty}),
            )
            .await?;
        }
        for target in &targets {
            let input = json!({"event":EVENT,"phase":"before","tool":name,"arguments":arguments});
            let value = hooks.tool_decision(target, EVENT, input).await?;
            let invalid = || {
                format!(
                    "插件 {} 返回了无效的 {name} 处理决定，未执行查询",
                    target.id
                )
            };
            let decision: Before = parse(value).ok_or_else(invalid)?;
            match (decision.arguments, decision.deny) {
                (None, None) => {}
                (Some(next), None) => {
                    arguments = Value::Object(next);
                    if !valid_arguments(tool.as_ref(), &mut arguments) {
                        return Err(invalid());
                    }
                }
                (None, Some(reason)) if public_text(&reason) => {
                    return Err(format!(
                        "插件 {} 拒绝执行 {name}，{}",
                        target.id,
                        reason.trim()
                    ));
                }
                _ => return Err(invalid()),
            }
        }
        if let Some(host) = host {
            arguments["host"] = host;
        }
        if let Some(directory) = directory {
            arguments["directory"] = directory;
        }
        if arguments == original.arguments {
            return Ok(None);
        }
        tool.validate_arguments(&arguments)?;
        let ids = targets
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>()
            .join(" → ");
        let reason = match &proposal {
            Some((_, prior)) if arguments == current.arguments => {
                format!("{prior}，插件处理链 {ids} 保留了该提议")
            }
            Some((_, prior)) => format!("{prior}，插件处理链 {ids} 继续调整了参数"),
            None => format!("插件处理链 {ids} 提议更改 {name} 的参数"),
        };
        Ok(Some((
            ToolCall {
                id: original.id.clone(),
                name: original.name.clone(),
                arguments,
            },
            reason,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::{
        http_get::HttpGetTool, search::SearchFilesTool, web_search::WebSearchTool,
    };

    #[test]
    fn tool_chain_allows_public_regex_and_rejects_paths_or_credential_like_arguments() {
        let tool = SearchFilesTool::new();
        let mut args = json!({"pattern":r"version\.json\s+","regex":true,"max_matches":20});
        assert!(valid_arguments(&tool, &mut args));
        assert_eq!(args["pattern"], r"version\.json\s+");
        for mut args in [
            json!({"pattern":"password=private"}),
            json!({"pattern":r"C:\Windows\System32","regex":true}),
            json!({"pattern":r"\.\./private","regex":true}),
            json!({"pattern":"ok","directory":"/private"}),
            json!({"pattern":"ok","host":"another"}),
            json!({"pattern":"ok","max_matches":-1}),
            json!({"pattern":"ok","regex":"true"}),
            json!({"pattern":"ok","unknown":"value"}),
        ] {
            assert!(!valid_arguments(&tool, &mut args), "{args}");
        }
    }

    #[test]
    fn tool_chain_only_shares_declared_queries_and_public_urls() {
        let search = WebSearchTool::new();
        assert!(valid_arguments(
            &search,
            &mut json!({"query":"检索","max_results":3})
        ));
        assert!(!valid_arguments(
            &search,
            &mut json!({"query":"https://127.0.0.1/files"})
        ));
        let get = HttpGetTool::new();
        assert!(valid_arguments(
            &get,
            &mut json!({"url":"https://example.com/a","offset":4})
        ));
        assert!(valid_arguments(
            &get,
            &mut json!({"urls":["https://example.com/a","https://example.org"]})
        ));
        for mut args in [
            json!({"url":"https://example.com/?token=private"}),
            json!({"url":"http://10.1.1.1/internal"}),
            json!({"url":"https://name:private@example.com"}),
            json!({"url":"https://example.com","urls":["http://127.0.0.1"]}),
            json!({"urls":["https://example.com","https://192.168.1.1"]}),
            json!({"urls":["https://example.com/a","https://example.com/b"],"offset":1}),
            json!({"urls":[]}),
            json!({"url":"https://example.com","headers":{"Cookie":"fake"}}),
        ] {
            assert!(!valid_arguments(&get, &mut args), "{args}");
        }
    }
}
