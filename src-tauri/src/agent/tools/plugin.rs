//! 从本次任务的插件快照注册工具。名称可跨版本沿用，授权和执行则绑定同一修订。
mod card;
mod image;
mod output;
mod replacement;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{AgentTool, ToolContext, ToolOutput, ToolRegistry};
use crate::agent::risk::Disposition;
use crate::error::AppError;
use crate::plugins::{
    ExtensionCall, ExtensionContext, ExtensionTarget, Installed, PluginError, PluginHandoff,
    PluginManager, PluginTool, Progress, ProviderBinding, ProviderKind, FILES_READ, FILES_WRITE,
    STORAGE_LOCAL,
};

pub(crate) use image::register_image_tool;
pub(crate) use output::{discard_cancelled_artifacts, prepare_images, PendingPublication};
pub(crate) use replacement::register_tool_replacements;

const PREFIX: &str = "plugin__";

/// 兼容模型工具名的 64 字节限制。截断和替换会合并不同标识，后缀始终取完整原始标识。
pub(crate) fn plugin_tool_name(plugin_id: &str, tool_id: &str) -> String {
    fn slug(id: &str, max: usize) -> String {
        id.chars()
            .take(max)
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect()
    }
    let digest = Sha256::new()
        .chain_update(plugin_id)
        .chain_update([0])
        .chain_update(tool_id)
        .finalize();
    let hash = format!("{digest:x}");
    format!(
        "{PREFIX}{}__{}__{:.16}",
        slug(plugin_id, 16),
        slug(tool_id, 20),
        hash
    )
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct GrantedRoute {
    method: String,
    endpoint: String,
    use_account: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    query_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_keys: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    header_keys: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cookies: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<String>,
}

impl GrantedRoute {
    /// WebSocket 以 GET 握手，但后续可以发送消息。路径、查询参数和自定义头也能携带数据。
    fn file_destination(&self) -> (&str, bool, bool) {
        let sends_body = self.method != "GET" || self.stream.as_deref() == Some("websocket");
        let sends_parameters = !self.query_keys.is_empty()
            || self.path_keys.as_ref().is_some_and(|keys| !keys.is_empty())
            || self
                .header_keys
                .as_ref()
                .is_some_and(|keys| !keys.is_empty());
        (&self.endpoint, sends_body, sends_parameters)
    }
}

/// 不保留账号、设置、旧版本清单。审批只描述已授予本修订的能力。
pub(crate) struct PluginAccess {
    pub(crate) target: ExtensionTarget,
    plugin_name: String,
    version: String,
    routes: Vec<GrantedRoute>,
    service_requests: Vec<String>,
    tool_requests: Vec<String>,
    shares_output: bool,
    storage: bool,
    files_read: bool,
    files_write: bool,
    handoff: PluginHandoff,
}

impl From<&Installed> for PluginAccess {
    fn from(item: &Installed) -> Self {
        let granted = |key: &str| item.grants.iter().any(|grant| grant == key);
        let routes = item
            .manifest
            .services
            .iter()
            .flat_map(|s| &s.routes)
            .filter(|r| granted(&r.permission()))
            .map(|r| GrantedRoute {
                method: r.method.clone(),
                endpoint: r.endpoint.clone(),
                use_account: r.use_account,
                query_keys: r.query_keys.clone(),
                path_keys: r.path_keys.clone(),
                header_keys: r.header_keys.clone(),
                body_format: r.body_format.clone(),
                cookies: r.cookies,
                stream: r.stream.clone(),
            })
            .collect();
        Self {
            target: ExtensionTarget::from(item),
            plugin_name: item.manifest.name.clone(),
            version: item.manifest.version.clone(),
            routes,
            service_requests: item
                .manifest
                .services
                .iter()
                .flat_map(|s| &s.host_operations)
                .filter(|op| granted(&format!("invoke:{op}")))
                .cloned()
                .collect(),
            tool_requests: item
                .manifest
                .services
                .iter()
                .flat_map(|s| &s.call_tools)
                .filter(|name| granted(&format!("invoke:tool.{name}")))
                .cloned()
                .collect(),
            shares_output: item
                .manifest
                .services
                .as_ref()
                .is_some_and(|s| s.share_output)
                && granted("output.share"),
            storage: granted(STORAGE_LOCAL),
            files_read: granted(FILES_READ),
            files_write: granted(FILES_WRITE),
            handoff: PluginHandoff::for_plugin(item),
        }
    }
}

impl PluginAccess {
    /// 只接受与选择记录同一修订的服务，不能按同名新包重绑。
    pub(crate) fn provider(
        installed: &[Installed],
        binding: &ProviderBinding,
        kind: ProviderKind,
    ) -> Option<Self> {
        if binding.kind != kind {
            return None;
        }
        let target = binding.target().ok()?;
        let item = installed.iter().find(|item| {
            item.manifest.id == target.id
                && item.revision == target.revision
                && item.provider_authorized(kind)
                && item.manifest.check_grants(&item.grants).is_ok()
        })?;
        let mut access = Self::from(item);
        access.target = target;
        // 同一插件可以兼任工具和提供方。只有前者能从工具步骤主动申请宿主服务。
        access.service_requests.clear();
        if kind.replaced_tool().is_none() {
            access.tool_requests.clear();
        }
        if kind != ProviderKind::ImageGeneration {
            access.files_read = false;
            access.files_write = false;
            if access.handoff == PluginHandoff::Files {
                access.handoff = PluginHandoff::Data;
            }
        }
        Some(access)
    }

    pub(crate) fn can_write_files(&self) -> bool {
        self.files_write
    }

    /// 订阅者和被其他工具调用的插件没有主动申请能力，也不能读写本次工作文件。
    pub(crate) fn hook_approval(item: &Installed, event: &str, name: &str) -> Value {
        Self::restricted_approval(Self::from(item).approval_metadata(event, name))
    }

    pub(crate) fn restricted_approval(mut metadata: Value) -> Value {
        if let Some(fields) = metadata.as_object_mut() {
            fields.remove("toolRequests");
            fields.remove("serviceRequests");
            fields.insert("filesRead".into(), json!(false));
            fields.insert("filesWrite".into(), json!(false));
            if fields.get("handoff") == Some(&json!(PluginHandoff::Files)) {
                fields.insert("handoff".into(), json!(PluginHandoff::Data));
            }
        }
        metadata
    }

    pub(crate) fn approval_metadata(&self, tool_id: &str, tool_name: &str) -> Value {
        let mut metadata = json!({
            "kind":"pluginApproval",
            "pluginId":self.target.id,
            "pluginName":self.plugin_name,
            "pluginVersion":self.version,
            "toolId":tool_id,
            "toolName":tool_name,
            "routes":self.routes,
            "storage":self.storage,
            "filesRead":self.files_read,
            "filesWrite":self.files_write,
        });
        if self.handoff != PluginHandoff::None {
            metadata["handoff"] = json!(self.handoff);
        }
        if !self.service_requests.is_empty() {
            metadata["serviceRequests"] = json!(self.service_requests);
        }
        if !self.tool_requests.is_empty() {
            metadata["toolRequests"] = json!(self.tool_requests);
        }
        metadata
    }

    fn summary(&self, call: ExtensionCall<'_>, tool_name: &str) -> String {
        // 服务的操作名已是卡片标题。自定义工具的注册名不可读，另附人类可读的操作名。
        if matches!(call, ExtensionCall::Provider(_)) {
            self.plugin_name.clone()
        } else {
            format!("{} · {tool_name}", self.plugin_name)
        }
    }

    /// 系统选择器和审批页使用同一份已授权路由，不能让工具参数指定文件接收方。
    fn file_recipient(&self, tool_name: &str) -> Option<crate::plugins::FileRecipient> {
        self.files_read.then(|| {
            crate::plugins::FileRecipient::new(
                &self.target.id,
                &self.plugin_name,
                tool_name,
                self.handoff,
                self.routes.iter().map(GrantedRoute::file_destination),
            )
        })
    }
}

pub(crate) fn register_plugin_tools(
    registry: &mut ToolRegistry,
    host: &PluginManager,
    installed: &[Installed],
) {
    for item in installed {
        let Some(services) = &item.manifest.services else {
            continue;
        };
        if services.tools.is_empty()
            || !item.services_available()
            || item.manifest.check_grants(&item.grants).is_err()
        {
            continue;
        }
        let access = Arc::new(PluginAccess::from(item));
        for tool in &services.tools {
            if !item.grants.contains(&tool.permission()) {
                continue;
            }
            let name = plugin_tool_name(&item.manifest.id, &tool.id);
            if registry.get(&name).is_some() {
                continue;
            }
            registry.register(Arc::new(AgentPluginTool {
                host: host.clone(),
                access: access.clone(),
                spec: tool.clone(),
                name,
            }));
        }
    }
}

struct AgentPluginTool {
    host: PluginManager,
    access: Arc<PluginAccess>,
    spec: PluginTool,
    name: String,
}

#[async_trait]
impl AgentTool for AgentPluginTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.spec.description
    }

    fn parameters_schema(&self) -> Value {
        self.spec.parameters.clone()
    }

    fn disposition(&self) -> Disposition {
        Disposition::ForceApproval
    }

    fn requires_approval_by_default(&self) -> bool {
        true
    }

    fn plugin_extension(&self) -> Option<(&ExtensionTarget, ExtensionCall<'_>)> {
        Some((&self.access.target, ExtensionCall::Tool(&self.spec.id)))
    }

    fn tool_requests(&self) -> &[String] {
        &self.access.tool_requests
    }

    fn shared_tool_host(&self) -> Option<&PluginManager> {
        self.access.shares_output.then_some(&self.host)
    }

    fn approval_metadata(&self) -> Option<Value> {
        Some(
            self.access
                .approval_metadata(&self.spec.id, &self.spec.name),
        )
    }

    fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        self.spec.validate_arguments(params)
    }

    async fn execute(&self, params: Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        run_plugin_tool(
            &self.host,
            &self.access,
            ExtensionCall::Tool(&self.spec.id),
            Value::Object(serde_json::Map::from_iter([("arguments".into(), params)])),
            ctx,
            &self.spec.name,
        )
        .await
    }
}

