//! 插件只能借用本轮允许的查询，不能调用命令或写入工具。执行和分享分别审批。
//! 不使用模型的调用 ID、不写对话记录、不记为已读、不向内层下发回调或工作文件。
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{json, Value};
use tauri::Manager;

use super::{
    set_task_status, AgentMode, AgentTool, PathWrite, ToolCall, ToolContext, ToolDispatcher,
};
use crate::agent::{
    hooks::{tool::execution::projection as project_text, visible::shareable},
    task::AgentStatus,
    tools::{
        plugin::{plugin_tool_name, PluginAccess},
        plugin_web::{builtin_choice, WebRequest},
        task_cancelled,
    },
};
use crate::config::{keychain::WebCredentials, settings::ExperimentalSettings};
use crate::plugins::{
    validate_builtin_arguments, ExchangeReceipt, ExtensionCall, ExtensionContext, PluginError,
    PluginManager, ProviderKind, Result, ToolInvoker,
};

#[path = "nested_projection.rs"]
mod projection;

fn unavailable() -> PluginError {
    PluginError::Denied("当前任务不允许此工具请求，或插件、权限与工具选择已变化".into())
}

fn invalid() -> PluginError {
    PluginError::Denied("插件申请的工具参数不符合声明，或包含不可转交的内容".into())
}

impl ToolDispatcher {
    pub(super) fn nested_invoker(
        self: &Arc<Self>,
        ctx: &ToolContext,
        source: &Arc<dyn AgentTool>,
    ) -> Option<ToolInvoker> {
        if self.mode == AgentMode::Plan || ctx.local_side || source.tool_requests().is_empty() {
            return None;
        }
        let (_, call) = source.plugin_extension()?;
        match call {
            ExtensionCall::Tool(_) => {}
            ExtensionCall::Provider(kind) if kind.replaced_tool() == Some(source.name()) => {}
            _ => return None,
        }
        let dispatcher = self.clone();
        let source = source.clone();
        let mut ctx = ctx.clone();
        ctx.invoke_tool = None;
        ctx.task_target = None;
        ctx.dispatch_approved = false;
        ctx.event_name = None;
        ctx.tool_call_id = None;
        Some(Arc::new(move |name, arguments, restore| {
            let dispatcher = dispatcher.clone();
            let source = source.clone();
            let ctx = ctx.clone();
            Box::pin(async move {
                let request =
                    dispatcher.nested_request(&ctx, source.as_ref(), &name, arguments, restore);
                tokio::select! {
                    biased;
                    () = task_cancelled(&ctx) => Err(PluginError::Cancelled),
                    result = dispatcher.hooks.guard_controls(Box::pin(request)) => result.map_err(|_| unavailable())?,
                }
            })
        }))
    }

