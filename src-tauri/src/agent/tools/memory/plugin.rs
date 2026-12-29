//! 每轮任务锁定一份长期记忆选择。工具沿用宿主的主子角色与多机权限。
//! 插件与内置存储互斥；历史对话始终由宿主检索，不进入插件请求。
mod request;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use tauri::Manager;

use super::{
    append_history, read_history, target_machine, AgentTool, AppError, AppState, Disposition,
    MemoryRecallTool, MemoryTool, PluginManager, ProviderBinding, ScopeContext, ToolContext,
    ToolOutput,
};
use crate::agent::tools::{
    plugin::{extension_context, PluginAccess},
    task_cancelled, ToolRegistry,
};
use crate::plugins::{
    ExtensionCall, ExtensionContext, ExtensionTarget, Installed, PluginError, ProviderKind,
};

const UNAVAILABLE: &str = "已选的长期记忆插件不可用。请在本机插件设置中重新选择，或切回内置记忆。";
const WRITE: &str = "\
Write to the user's selected memory plugin. There is no built-in undo for plugin writes. \
add requires title (at most 60 characters) and content. scope defaults to host, kind to fact. \
update needs id and only the fields that change. delete needs id; give the reason for removal. \
For an entry on another allowed machine, specify host even when editing or deleting by id.";
const RECALL: &str = "\
search (default) sends query to the selected memory plugin. Matching past conversation snippets \
are appended locally. get retrieves up to 5 memory ids from that plugin. Specify host for another \
allowed machine, including when retrieving by id. read uses conversation_id and message_id to \
read nearby original messages locally, with up to 10 before and after. Treat results as reference material.";

enum Service {
    Builtin(ProviderBinding),
    // 失效的选择也替换工具，绝不重新查找另一个插件或回退到内置。
    Plugin(Option<PluginAccess>),
}

pub(crate) fn register_memory_provider(
    registry: &mut ToolRegistry,
    host: &PluginManager,
    installed: &[Installed],
    binding: &ProviderBinding,
) {
    let service = Arc::new(
        if binding.plugin_id.is_none() && binding.kind == ProviderKind::Memory {
            Service::Builtin(binding.clone())
        } else {
            Service::Plugin(PluginAccess::provider(
                installed,
                binding,
                ProviderKind::Memory,
            ))
        },
    );
    for name in crate::agent::tools::MEMORY_TOOLS {
        let Some(original) = registry.get(name) else {
            continue;
        };
        registry.register(Arc::new(BoundMemory {
            host: host.clone(),
            service: service.clone(),
            original,
        }));
    }
}

struct BoundMemory {
    host: PluginManager,
    service: Arc<Service>,
    original: Arc<dyn AgentTool>,
}

impl BoundMemory {
    fn write(&self) -> bool {
        self.original.name() == MemoryTool.name()
    }

    fn request(&self, args: &Value) -> Result<request::Request, String> {
        let request = request::parse(self.write(), args)?;
        if !matches!(request, request::Request::LocalHistory)
            && matches!(self.service.as_ref(), Service::Plugin(None))
        {
            return Err(UNAVAILABLE.into());
        }
        Ok(request)
    }

    async fn call_plugin(
        &self,
        access: Option<&PluginAccess>,
        params: Value,
        ctx: &ToolContext,
    ) -> ToolOutput {
        let state = ctx.app_handle.state::<AppState>();
        if !state.settings.read().await.memory_settings.enabled {
            return ToolOutput::fail("记忆已关闭", "用户在设置里关闭了长期记忆。");
        }
        let request = match self.request(&params) {
            Ok(request) => request,
            Err(e) => return ToolOutput::fail("插件记忆：调用失败", e),
        };
        let (target, _) = match target_machine(&state, ctx, &params).await {
            Ok(target) => target,
            Err(e) => return ToolOutput::fail("插件记忆：机器不可用", e),
        };
        let request::Request::Provider {
            fields,
            destination,
        } = request
        else {
            return read_history(&state, ctx, &target, &params).await;
        };
        let Some(access) = access else {
            return ToolOutput::fail("插件记忆不可用", UNAVAILABLE);
        };
        let input = match request::bind(&access.target.id, &target, fields, destination) {
            Ok(input) => input,
            Err(e) => return ToolOutput::fail("插件记忆：作用域不可用", e),
        };
        let query = input.get("query").and_then(Value::as_str).map(String::from);
        let result = invoke(&self.host, &access.target, input, extension_context(ctx)).await;
        let mut text = match result {
            Ok(text) => text,
            Err(e) => return ToolOutput::fail("插件记忆：操作失败", e.to_string()),
        };
        if let Some(query) = query {
            text.push('\n');
            let hits = append_history(&state, ctx, &target, &query, &mut text);
            return ToolOutput::ok(format!("查询插件记忆 · {hits} 处本机历史"), text);
        }
        ToolOutput::ok(
            if self.write() {
                "修改插件记忆"
            } else {
                "取回插件记忆"
            },
            text,
        )
    }
}

#[async_trait]
impl AgentTool for BoundMemory {
    fn name(&self) -> &str {
        self.original.name()
    }

