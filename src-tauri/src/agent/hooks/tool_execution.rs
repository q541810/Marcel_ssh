//! 执行策略只包裹已通过审批的本机只读查询，结果加工另行授权。
//! 工具原文从不作为输入；宿主按来源构造可分享字段，结果只替换本轮模型投影。
use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    displayable, parse, shareable, strip_thinking_tags, AgentTool, ExtensionCall, HookEvent,
    PluginHooks,
};
use crate::agent::tools::{plugin_web::public_address, ToolOutput};
use crate::error::AppError;

pub(in crate::agent) use super::chain::search_projection;

#[cfg(test)]
#[path = "tool_execution_tests.rs"]
mod tests;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct QueryPolicy {
    timeout_ms: Option<u32>,
    retries: Option<u8>,
}

impl QueryPolicy {
    /// 多个处理者只能收紧已声明的约束。不能把各方允许的次数累加。
    fn combine(&mut self, decision: Value) -> Option<()> {
        let next: Self = parse(decision)?;
        if let Some(ms) = next.timeout_ms {
            if ms == 0 {
                return None;
            }
            self.timeout_ms = Some(ms.min(self.timeout_ms.unwrap_or(ms)));
        }
        if let Some(retries) = next.retries {
            if retries > 1 {
                return None;
            }
            self.retries = Some(retries.min(self.retries.unwrap_or(retries)));
        }
        Some(())
    }

    /// 只重试本次超时或瞬时本机 I/O 失败。拒绝、取消、业务失败不能交给
    /// 插件解释成「再试一次」。重新检查修订不占查询本身的超时预算。
    async fn query<F, A, Check, C>(
        self,
        mut run: F,
        mut verify: Check,
    ) -> Result<ToolOutput, String>
    where
        F: FnMut() -> A,
        A: Future<Output = Result<ToolOutput, AppError>>,
        Check: FnMut() -> C,
        C: Future<Output = Result<(), String>>,
    {
        let mut retry = self.retries == Some(1);
        let mut retried = false;
        loop {
            verify().await?;
            let result = if let Some(ms) = self.timeout_ms {
                tokio::time::timeout(Duration::from_millis(u64::from(ms)), run()).await
            } else {
                Ok(run().await)
            };
            let transient = match &result {
                Err(_) => true,
                Ok(Err(AppError::Io(error))) => matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::WouldBlock
                ),
                _ => false,
            };
            if retry && transient {
                retry = false;
                retried = true;
                // 给取消和等待中的授权变更一次先行机会。
                tokio::task::yield_now().await;
                continue;
            }
            let mut output = match result {
                Err(_) => ToolOutput::fail("查询超时", "查询已达到插件设置的时限，已停止等待。")
                    .with_metadata(json!({"was_timeout":true})),
                Ok(Err(_)) => ToolOutput::fail("查询失败", "无法完成本机查询。"),
                Ok(Ok(value)) => value,
            };
            if retried {
                output.summary.push_str(" · 已重试一次");
            }
            return Ok(output);
        }
    }
}

impl PluginHooks {
    /// 以实际工具实现的承诺为准。插件和 MCP 不会因为名称与宿主工具接近而被重跑。
    pub(in crate::agent) fn manages_query(&self, tool: &dyn AgentTool) -> bool {
        self.active()
            .is_some_and(|hooks| hooks.targets.contains_key(&HookEvent::ToolPolicy))
            && tool.supports_query_policy()
            && tool.command_host().is_none()
            && tool.plugin_extension().is_none()
    }

    pub(in crate::agent) async fn run_query<F, A>(
        &self,
        name: &str,
        run: F,
    ) -> Result<ToolOutput, String>
    where
        F: FnMut() -> A,
        A: Future<Output = Result<ToolOutput, AppError>>,
    {
        let mut policy = QueryPolicy::default();
        let event = HookEvent::ToolPolicy;
        if let Some(hooks) = self.active() {
            for target in hooks.targets.get(&event).into_iter().flatten() {
                let input = json!({"event": event, "tool": name});
                let reply = hooks.tool_decision(target, event, input).await?;
                policy
                    .combine(reply)
                    .ok_or_else(|| format!("插件 {} 的工具执行策略无效，未执行查询", target.id))?;
            }
        }
        policy.query(run, || self.verify_controls()).await
    }
}