/// 每条进度都是独立的一行，前缀和百分比由宿主生成。插件不能另起一行冒充宿主消息。
fn progress_line(progress: Progress) -> String {
    let percent = match progress.percent {
        Some(p @ 0..=100) => format!(" {p}%"),
        _ => String::new(),
    };
    if crate::plugins::valid_label(&progress.message) {
        format!("插件进度{percent} · {}\n", progress.message.trim())
    } else {
        format!("插件进度{percent}\n")
    }
}

pub(crate) fn extension_context(ctx: &ToolContext) -> ExtensionContext {
    context_with_title(ctx, None)
}

fn context_with_title(ctx: &ToolContext, title: Option<&str>) -> ExtensionContext {
    let mut context = ExtensionContext::default();
    if let (Some(event), Some(call)) = (ctx.event_name.clone(), ctx.tool_call_id.clone()) {
        let app = ctx.app_handle.clone();
        // 模型发起调用时只有不透明的工具名。即使插件尚未汇报进度，也能辨认正在等待谁。
        if let Some(title) = title {
            crate::command_exec::emit_tool_output(
                &app,
                &event,
                &call,
                &format!("正在调用插件 {title}\n"),
            );
        }
        context.progress = Some(Arc::new(move |progress| {
            crate::command_exec::emit_tool_output(&app, &event, &call, &progress_line(progress));
        }));
    }
    context
}

