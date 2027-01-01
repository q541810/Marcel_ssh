//! 由用户在指定主对话中确认一次搜索、读取或生图。服务和目标均由宿主决定。
//! 提交前后核对发起方、服务选择及本机配置，不能将确认转用于另一请求或目标。
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::State;
use tokio::sync::broadcast::error::RecvError;

use crate::agent::tools::{
    deepseek_api,
    plugin::{prepare_images, PendingPublication, PluginAccess},
    plugin_web::WebRequest,
};
use crate::config::keychain::WebCredentials;
use crate::config::settings::{
    ExperimentalSettings, HttpFetchMode, WebSearchApiProvider, WebSearchEndpoint, WebSearchMode,
};
use crate::data::DataSourceId;
use crate::error::AppError;
use crate::plugins::{
    ExtensionCall, ExtensionContext, Installed, PluginArtifact, PluginError, PluginManager,
    ProviderBinding, ProviderKind, Result, FILES_WRITE,
};
use crate::AppState;

#[derive(Deserialize)]
#[cfg_attr(test, derive(Clone))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceRequest {
    id: String,
    revision: String,
    entry: String,
    permit: String,
    request_id: String,
    conversation_id: String,
    connection_id: String,
    operation: String,
    input: String,
    expected: Option<ServiceTarget>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
#[serde(deny_unknown_fields)]
pub struct ServiceTarget {
    name: String,
    selection: String,
}

/// files 只交付给宿主的结果区。发起请求的插件只能收到 text。
#[derive(Serialize)]
pub struct ServiceReply {
    text: String,
    files: Vec<PluginArtifact>,
}

enum PendingReply {
    Text(String),
    Images(PendingPublication),
}

impl PendingReply {
    fn finish(self) -> ServiceReply {
        match self {
            Self::Text(text) => ServiceReply {
                text,
                files: vec![],
            },
            Self::Images(images) => image_reply(images.finish()),
        }
    }
}

fn image_reply(files: Vec<PluginArtifact>) -> ServiceReply {
    let images: Vec<_> = files
        .iter()
        .map(|f| json!({"mime":f.mime,"size":f.size}))
        .collect();
    ServiceReply {
        text: json!({"images":images}).to_string(),
        files,
    }
}

fn changed() -> PluginError {
    PluginError::Denied("对话或服务已更改，请重新确认本次操作".into())
}

fn custom_origin(raw: &str) -> Result<String> {
    // URL 中的路径和参数可能含非公开信息。确认时只展示来源，签名仍绑定完整配置。
    let checked = deepseek_api::validate_endpoint_url(raw, "plugin")
        .map_err(|_| PluginError::Denied("请先检查设置中自定义服务的地址".into()))?;
    Ok(url::Url::parse(&checked)
        .map_err(|_| changed())?
        .origin()
        .ascii_serialization())
}

/// 只比较相关设置。切换主题不应中断生图，切换搜索 API 后不能使用旧的确认。
fn builtin_choice(kind: ProviderKind, exp: &ExperimentalSettings) -> Result<(String, Value)> {
    match kind {
        ProviderKind::WebSearch => {
            let mode = exp.web_search_v2.mode;
            if mode != WebSearchMode::Api {
                let host = match exp.web_search_endpoint {
                    WebSearchEndpoint::Cn => "cn.bing.com",
                    WebSearchEndpoint::Www => "www.bing.com",
                };
                return Ok((
                    format!("内置搜索 · {host}"),
                    json!([mode, exp.web_search_endpoint]),
                ));
            }
            let provider = exp.web_search_v2.provider;
            let name = match provider {
                WebSearchApiProvider::Brave => "Brave",
                WebSearchApiProvider::Tavily => "Tavily",
                WebSearchApiProvider::Keenable => "Keenable",
                WebSearchApiProvider::Deepseek => "DeepSeek",
                WebSearchApiProvider::Custom => {
                    return Ok((
                        format!(
                            "自定义搜索 · {}",
                            custom_origin(&exp.web_search_custom.url)?
                        ),
                        json!([mode, provider, exp.web_search_custom]),
                    ))
                }
            };
            Ok((format!("内置搜索 · {name}"), json!([mode, provider])))
        }
        ProviderKind::WebFetch => {
            let mode = exp.http_fetch_mode;
            Ok(match mode {
                HttpFetchMode::Browser | HttpFetchMode::Html => (
                    "本机读取公开网页 · 不带浏览器登录状态，不跟随跳转".into(),
                    json!(mode),
                ),
                HttpFetchMode::Deepseek => ("网页读取 · DeepSeek".into(), json!(mode)),
                HttpFetchMode::Tavily => (
                    "网页读取 · Tavily".into(),
                    json!([
                        mode,
                        exp.web_search_v2.provider == WebSearchApiProvider::Tavily
                    ]),
                ),
                HttpFetchMode::Custom => (
                    format!(
                        "自定义网页读取 · {}",
                        custom_origin(&exp.http_fetch_custom.url)?
                    ),
                    json!([mode, exp.http_fetch_custom]),
                ),
            })
        }
        _ => Err(PluginError::Denied(
            "请先在本机插件或当前对话组合中选择生图服务".into(),
        )),
    }
}

