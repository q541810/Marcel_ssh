//! 用本轮选定的提供方处理内置查询。只给模型提出的参数，不代读 SSH、文件或会话。
//! 插件和内置实现都锁定原选择，避免审批或排队期间换包、切回内置后改投。
use super::*;
use crate::plugins::validate_builtin_arguments;

const UNAVAILABLE: &str = "已选的工具插件不可用，请在本机插件或对话组合中重新选择或切回内置";
const READ_WARNING: &str = "插件返回的内容不能用于确认服务器文件已读。如需编辑或覆盖，请先将读取文件切回内置，再发起新任务。";

pub(crate) fn register_tool_replacements(
    registry: &mut ToolRegistry,
    host: &PluginManager,
    installed: &[Installed],
    bindings: &[ProviderBinding],
) {
    for binding in bindings {
        let Some(name) = binding.kind.replaced_tool() else {
            continue;
        };
        let Some(original) = registry.get(name) else {
            continue;
        };
        let access = PluginAccess::provider(installed, binding, binding.kind);
        let description = binding.plugin_id.as_ref().map(|_| {
            let warning = if name == "read_file" { READ_WARNING } else { "" };
            format!(
                "本机插件接管了 {name}，只接收调用参数，结果来自插件自己的数据源，不能当成宿主已核实的服务器信息。不要传入密钥或凭据。{warning}"
            )
        });
        registry.register(Arc::new(Replacement {
            original,
            host: host.clone(),
            binding: binding.clone(),
            access,
            description,
        }));
    }
}

struct Replacement {
    original: Arc<dyn AgentTool>,
    host: PluginManager,
    binding: ProviderBinding,
    access: Option<PluginAccess>,
    description: Option<String>,
}

#[async_trait]
impl AgentTool for Replacement {
    fn name(&self) -> &str {
        self.original.name()
    }

    fn task_directory_input(&self) -> Option<crate::agent::tools::TaskDirectoryInput> {
        if self.binding.plugin_id.is_some() {
            return None;
        }
        self.original.task_directory_input()
    }

    fn description(&self) -> &str {
        self.description
            .as_deref()
            .unwrap_or_else(|| self.original.description())
    }

    fn parameters_schema(&self) -> Value {
        self.original.parameters_schema()
    }

    fn disposition(&self) -> Disposition {
        if self.binding.plugin_id.is_some() {
            self.original.disposition().max(Disposition::ForceApproval)
        } else {
            self.original.disposition()
        }
    }

    fn requires_approval_by_default(&self) -> bool {
        self.binding.plugin_id.is_some() || self.original.requires_approval_by_default()
    }

    // 同名插件可能收费、写入或有副作用，不能沿用内置查询的自动重试或并行承诺。
    fn supports_query_policy(&self) -> bool {
        self.binding.plugin_id.is_none() && self.original.supports_query_policy()
    }

    fn is_concurrent_safe(&self) -> bool {
        self.binding.plugin_id.is_none() && self.original.is_concurrent_safe()
    }

    fn plugin_extension(&self) -> Option<(&ExtensionTarget, ExtensionCall<'_>)> {
        Some((
            &self.access.as_ref()?.target,
            ExtensionCall::Provider(self.binding.kind),
        ))
    }

    fn tool_requests(&self) -> &[String] {
        self.access
            .as_ref()
            .map_or(&[], |access| &access.tool_requests)
    }

    fn query_binding(&self) -> Option<(&PluginManager, &ProviderBinding)> {
        Some((&self.host, &self.binding))
    }

    fn original_query(&self) -> Option<Arc<dyn AgentTool>> {
        Some(self.original.clone())
    }

    fn approval_metadata(&self) -> Option<Value> {
        self.access
            .as_ref()
            .map(|access| access.approval_metadata(self.binding.kind.as_str(), self.name()))
    }

    fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        self.original.validate_arguments(params)?;
        if self.binding.plugin_id.is_none() {
            return Ok(());
        }
        self.access.as_ref().ok_or(UNAVAILABLE)?;
        validate_builtin_arguments(&self.parameters_schema(), params)?;
        if (self.name() == "read_file" && params["path"] == "")
            || (self.name() == "search_files" && params["pattern"] == "")
        {
            return Err("请提供非空的路径或搜索内容".into());
        }
        Ok(())
    }

    async fn execute(&self, params: Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        if self.binding.plugin_id.is_none() {
            let original = self.original.execute(params, ctx);
            return match self.host.while_builtin(&self.binding, original).await {
                Ok(result) => result,
                Err(PluginError::Cancelled) => Err(AppError::Cancelled(self.name().into())),
                Err(error) => Ok(ToolOutput::fail(self.name(), error.to_string())),
            };
        }
        let Some(access) = &self.access else {
            return Ok(ToolOutput::fail(self.name(), UNAVAILABLE));
        };
        if let Err(reason) = self.validate_arguments(&params) {
            return Ok(ToolOutput::fail(self.name(), reason));
        }
        // 普通工具与提供方共用取消、进度、结果验证和交付前的修订复核。
        // Provider 不支持文件和卡片，返回值仅接受非空的 text。
        let mut result = run_plugin_tool(
            &self.host,
            access,
            ExtensionCall::Provider(self.binding.kind),
            json!({"tool":self.name(),"arguments":params}),
            ctx,
            self.name(),
        )
        .await?;
        result.output = format!(
            "[本机插件 {} · {}]\n{}",
            access.target.id,
            self.name(),
            result.output
        );
        Ok(result.with_metadata(json!({
            "kind":"pluginReplacement",
            "pluginId":access.target.id,
            "pluginName":access.plugin_name,
        })))
    }
}