    async fn nested_request(
        &self,
        ctx: &ToolContext,
        source: &dyn AgentTool,
        name: &str,
        arguments: Value,
        restore: BoxFuture<'_, Result<()>>,
    ) -> Result<Value> {
        let (requester, origin) = source.plugin_extension().ok_or_else(unavailable)?;
        if !source.tool_requests().iter().any(|allowed| allowed == name)
            || !self.hooks.allows_tool(source.name())
            || !valid_argument_text(&arguments)
        {
            return Err(invalid());
        }
        let custom = name.strip_prefix("plugin:").and_then(|s| s.split_once(':'));
        let call = ToolCall {
            id: uuid::Uuid::new_v4().to_string(),
            name: custom.map_or_else(|| name.to_owned(), |(id, tool)| plugin_tool_name(id, tool)),
            arguments,
        };
        ctx.verify_task_context().await.map_err(|_| unavailable())?;
        // 嵌套查询只能调用原查询或明确可分享的插件工具；不能把目录注入第三方工具。
        // 审批、路径规则与实际读取必须看到同一份解析后的参数。
        let mut nested = ctx.clone();
        let mut call = call;
        if custom.is_none() {
            if let Some(directory) = ctx.task_context.as_ref().and_then(|s| s.directory()) {
                let original = self.registry.get(name).and_then(|t| t.original_query());
                if let Some(input) = original.and_then(|t| t.task_directory_input()) {
                    if let Some((effective, target)) =
                        super::task_directory::apply_directory(&call, input, directory)
                            .map_err(|_| invalid())?
                    {
                        call = effective;
                        nested.task_target = Some(Arc::new(target));
                    }
                }
            }
        }
        let ctx = &nested;
        let facts = self.resolve_call(&call, ctx).map_err(|_| unavailable())?;
        let tool = facts.tool.as_ref();
        if facts
            .semantics
            .is_some_and(|s| s.command_arg.is_some() || s.preview_before_approval)
            || facts.path_write != PathWrite::None
            || tool.command_host().is_some()
        {
            return Err(unavailable());
        }
        self.run_entry_prechecks(
            &call,
            tool,
            ctx,
            facts.path,
            facts.path_write,
            facts.plan.effective_disposition,
        )
        .await
        .map_err(|_| invalid())?;
        let app_host = ctx
            .app_handle
            .try_state::<PluginManager>()
            .ok_or_else(unavailable)?;
        let host = tool
            .shared_tool_host()
            .or_else(|| tool.query_binding().map(|(h, _)| h))
            .unwrap_or(&app_host);
        let mut query = Query {
            dispatcher: self,
            ctx,
            source,
            name,
            call: &call,
            target: tool,
            host,
            original: None,
            web: None,
        };
        if let Some((id, tool_id)) = custom {
            let Some((target, ExtensionCall::Tool(actual))) = tool.plugin_extension() else {
                return Err(unavailable());
            };
            if id == requester.id
                || id != target.id
                || tool_id != actual
                || tool.shared_tool_host().is_none()
            {
                return Err(unavailable());
            }
            return host
                .while_tool(target, actual, Box::pin(query.run(restore)))
                .await?;
        }
        validate_builtin_arguments(&tool.parameters_schema(), &call.arguments)
            .map_err(|_| invalid())?;
        if name == "job_list" && tool.plugin_extension().is_none() {
            return query.run(restore).await;
        }
        let (_, binding) = tool.query_binding().ok_or_else(unavailable)?;
        match (binding.kind, name) {
            (ProviderKind::WebSearch, "web_search") | (ProviderKind::WebFetch, "http_get") => {
                if binding.plugin_id.as_deref() == Some(requester.id.as_str()) {
                    return Err(unavailable());
                }
                query.web = Some(WebGuard::new(self, binding, &call.arguments).await?);
            }
            (kind, _) if kind.replaced_tool() == Some(name) => {
                if binding.plugin_id.is_some()
                    && !(matches!(origin, ExtensionCall::Provider(k) if k == kind)
                        && binding.plugin_id.as_ref() == Some(&requester.id)
                        && binding.revision.as_ref() == Some(&requester.revision)
                        && requester.selection.as_ref() == Some(&binding.selection))
                {
                    return Err(unavailable());
                }
                query.original = Some(tool.original_query().ok_or_else(unavailable)?);
            }
            _ => return Err(unavailable()),
        }
        // 监视整段用户等待，包括分享确认。另一进程切换时在执行前和交付前另行复核。
        let work = async {
            if let Some(web) = &query.web {
                tokio::select! {
                    biased;
                    () = web.credentials.invalidated() => Err(unavailable()),
                    result = Box::pin(query.run(restore)) => result,
                }
            } else {
                query.run(restore).await
            }
        };
        if binding.plugin_id.is_some() {
            host.while_provider(binding, None, Box::pin(work)).await?
        } else {
            host.while_builtin(binding, Box::pin(work)).await?
        }
    }
}

struct Query<'a> {
    dispatcher: &'a ToolDispatcher,
    ctx: &'a ToolContext,
    source: &'a dyn AgentTool,
    name: &'a str,
    call: &'a ToolCall,
    target: &'a dyn AgentTool,
    host: &'a PluginManager,
    original: Option<Arc<dyn AgentTool>>,
    web: Option<WebGuard>,
}