enum Input {
    Web(WebRequest),
    Image,
}

impl ServiceRequest {
    fn input(&self) -> Result<(ProviderKind, Input)> {
        if self.input.contains('\0') {
            return Err(PluginError::Invalid("服务输入须为纯文本".into()));
        }
        let kind = match self.operation.as_str() {
            "web.search" => ProviderKind::WebSearch,
            "web.fetch" => ProviderKind::WebFetch,
            "image.generate" if !self.input.trim().is_empty() => {
                return Ok((ProviderKind::ImageGeneration, Input::Image));
            }
            _ => return Err(PluginError::Invalid("服务名称或输入无效".into())),
        };
        Ok((kind, Input::Web(WebRequest::parse(kind, &self.input)?)))
    }

    fn confirm_target(
        &self,
        binding: &ProviderBinding,
        exp: &ExperimentalSettings,
    ) -> Result<ServiceTarget> {
        let credentials = WebRequest::credentials(binding, exp);
        self.confirm_with(binding, exp, &credentials.stamp())
    }

    fn confirm_with(
        &self,
        binding: &ProviderBinding,
        exp: &ExperimentalSettings,
        credential_versions: &[u64],
    ) -> Result<ServiceTarget> {
        match binding.kind {
            ProviderKind::WebSearch if !exp.enable_web_search => {
                return Err(PluginError::Denied("请先在设置中开启联网搜索".into()))
            }
            ProviderKind::WebFetch if !exp.enable_http_fetch => {
                return Err(PluginError::Denied("请先在设置中开启网页获取".into()))
            }
            _ => {}
        }
        let (name, config) = match binding.plugin_id.as_ref() {
            Some(id) => {
                binding.target()?;
                (
                    format!(
                        "本机插件 · {}（{id}）",
                        binding.name.as_deref().unwrap_or(id)
                    ),
                    Value::Null,
                )
            }
            None => builtin_choice(binding.kind, exp)?,
        };
        let identity = serde_json::to_vec(&(
            &self.id,
            &self.revision,
            &self.entry,
            &self.permit,
            &self.operation,
            &self.input,
            &self.conversation_id,
            &self.connection_id,
            binding,
            config,
            credential_versions,
        ))
        .map_err(|_| PluginError::Conflict)?;
        Ok(ServiceTarget {
            name,
            selection: format!("{:x}", Sha256::digest(identity)),
        })
    }

    fn verify_conversation(&self, state: &AppState) -> Result<()> {
        super::plugin_host::check_main_conversation(
            state,
            &self.conversation_id,
            &self.connection_id,
        )
    }

    async fn verify_caller(&self, host: &PluginManager) -> Result<()> {
        host.check_invoke_input(&self.entry, &self.input)?;
        host.check_ui_host(
            self.id.clone(),
            self.revision.clone(),
            self.entry.clone(),
            self.operation.clone(),
        )
        .await
    }

    async fn provider_access(
        &self,
        host: &PluginManager,
        installed: &[Installed],
        binding: &ProviderBinding,
    ) -> Result<PluginAccess> {
        let access = PluginAccess::provider(installed, binding, binding.kind).ok_or_else(|| {
            PluginError::Denied("已选插件服务不可用，请检查本机授权和当前对话组合".into())
        })?;
        // 先确认能够交付文件，避免请求已产生费用后才发现无法交付。
        if binding.kind == ProviderKind::ImageGeneration && !access.can_write_files() {
            return Err(PluginError::Denied(
                "请先给所选生图插件授予文件写入权限，以便交付生成的图片".into(),
            ));
        }
        host.check_invocation_target(&self.entry, &access.target)
            .await?;
        Ok(access)
    }