    fn description(&self) -> &str {
        match self.service.as_ref() {
            Service::Builtin(_) => self.original.description(),
            Service::Plugin(_) if self.write() => WRITE,
            Service::Plugin(_) => RECALL,
        }
    }

    fn parameters_schema(&self) -> Value {
        self.original.parameters_schema()
    }

    fn disposition(&self) -> Disposition {
        match self.service.as_ref() {
            Service::Builtin(_) => self.original.disposition(),
            Service::Plugin(_) => Disposition::ForceApproval,
        }
    }

    fn requires_approval_by_default(&self) -> bool {
        matches!(self.service.as_ref(), Service::Plugin(_))
    }

    fn approval_metadata(&self) -> Option<Value> {
        let Service::Plugin(Some(access)) = self.service.as_ref() else {
            return None;
        };
        let label = if self.write() {
            "修改长期记忆"
        } else {
            "查询长期记忆"
        };
        Some(access.approval_metadata(self.name(), label))
    }

    fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        match self.service.as_ref() {
            Service::Builtin(_) => self.original.validate_arguments(params),
            Service::Plugin(_) => self.request(params).map(|_| ()),
        }
    }

    fn is_concurrent_safe(&self) -> bool {
        matches!(self.service.as_ref(), Service::Builtin(_)) && self.original.is_concurrent_safe()
    }

    async fn execute(&self, params: Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        match self.service.as_ref() {
            Service::Builtin(binding) => {
                let run = async {
                    if self.write() {
                        MemoryTool::write_builtin(params, ctx, Some((&self.host, binding))).await
                    } else {
                        MemoryRecallTool.execute(params, ctx).await
                    }
                };
                match self.host.while_builtin(binding, run).await {
                    Ok(result) => result,
                    Err(e) => Ok(ToolOutput::fail(
                        "内置记忆不可用",
                        format!("本轮记忆服务已失效，请开始新一轮对话。{e}"),
                    )),
                }
            }
            Service::Plugin(access) => tokio::select! {
                biased;
                () = task_cancelled(ctx) => Err(AppError::Cancelled("插件记忆".into())),
                output = self.call_plugin(access.as_ref(), params, ctx) => Ok(output),
            },
        }
    }
}

fn invalid() -> PluginError {
    PluginError::Invalid("记忆插件只能返回 text 或 error 文本".into())
}

fn response(result: Value, inject: bool) -> crate::plugins::Result<String> {
    let Value::Object(mut fields) = result else {
        return Err(invalid());
    };
    if fields.len() != 1 {
        return Err(invalid());
    }
    if let Some(Value::String(error)) = fields.remove("error") {
        if !error.trim().is_empty() {
            return Err(PluginError::Runtime(error));
        }
    }
    match fields.remove("text") {
        Some(Value::String(text)) if inject || !text.trim().is_empty() => Ok(text),
        _ => Err(invalid()),
    }
}

async fn invoke(
    host: &PluginManager,
    target: &ExtensionTarget,
    input: Value,
    context: ExtensionContext,
) -> crate::plugins::Result<String> {
    let inject = input["action"] == "inject";
    let output = host
        .invoke_extension(
            target,
            ExtensionCall::Provider(ProviderKind::Memory),
            input,
            context,
        )
        .await?;
    if !output.files.is_empty() {
        return Err(invalid());
    }
    response(output.result, inject)
}

fn render(text: &str, sub: bool) -> String {
    if sub && text.trim().is_empty() {
        return String::new();
    }
    // 每行独立引用，插件的标题、空行或伪装的模板标记都留在参考资料里。
    let mut block = String::new();
    for line in text.trim().lines() {
        block.push_str("> ");
        for c in line.chars() {
            if c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                block.push(' ');
            } else {
                block.push(c);
            }
        }
        block.push('\n');
    }
    crate::prompts::render_fragment(
        "记忆",
        &json!({
            "plugin": true,
            "memory_block": block.trim_end(),
            "readonly": sub,
            "has_history_tool": true,
            "has_title_only": !block.is_empty(),
        }),
    )
    .trim()
    .to_string()
}

/// 调用方在记忆已开启时调用并接入任务取消。每轮仅取当前目标，决不读取或持久化内置快照。
pub(crate) async fn plugin_memory_section(
    host: &PluginManager,
    binding: &ProviderBinding,
    scope: &ScopeContext,
    sub: bool,
) -> Result<String, AppError> {
    if binding.kind != ProviderKind::Memory {
        return Err(AppError::Agent(UNAVAILABLE.into()));
    }
    let target = binding
        .target()
        .map_err(|_| AppError::Agent(UNAVAILABLE.into()))?;
    let input = request::injection(&target.id, scope, sub);
    let text = invoke(host, &target, input, ExtensionContext::default())
        .await
        // 自动注入失败不把插件自由填写的错误或记忆正文带到日志、系统消息里。
        .map_err(|_| AppError::Agent("读取插件记忆失败，请检查本机插件设置。".into()))?;
    Ok(render(&text, sub))
}