impl Query<'_> {
    /// 权限、来源与工具指向在同一个任务里也可能失效。只接受旧修订，不重新查找实现。
    async fn verify(&self) -> Result<()> {
        self.ctx
            .verify_task_context()
            .await
            .map_err(|_| unavailable())?;
        let dispatcher = self.dispatcher;
        if !dispatcher
            .state
            .agent_tasks
            .read()
            .get(&dispatcher.task_id)
            .is_some_and(|t| {
                t.parent_task_id.is_none()
                    && t.status.is_running()
                    && t.mode != AgentMode::Plan
                    && t.session_id == self.ctx.session_id
                    && self.ctx.conversation_id.as_ref() == Some(&t.conversation_id)
                    && self.ctx.task_id.as_ref() == Some(&dispatcher.task_id)
            })
        {
            return Err(PluginError::Cancelled);
        }
        if !dispatcher.hooks.allows_tool(self.source.name())
            || !dispatcher.hooks.allows_tool(self.target.name())
        {
            return Err(unavailable());
        }
        let (source, call) = self.source.plugin_extension().ok_or_else(unavailable)?;
        self.host.verify_extension_target(source, call).await?;
        if let Some((target, call)) = self.target.plugin_extension() {
            if self.original.is_none() {
                self.host.check_tool_path(&source.id, target).await?;
            }
            self.host.verify_extension_target(target, call).await?;
        }
        if let Some((_, binding)) = self
            .target
            .query_binding()
            .filter(|(_, b)| b.plugin_id.is_none())
        {
            self.host
                .while_builtin(binding, std::future::ready(()))
                .await?;
        }
        if let Some(web) = &self.web {
            web.verify(dispatcher).await?;
        }
        Ok(())
    }

    async fn confirm(&self, preview: Option<&str>) -> Result<()> {
        let dispatcher = self.dispatcher;
        let (requester, _) = self.source.plugin_extension().ok_or_else(unavailable)?;
        let snapshot = self.source.approval_metadata().ok_or_else(unavailable)?;
        let mut metadata = json!({
            "kind":"workflowApproval","pluginId":requester.id,
            "action": if preview.is_some() { "toolShare" } else { "toolInvoke" },
            "auto":dispatcher.mode == AgentMode::Auto,"requester":snapshot,
        });
        if self.original.is_none() && self.target.plugin_extension().is_some() {
            let recipient = self.target.approval_metadata().ok_or_else(unavailable)?;
            metadata["recipient"] = PluginAccess::restricted_approval(recipient);
        }
        if let Some((label, _)) = self.web.as_ref().and_then(|w| w.builtin.as_ref()) {
            metadata["destination"] = json!(label);
        }
        let mut arguments = json!({
            "name":self.name, "argumentsJson": format!("{:#}", self.call.arguments),
        });
        if let Some(text) = preview {
            arguments["preview"] = json!(text);
        }
        if !set_task_status(
            &dispatcher.state,
            &dispatcher.task_id,
            AgentStatus::WaitingApproval,
        ) {
            return Err(PluginError::Cancelled);
        }
        let _restore = RestoreStatus(dispatcher);
        let answer = dispatcher
            .approval
            .request_approval(
                dispatcher.task_id.clone(),
                self.ctx.session_id.clone(),
                self.ctx.conversation_id.clone().ok_or_else(unavailable)?,
                uuid::Uuid::new_v4().to_string(),
                "plugin__workflow",
                arguments,
                super::Disposition::ForceApproval,
                None,
                Some(metadata),
                vec![],
            )
            .await;
        if !answer.approved {
            return Err(PluginError::Denied(
                "用户未同意本次工具请求，请勿自行重试".into(),
            ));
        }
        Ok(())
    }

    async fn verify_delivery(&self, receipts: &[ExchangeReceipt]) -> Result<()> {
        self.verify().await?;
        for receipt in receipts {
            receipt.verify().await?;
        }
        Ok(())
    }

    async fn web_result(
        &self,
        web: &WebGuard,
        receipts: &mut Vec<ExchangeReceipt>,
    ) -> Result<(bool, Option<String>)> {
        let mut lines = vec![];
        for request in &web.requests {
            self.verify().await?;
            let data = if web.builtin.is_some() {
                let Ok(data) = request
                    .confirmed_query(
                        &web.settings,
                        &self.dispatcher.state.config_dir,
                        &web.credentials,
                    )
                    .await
                else {
                    return Ok((false, None));
                };
                data
            } else {
                let (target, call) = self.target.plugin_extension().ok_or_else(unavailable)?;
                let output = self
                    .host
                    .invoke_extension_checked(
                        target,
                        call,
                        request.parameters(),
                        ExtensionContext::default(),
                        Some(Box::pin(self.verify())),
                    )
                    .await?;
                receipts.extend(output.receipt);
                if !output.files.is_empty() {
                    return Err(unavailable());
                }
                request
                    .plugin_metadata(output.result)
                    .ok_or_else(unavailable)?
            };
            if let Some(text) = project_text(self.name, &data, false) {
                lines.push(text);
            }
        }
        Ok((true, (!lines.is_empty()).then(|| lines.join("\n\n"))))
    }

    async fn run(&self, restore: BoxFuture<'_, Result<()>>) -> Result<Value> {
        self.verify().await?;
        self.confirm(None).await?;
        self.verify().await?;
        let d = self.dispatcher;
        if d.hooks.checks_tools() {
            d.hooks
                .check_approved_tool(&d.registry, self.call, None)
                .await
                .map_err(|_| unavailable())?;
            self.verify().await?;
        }
        let mut ctx = self.ctx.clone();
        ctx.dispatch_approved = true;
        let actual = self.original.as_deref().unwrap_or(self.target);
        let mut receipts = Vec::new();
        let (success, text) = if let Some(web) = &self.web {
            self.web_result(web, &mut receipts).await?
        } else if let Some(host) = actual.shared_tool_host() {
            let (target, call) = actual.plugin_extension().ok_or_else(unavailable)?;
            let output = host
                .invoke_extension_checked(
                    target,
                    call,
                    json!({"arguments":self.call.arguments}),
                    ExtensionContext {
                        nested: true,
                        ..Default::default()
                    },
                    Some(Box::pin(self.verify())),
                )
                .await?;
            receipts.extend(output.receipt);
            let value = output.result;
            let text = if output.files.is_empty() {
                projection::public_result(&value)
            } else {
                None
            };
            (true, text)
        } else {
            match actual.execute(self.call.arguments.clone(), &ctx).await {
                Ok(output) if output.success => (true, projection::project(self.name, &output)),
                _ => (false, None),
            }
        };
        d.hooks.after_tool(&self.call.name, success);
        self.verify_delivery(&receipts).await?;
        if let Some(preview) = &text {
            self.confirm(Some(preview)).await?;
            self.verify_delivery(&receipts).await?;
        }
        // 等待实例空位期间保持被调用方、账号与用户所选服务的撤权监听。
        restore.await?;
        self.verify_delivery(&receipts).await?;
        Ok(json!({"success":text.is_some(),"text":text.unwrap_or_default()}))
    }
}