/// 只有系统选择器返回的取消代表用户拒绝交出文件。任务停止和插件撤权由外层处理。
fn file_selection_error(error: PluginError) -> PluginError {
    match error {
        PluginError::Cancelled => PluginError::Denied("用户已取消选择文件，请勿自行重试".into()),
        error => error,
    }
}

async fn run_plugin_tool(
    host: &PluginManager,
    access: &PluginAccess,
    call: ExtensionCall<'_>,
    input: Value,
    ctx: &ToolContext,
    tool_name: &str,
) -> Result<ToolOutput, AppError> {
    let summary = access.summary(call, tool_name);
    let run = async {
        let mut context = context_with_title(ctx, Some(&summary));
        context.invoke_tool = ctx.invoke_tool.clone();
        if let Some(recipient) = access.file_recipient(tool_name) {
            let app = ctx.app_handle.clone();
            let picker_host = host.clone();
            context.pick = Some(Arc::new(move || {
                let selection =
                    crate::plugins::pick_file(app.clone(), picker_host.clone(), recipient.clone());
                Box::pin(async move { selection.await.map_err(file_selection_error) })
            }));
        }
        let response = host
            .invoke_extension(&access.target, call, input, context)
            .await?;
        output::deliver(
            host,
            response,
            &summary,
            match call {
                ExtensionCall::Tool(id) => Some((&access.target, id)),
                _ => None,
            },
            host.verify_extension_target(&access.target, call),
        )
        .await
    };
    tokio::select! {
        biased;
        () = super::task_cancelled(ctx) => Err(AppError::Cancelled("插件工具".into())),
        result = run => match result {
            Ok(output) => Ok(output),
            Err(PluginError::Cancelled) => Err(AppError::Cancelled("插件工具".into())),
            Err(PluginError::Conflict) => Ok(ToolOutput::fail(summary, "插件、授权或所选文件已更改，请用户检查后重新发送消息。")),
            Err(error) => Ok(ToolOutput::fail(summary, error.to_string())),
        },
    }
}