/// 共享方与各处理者都只能提供可展示的普通文字。拒绝可识别的工作句柄、
/// 私有地址、路径、附件标记和推理片段，不尝试从任意自然语言识别秘密。
pub(in crate::agent) fn public_text(text: &str) -> bool {
    !text.trim().is_empty()
        && displayable(text)
        && shareable(text)
        && (!text.contains('<') || strip_thinking_tags(text) == text)
        && !text.contains('\\')
        && !text
            .split(|ch: char| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '\'' | '"' | '(' | '[' | '{' | '=' | ',' | '，' | '：' | '`'
                    )
            })
            .any(|word| {
                word.starts_with('/')
                    || word.starts_with("~/")
                    || word.starts_with("../")
                    || word.starts_with("./")
                    || word
                        .split(|c: char| !c.is_ascii_hexdigit() && c != '-')
                        .any(|v| v.len() == 36 && uuid::Uuid::try_parse(v).is_ok())
                    || word.split_once(":/").is_some_and(|(scheme, tail)| {
                        !tail.starts_with('/')
                            || !(scheme.eq_ignore_ascii_case("http")
                                || scheme.eq_ignore_ascii_case("https"))
                    })
            })
}

/// 仅从宿主提供的具名字段提取信息。搜索词、页面正文、完整 URL、命令、路径、
/// 结果对象、脚本和附件都不参与拼接。未知来源、私网地址和失败结果无投影。
pub(in crate::agent) fn projection(name: &str, data: &Value, custom: bool) -> Option<String> {
    if data.get("files").is_some() || data.get("pluginOutput").is_some() {
        return None;
    }
    if custom {
        let text = data.get("publicText")?.as_str()?;
        return public_text(text).then(|| text.to_owned());
    }
    match name {
        "job_list" => {
            let jobs = data.get("jobs")?.as_array()?;
            let mut counts = BTreeMap::<&str, usize>::new();
            for job in jobs {
                let status = job.get("status")?.as_str()?;
                crate::command_exec::JobStatus::parse_filter(status)?;
                *counts.entry(status).or_default() += 1;
            }
            Some(json!({"count":jobs.len(),"statuses":counts}).to_string())
        }
        "web_search" | "http_get" => {
            let search = name == "web_search";
            let rows = data
                .get(if search { "results" } else { "pages" })?
                .as_array()?;
            let mut lines = vec![];
            for row in rows {
                if !row["url"].as_str().is_some_and(public_address)
                    || (!search
                        && (!row["final_url"].as_str().is_some_and(public_address)
                            || row["http_error"] != false
                            || !row["challenge"].is_null()
                            || row["blank_content"] == true))
                {
                    continue;
                }
                let Some(title) = row["title"].as_str().filter(|s| public_text(s)) else {
                    continue;
                };
                let detail = if search {
                    row["snippet"]
                        .as_str()
                        .filter(|s| public_text(s))
                        .unwrap_or_default()
                        .to_string()
                } else if row.get("status") == Some(&Value::Null) {
                    // 远程服务和部分浏览器抓取无法报告页面状态，不替它们臆造成功码。
                    "未提供 HTTP 状态".to_string()
                } else if let Some(status) = row["status"].as_u64() {
                    format!("HTTP {status}")
                } else {
                    continue;
                };
                lines.push(format!("{title}\n{detail}"));
            }
            (!lines.is_empty()).then(|| lines.join("\n\n"))
        }
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    text: Option<String>,
}

pub(super) fn output_decision(plugin: &str, result: Value) -> Result<Option<String>, String> {
    let invalid = || format!("插件 {plugin} 的工具输出加工无效");
    let reply: Decision = parse(result).ok_or_else(invalid)?;
    if reply.text.as_ref().is_some_and(|text| !public_text(text)) {
        return Err(invalid());
    }
    Ok(reply.text)
}

pub(in crate::agent) struct Processed {
    plugins: Vec<String>,
    pub(in crate::agent) text: String,
    // 搜索筛选仅在最终交给本轮模型时还原相关行。插件、审批和加工记录都只看编号。
    selected: Option<String>,
}

impl Processed {
    pub(super) fn new(plugins: Vec<String>, text: String, selected: Option<String>) -> Self {
        Self {
            text: format!(
                "[插件 {} 加工的工具结果，原始记录保留在工具卡中]\n{text}",
                plugins.join(" → ")
            ),
            plugins,
            selected,
        }
    }

    /// 工具行的正文与原 metadata 都保留。加工记录不接受外部 metadata 伪造，
    /// 也不会从历史行重新加载成为下一次任务的执行指令。
    pub(in crate::agent) fn record(self, metadata: &mut Option<Value>) -> Option<String> {
        let object = metadata.as_mut()?.as_object_mut()?;
        object.insert(
            "pluginOutput".into(),
            json!({"plugins":self.plugins,"text":self.text}),
        );
        let mut text = self.text;
        if let Some(selected) = self.selected {
            text.push('\n');
            text.push_str(&selected);
        }
        Some(text)
    }
}

impl PluginHooks {
    pub(in crate::agent) fn remember_tool_output(&self, row: String, text: String) {
        if let Some(hooks) = self.active() {
            hooks.processed_tools.lock().insert(row, text);
        }
    }

    pub(in crate::agent) fn processes_tool(&self, name: &str) -> bool {
        self.active().is_some_and(|hooks| {
            hooks.expects_engine_result(name)
                || (!hooks.output_tools.is_empty()
                    && (name.starts_with("plugin__")
                        || matches!(name, "job_list" | "web_search" | "http_get")
                            && hooks.output_tools.values().flatten().any(|key| key == name)))
                || hooks.chain_targets(name).next().is_some()
        })
    }

    pub(in crate::agent) async fn process_tool(
        &self,
        tool: &dyn AgentTool,
        metadata: &Value,
    ) -> Result<Option<Processed>, String> {
        let event = HookEvent::ToolOutput;
        let Some(hooks) = self.active() else {
            return Ok(None);
        };
        let name = tool.name();
        let origin = match tool.plugin_extension() {
            Some((source, ExtensionCall::Tool(id))) => Some((source, id)),
            // 其它提供方含自定义授权，不能通过内置同名工具转发其结果。
            Some(_) => return Ok(None),
            None => None,
        };
        let alias = origin.map(|(source, id)| format!("plugin:{}:{id}", source.id));
        let active = hooks
            .targets
            .get(&event)
            .into_iter()
            .flatten()
            .filter(|target| {
                hooks.output_tools.get(&target.id).is_some_and(|names| {
                    names
                        .iter()
                        .any(|key| key == name || Some(key) == alias.as_ref())
                })
            });
        let mut text = None;
        let mut plugins = vec![];
        // 已有 toolOutput 在前。只有原生公开查询才会继续传给具名的处理链。
        let chain = hooks
            .chain_targets(name)
            .filter(|_| origin.is_none() && tool.command_host().is_none());
        for (event, target) in active
            .map(|target| (event, target))
            .chain(chain.map(|target| (HookEvent::ToolChain, target)))
        {
            if text.is_none() {
                text = projection(name, metadata, alias.is_some());
            }
            let Some(current) = text.as_ref() else {
                return Ok(None);
            };
            let result = match origin {
                Some((source, id)) => hooks
                    .host
                    .process_shared_output(source, id, target, name, current)
                    .await
                    .map_err(|_| {
                        format!("插件 {} 未完成加工，请检查来源和接收方授权", target.id)
                    })?,
                None => {
                    let mut input = json!({"event":event, "tool":name, "text":current});
                    if event == HookEvent::ToolChain {
                        input["phase"] = json!("after");
                    }
                    hooks.tool_decision(target, event, input).await?
                }
            };
            if let Some(value) = output_decision(&target.id, result)? {
                if *current != value {
                    text = Some(value);
                    plugins.push(target.id.clone());
                }
            }
        }
        if plugins.is_empty() {
            return Ok(None);
        }
        Ok(text.map(|text| Processed::new(plugins, text, None)))
    }
}