    async fn verify_target(&self, state: &AppState, binding: &ProviderBinding) -> Result<()> {
        self.verify_conversation(state)?;
        let target =
            self.confirm_target(binding, &state.settings.read().await.experimental_settings)?;
        if self.expected.as_ref() != Some(&target) {
            return Err(changed());
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn plugin_service_web_target(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    request: ServiceRequest,
) -> std::result::Result<ServiceTarget, AppError> {
    let manager = manager.for_ui(Some(&request.permit), &request.conversation_id)?;
    request.verify_caller(&manager).await?;
    request.verify_conversation(&state)?;
    let (kind, _) = request.input()?;
    let (host, installed, binding) = manager
        .invocation_extensions(&request.entry, &request.conversation_id, kind)
        .await?;
    let binding = &binding;
    if binding.plugin_id.is_some() {
        request.provider_access(&host, &installed, binding).await?;
    }
    let settings = state.settings.read().await;
    Ok(request.confirm_target(binding, &settings.experimental_settings)?)
}

#[tauri::command]
pub async fn plugin_service_web_run(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    request: ServiceRequest,
) -> std::result::Result<ServiceReply, AppError> {
    let manager = manager.for_ui(Some(&request.permit), &request.conversation_id)?;
    manager.check_invoke_input(&request.entry, &request.input)?;
    let (pending, credentials) = Box::pin(manager.with_ui_host(
        request.id.clone(),
        request.revision.clone(),
        request.entry.clone(),
        request.operation.clone(),
        request.request_id.clone(),
        Box::pin(execute(&state, &manager, &request)),
    ))
    .await?;
    credentials.verify()?;
    Ok(pending.finish())
}

async fn execute(
    state: &AppState,
    manager: &PluginManager,
    request: &ServiceRequest,
) -> Result<(PendingReply, WebCredentials)> {
    let mut changes = state.data_changes.subscribe();
    let (kind, input) = request.input()?;
    let (host, installed, binding) = manager
        .invocation_extensions(&request.entry, &request.conversation_id, kind)
        .await?;
    let binding = &binding;
    let exp = state.settings.read().await.experimental_settings.clone();
    let credentials = WebRequest::credentials(binding, &exp);
    if request.expected.as_ref()
        != Some(&request.confirm_with(binding, &exp, &credentials.stamp())?)
    {
        return Err(changed());
    }
    request.verify_conversation(state)?;
    let verify = async || {
        request.verify_caller(manager).await?;
        request.verify_target(state, binding).await
    };
    let run = async {
        if binding.plugin_id.is_none() {
            let Input::Web(web) = &input else {
                return Err(changed());
            };
            return host
                .while_builtin(binding, async {
                    verify().await?;
                    web.builtin(&exp, &state.config_dir, &credentials)
                        .await
                        .map(PendingReply::Text)
                })
                .await?;
        }
        let access = request.provider_access(&host, &installed, binding).await?;
        let call = ExtensionCall::Provider(kind);
        let params = match &input {
            Input::Web(web) => web.parameters(),
            Input::Image => json!({"prompt":request.input}),
        };
        let permission = (kind == ProviderKind::ImageGeneration).then_some(FILES_WRITE);
        host.while_provider(binding, permission, async {
            let output = Box::pin(host.invoke_extension_checked(
                &access.target,
                call,
                params,
                ExtensionContext::default(),
                Some(Box::pin(verify())),
            ))
            .await?;
            match &input {
                Input::Image => prepare_images(&host, output, verify())
                    .await
                    .map(PendingReply::Images),
                Input::Web(web) => {
                    if !output.files.is_empty() {
                        return Err(PluginError::Invalid("网页服务不能返回文件".into()));
                    }
                    if let Some(receipt) = output.receipt {
                        receipt.verify().await?;
                    }
                    web.plugin_text(output.result).map(PendingReply::Text)
                }
            }
        })
        .await?
    };
    tokio::pin!(run);
    let key_changed = credentials.invalidated();
    tokio::pin!(key_changed);
    // 远端同步写密钥时可抑制数据广播，因此也独立等待本机凭据版本变化。
    let result = loop {
        tokio::select! {
            biased;
            _ = &mut key_changed => return Err(changed()),
            event = changes.recv() => match event {
                Ok(item) if matches!(item.source, DataSourceId::Settings | DataSourceId::Conversations)
                    => request.verify_target(state, binding).await?,
                Err(RecvError::Lagged(_)) => request.verify_target(state, binding).await?,
                Err(RecvError::Closed) => return Err(changed()),
                _ => {}
            },
            value = &mut run => break value?,
        }
    };
    let current = manager
        .conversation_binding(&request.conversation_id, kind)
        .await?;
    request.verify_target(state, &current).await?;
    Ok((result, credentials.clone()))
}

#[cfg(test)]
#[path = "plugin_service_web_tests.rs"]
mod tests;