/// 上游撤权或任务停止会直接丢弃正在等待的 future。交互队列自行注销请求，
/// 本守卫只归还仍由这次请求占用的状态，不复活已停止的任务。
struct RestoreStatus<'a>(&'a ToolDispatcher);

impl Drop for RestoreStatus<'_> {
    fn drop(&mut self) {
        let mut tasks = self.0.state.agent_tasks.write();
        if let Some(task) = tasks
            .get_mut(&self.0.task_id)
            .filter(|t| t.status == AgentStatus::WaitingApproval)
        {
            task.transition_to(AgentStatus::Executing);
        }
    }
}

fn valid_argument_text(value: &Value) -> bool {
    use crate::plugins::valid_label;
    let safe = |s: &str| {
        shareable(s)
            && s.split(['\r', '\n', '\t'])
                .all(|line| line.trim().is_empty() || valid_label(line))
    };
    match value {
        Value::String(s) => safe(s),
        Value::Array(items) => items.iter().all(valid_argument_text),
        Value::Object(fields) => fields
            .iter()
            .all(|(key, v)| safe(key) && shareable(&format!("{key}:")) && valid_argument_text(v)),
        _ => true,
    }
}

struct WebGuard {
    kind: ProviderKind,
    builtin: Option<(String, Value)>,
    requests: Vec<WebRequest>,
    settings: ExperimentalSettings,
    credentials: WebCredentials,
}

