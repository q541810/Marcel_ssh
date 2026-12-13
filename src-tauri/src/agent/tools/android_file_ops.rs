//! The local tool names and policy stay identical to desktop. All content and
//! previews use the same Debian SFTP backend as the terminal's Files page.
use super::{file_ops, AgentTool, ToolContext, ToolOutput};
use crate::{agent::risk::Disposition, error::AppError};
use async_trait::async_trait;
use serde_json::Value;

pub type LocalReadFileTool = LocalFile<file_ops::ReadFileTool>;
pub type LocalListDirectoryTool = LocalFile<file_ops::ListDirectoryTool>;
pub type LocalWriteFileTool = LocalFile<file_ops::WriteFileTool>;
pub type LocalEditFileTool = LocalFile<file_ops::EditFileTool>;

pub struct LocalFile<T> {
    inner: T,
    name: String,
    description: String,
}
impl<T: AgentTool + Default> LocalFile<T> {
    pub fn new() -> Self {
        let inner = T::default();
        Self {
            name: format!("local_{}",inner.name()),
            description:format!("Work only in the bound Debian environment on this phone. Use absolute Linux paths. {}",
                inner.description().replace("remote server","Debian environment").replace("remote file","Debian file")),
            inner,
        }
    }
}

#[async_trait]
impl<T: AgentTool> AgentTool for LocalFile<T> {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn parameters_schema(&self) -> Value {
        self.inner.parameters_schema()
    }
    fn disposition(&self) -> Disposition {
        self.inner.disposition()
    }
    fn is_concurrent_safe(&self) -> bool {
        self.inner.is_concurrent_safe()
    }
    fn validate_arguments(&self, params: &Value) -> Result<(), String> {
        self.inner.validate_arguments(params)
    }
    async fn preview_write(
        &self,
        ctx: &ToolContext,
        params: &Value,
    ) -> Option<Result<Value, file_ops::EditPreviewError>> {
        if let Err(e) = ctx.validate_local_linux() {
            return Some(Err(file_ops::EditPreviewError {
                summary: self.name.clone(),
                message: e.to_string(),
            }));
        }
        self.inner.preview_write(ctx, params).await
    }
    async fn execute(&self, params: Value, ctx: &ToolContext) -> Result<ToolOutput, AppError> {
        ctx.validate_local_linux()?;
        let mut output = self.inner.execute(params, ctx).await?;
        if let Some(guest) = &ctx.linux {
            let meta = output.metadata.get_or_insert_with(|| serde_json::json!({}));
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("linux_id".into(), serde_json::json!(guest.id));
                obj.insert("linux_name".into(), serde_json::json!(guest.name));
            }
        }
        Ok(output)
    }
}
