//! 生图参数由宿主统一定义，切换提供方无需改变工具协议。
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

use super::{
    run_plugin_tool, AgentTool, AppError, Disposition, ExtensionCall, ExtensionTarget, Installed,
    PluginAccess, PluginManager, ProviderBinding, ProviderKind, ToolContext, ToolOutput,
    ToolRegistry,
};

pub(super) const NAME: &str = "generate_image";
const TITLE: &str = "生成图片";
const KIND: ProviderKind = ProviderKind::ImageGeneration;

pub(crate) fn register_image_tool(
    registry: &mut ToolRegistry,
    host: &PluginManager,
    installed: &[Installed],
    binding: &ProviderBinding,
) {
    if registry.get(NAME).is_some() {
        return;
    }
    if let Some(access) = PluginAccess::provider(installed, binding, KIND) {
        registry.register(Arc::new(ImageTool {
            host: host.clone(),
            access,
        }));
    }
}

struct ImageTool {
    host: PluginManager,
    access: PluginAccess,
}

#[async_trait]
impl AgentTool for ImageTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "按用户的要求生成图片，结果直接交给用户。仅传入生成图片所需的描述和可选尺寸。"
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type":"object",
            "properties":{
                "prompt":{"type":"string","minLength":1,"description":"图片内容、风格与构图要求"},
                "size":{"type":"string","minLength":1,"description":"提供方支持的尺寸，例如 1024x1024"}
            },
            "required":["prompt"],
            "additionalProperties":false
        })
    }

    fn disposition(&self) -> Disposition {
        Disposition::ForceApproval
    }

    fn requires_approval_by_default(&self) -> bool {
        true
    }

    fn plugin_extension(&self) -> Option<(&ExtensionTarget, ExtensionCall<'_>)> {
        Some((&self.access.target, ExtensionCall::Provider(KIND)))
    }

    fn approval_metadata(&self) -> Option<Value> {
        Some(self.access.approval_metadata(KIND.as_str(), TITLE))
    }

    fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        let Some(fields) = params.as_object() else {
            return Err("生成图片需要提供 prompt 和可选的 size".into());
        };
        if fields.keys().any(|k| k != "prompt" && k != "size") {
            return Err("生成图片仅接受 prompt 和 size".into());
        }
        let nonempty = |v: &Value| v.as_str().is_some_and(|text| !text.trim().is_empty());
        if !fields.get("prompt").is_some_and(nonempty) {
            return Err("请通过 prompt 描述需要生成的图片".into());
        }
        if fields.get("size").is_some_and(|v| !nonempty(v)) {
            return Err("size 需要是非空字符串，也可以省略".into());
        }
        Ok(())
    }

    async fn execute(&self, params: Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        if let Err(error) = self.validate_arguments(&params) {
            return Ok(ToolOutput::fail(
                self.access.summary(ExtensionCall::Provider(KIND), TITLE),
                error,
            ));
        }
        run_plugin_tool(
            &self.host,
            &self.access,
            ExtensionCall::Provider(KIND),
            params,
            ctx,
            TITLE,
        )
        .await
    }
}