impl WebGuard {
    async fn new(
        d: &ToolDispatcher,
        binding: &crate::plugins::ProviderBinding,
        arguments: &Value,
    ) -> Result<Self> {
        let settings = d.state.settings.read().await.experimental_settings.clone();
        let requests = WebRequest::for_tool(binding.kind, arguments)?;
        let builtin = binding
            .plugin_id
            .is_none()
            .then(|| builtin_choice(binding.kind, &settings))
            .transpose()?;
        let credentials = WebRequest::credentials(binding, &settings);
        Ok(Self {
            kind: binding.kind,
            builtin,
            requests,
            settings,
            credentials,
        })
    }

    async fn verify(&self, d: &ToolDispatcher) -> Result<()> {
        let settings = &d.state.settings.read().await.experimental_settings;
        if !(match self.kind {
            ProviderKind::WebSearch => settings.enable_web_search,
            ProviderKind::WebFetch => settings.enable_http_fetch,
            _ => false,
        }) {
            return Err(unavailable());
        }
        if let Some(approved) = &self.builtin {
            if &builtin_choice(self.kind, settings)? != approved {
                return Err(unavailable());
            }
        }
        self.credentials.verify().map_err(|_| unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_web_forms_validate_whole_batch_and_only_project_public_fields() {
        let fetch = |args: Value| WebRequest::for_tool(ProviderKind::WebFetch, &args);
        for args in [
            json!({}),
            json!({"url":"https://example.com/path","urls":["https://example.com/"]}),
            json!({"urls":["https://example.com/", "http://127.0.0.1/"]}),
            json!({"url":"https://example.com/path?access_token=fixture"}),
            json!({"url":"http://example.com#access_token=fixture"}),
            json!({"url":"http://user:fixture@example.com/"}),
        ] {
            assert!(fetch(args).is_err());
        }
        let pages =
            fetch(json!({"urls":["https://example.com/one","https://example.com/two"]})).unwrap();
        assert_eq!(pages.len(), 2);
        let meta = pages[0]
            .plugin_metadata(
                json!({"title":"站点","text":"不可分享的完整页面内容，公开标题可用。".repeat(20)}),
            )
            .unwrap();
        let text = project_text("http_get", &meta, false).unwrap();
        assert!(
            text.contains("站点") && !text.contains("example.com") && !text.contains("完整页面")
        );
        let search = WebRequest::for_tool(
            ProviderKind::WebSearch,
            &json!({"query":"测试","max_results":2}),
        )
        .unwrap();
        assert_eq!(search[0].parameters(), json!({"query":"测试","count":2}));
        let meta = search[0]
            .plugin_metadata(
                json!({"results":[{"title":"标题","snippet":"简介","url":"https://example.com/"}]}),
            )
            .unwrap();
        assert_eq!(
            project_text("web_search", &meta, false).unwrap(),
            "标题\n简介"
        );
    }

    #[test]
    fn nested_arguments_never_preview_structured_credentials_or_hidden_markup() {
        assert!(valid_argument_text(
            &json!({"path":"/var/log/app.log","pattern":"错误"})
        ));
        for value in [
            json!({"filters":[{"password":"fixture"}]}),
            json!({"path":"https://example.com/?token=fixture"}),
            json!({"pattern":"-----BEGIN OPENSSH PRIVATE KEY-----"}),
            json!({"pattern":"a\u{202e}b"}),
        ] {
            assert!(!valid_argument_text(&value));
        }
    }
}
