//! 声明式入口上的模型和记忆操作。目标来自对话本身，插件只能提供经用户确认的文本。
//! 整段操作共用入口的撤权票据，不把内部模型响应、记忆记录或服务器错误透传给插件。
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::State;
use zeroize::{Zeroize, Zeroizing};

use super::agent_conversation::effective_model_id;
use crate::agent::tools::memory::RECALL_MEMORY_LIMIT;
use crate::error::AppError;
use crate::llm::manager::LlmManager;
use crate::llm::provider::LlmMessage;
use crate::llm::registry::{ApiProtocol, LlmRegistry};
use crate::memory::model::{
    normalize_text, BatchContext, Inject, Kind, NewMemory, WriteOp, CONTENT_MAX_CHARS,
    TITLE_MAX_CHARS,
};
use crate::memory::reflect::emit_changed;
use crate::memory::scope;
use crate::memory::service::{MemoryUse, PluginMemory};
use crate::memory::store::StoreError;
use crate::memory::{Scope, Source};
use crate::plugins::{
    model_channel_parts, AccountCredential, ExtensionTarget, PluginError, PluginManager,
    ProviderBinding, ProviderKind, Result,
};
use crate::AppState;

#[derive(Deserialize)]
#[cfg_attr(test, derive(Clone))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentHostRequest {
    permit: Option<String>,
    id: String,
    revision: String,
    entry: String,
    operation: String,
    request_id: String,
    conversation_id: String,
    connection_id: String,
    model_id: Option<String>,
    expected_model: Option<ModelView>,
    model_selection: Option<String>,
    memory: Option<HostSelection>,
    input: String,
}

/// 仅供确认前比较宿主界面的旧快照，不用于构建请求。
#[derive(Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModelView {
    model_name: String,
    display_name: String,
    channel_id: String,
    channel_name: String,
    base_url: String,
    api_protocol: String,
}

/// 仅交给宿主确认框。不把渠道、地址或插件修订带入插件表单。
#[derive(Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostSelection {
    selection: String,
    #[serde(skip)]
    credential_version: Option<u64>,
    revision: Option<String>,
    plugin_id: Option<String>,
    name: Option<String>,
}

impl HostSelection {
    fn from_binding(binding: &ProviderBinding) -> Result<Self> {
        if binding.plugin_id.is_some() {
            binding.target()?;
        }
        Ok(Self {
            selection: binding.selection.clone(),
            credential_version: None,
            revision: binding.revision.clone(),
            plugin_id: binding.plugin_id.clone(),
            name: binding.name.clone(),
        })
    }
}

#[tauri::command]
pub async fn plugin_agent_host_target(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    request: AgentHostRequest,
) -> std::result::Result<HostSelection, AppError> {
    let manager = manager.for_ui(request.permit.as_deref(), &request.conversation_id)?;
    if !matches!(
        request.operation.as_str(),
        "memory.search" | "memory.add" | "model.ask"
    ) {
        return Err(PluginError::Denied("不支持此操作".into()).into());
    }
    manager
        .check_ui_host(
            request.id.clone(),
            request.revision.clone(),
            request.entry.clone(),
            request.operation.clone(),
        )
        .await?;
    check_conversation(&state, &request)?;
    if request.operation == "model.ask" {
        let manager = manager.invocation_model(&request.entry, &request.conversation_id)?;
        let registry = state.settings.read().await.llm_registry.clone();
        let (_, view, target) = model_target(&state, &manager, &registry, &request).await?;
        if request.expected_model.as_ref() != Some(&view) {
            return Err(model_changed().into());
        }
        return Ok(target);
    }
    let (host, _, binding) = manager
        .invocation_extensions(
            &request.entry,
            &request.conversation_id,
            ProviderKind::Memory,
        )
        .await?;
    if binding.plugin_id.is_some() {
        host.check_invocation_target(&request.entry, &binding.target()?)
            .await?;
    }
    let (_, choice) = memory_target(&state, &request, &binding).await?;
    Ok(choice)
}

#[tauri::command]
pub async fn plugin_agent_host_operation(
    state: State<'_, AppState>,
    manager: State<'_, PluginManager>,
    request: AgentHostRequest,
) -> std::result::Result<String, AppError> {
    let manager = manager.for_ui(request.permit.as_deref(), &request.conversation_id)?;
    manager.check_invoke_input(&request.entry, &request.input)?;
    if request.expected_model.is_some() {
        return Err(PluginError::Invalid("模型渠道仅供确认前核对".into()).into());
    }
    Ok(Box::pin(manager.with_ui_host(
        request.id.clone(),
        request.revision.clone(),
        request.entry.clone(),
        request.operation.clone(),
        request.request_id.clone(),
        // 票据的 select 只持有指针。小栈设备上避免重复搬移整条模型/记忆调用链。
        Box::pin(execute(&state, &manager, &request)),
    ))
    .await?)
}

fn check_conversation(state: &AppState, request: &AgentHostRequest) -> Result<()> {
    check_main_conversation(state, &request.conversation_id, &request.connection_id)
}

pub(super) fn check_main_conversation(
    state: &AppState,
    conversation_id: &str,
    connection_id: &str,
) -> Result<()> {
    let conversation = state
        .conversation_db
        .get_conversation(conversation_id)
        .map_err(|_| PluginError::Runtime("无法读取当前对话，请稍后重试".into()))?
        .ok_or_else(|| PluginError::Denied("对话已不存在，请重新选择".into()))?;
    if conversation.parent_conversation_id.is_some()
        || conversation.archived_at.is_some()
        || conversation.connection_id != connection_id
        || connection_id.is_empty()
    {
        return Err(PluginError::Denied("请重新打开对应机器的主对话".into()));
    }
    Ok(())
}

async fn execute(
    state: &AppState,
    manager: &PluginManager,
    request: &AgentHostRequest,
) -> Result<String> {
    check_conversation(state, request)?;
    if request.operation != "model.list" && request.input.trim().is_empty() {
        return Err(PluginError::Invalid("请先填写要处理的内容".into()));
    }
    let value = match request.operation.as_str() {
        "model.list" | "model.ask" => Box::pin(model(state, manager, request)).await?,
        "memory.search" | "memory.add" => Box::pin(memory(state, manager, request)).await?,
        _ => return Err(PluginError::Denied("当前对话不支持此操作".into())),
    };
    check_conversation(state, request)?;
    Ok(value)
}

fn current_model(
    state: &AppState,
    registry: &LlmRegistry,
    request: &AgentHostRequest,
) -> Option<String> {
    effective_model_id(
        registry,
        &state.session_models.read(),
        &request.conversation_id,
    )
}

fn model_changed() -> PluginError {
    PluginError::Denied("当前模型或渠道已更改，请刷新设置后重新确认".into())
}

/// 只从后端的当前对话取值。同 ID 的渠道也可能通过跨设备同步改名、换地址或换协议。
async fn model_target(
    state: &AppState,
    manager: &PluginManager,
    registry: &LlmRegistry,
    request: &AgentHostRequest,
) -> Result<(String, ModelView, HostSelection)> {
    let id = current_model(state, registry, request)
        .filter(|id| Some(id) == request.model_id.as_ref())
        .ok_or_else(model_changed)?;
    let selected = registry.find_model(&id).ok_or_else(model_changed)?;
    let channel = registry
        .model_channel(&selected.channel_id)
        .ok()
        .flatten()
        .filter(|c| c.enabled && !c.base_url.trim().is_empty())
        .ok_or_else(model_changed)?;
    let plugin = channel.plugin_id().map_err(|_| model_changed())?;
    let (revision, name) = match plugin {
        Some(id) => {
            let (revision, name) = manager.model_identity(id).await?;
            let (plugin, _) = model_channel_parts(id).ok_or_else(model_changed)?;
            let target = ExtensionTarget {
                id: plugin.to_owned(),
                revision: revision.clone(),
                selection: None,
            };
            manager
                .check_invocation_target(&request.entry, &target)
                .await?;
            (Some(revision), Some(name))
        }
        None => (None, None),
    };
    let view = ModelView {
        model_name: selected.model_name.clone(),
        display_name: selected.display_name.clone(),
        channel_id: channel.id.clone(),
        channel_name: channel.name.clone(),
        base_url: channel.base_url.clone(),
        api_protocol: ApiProtocol::from_config_value(&channel.api_protocol)
            .as_str()
            .into(),
    };
    // 执行阶段只接收比对值，不接收可用于发包的参数。凭据和请求头不参与序列化。
    let credential_version = plugin
        .is_none()
        .then(|| crate::config::keychain::channel_credential_version(&channel.id));
    let route = serde_json::to_vec(&(
        &request.conversation_id,
        &request.connection_id,
        &id,
        &view,
        &revision,
        credential_version,
    ))
    .map_err(|_| model_changed())?;
    let selection = format!("{:x}", Sha256::digest(route));
    Ok((
        id,
        view,
        HostSelection {
            selection,
            credential_version,
            revision,
            name,
            plugin_id: plugin.map(str::to_owned),
        },
    ))
}

async fn model(
    state: &AppState,
    manager: &PluginManager,
    request: &AgentHostRequest,
) -> Result<String> {
    let registry = state.settings.read().await.llm_registry.clone();
    if request.operation == "model.list" {
        let current = current_model(state, &registry, request);
        // 这里不解析密钥，也不访问任何渠道。只给本机已配置的名称和选择状态。
        let models = registry.models.iter().filter_map(|model| {
            let channel = registry.model_channel(&model.channel_id).ok()??;
            if !channel.enabled
                || channel.base_url.trim().is_empty()
                || channel.plugin_id().is_err()
            {
                return None;
            }
            Some(json!({
                "name": registry.model_label(model),
                "current": current.as_ref() == Some(&model.id),
            }))
        });
        return Ok(serde_json::Value::Array(models.collect()).to_string());
    }
    let manager = &manager.invocation_model(&request.entry, &request.conversation_id)?;
    let (id, _, target) = model_target(state, manager, &registry, request).await?;
    if request.model_selection.as_ref() != Some(&target.selection) {
        return Err(model_changed());
    }
    let explicit_budget = manager.charge_service_model(&request.entry, &target.selection)?;
    let credential_version = target.credential_version;
    let confirmed = target.revision.map(|revision| (manager.clone(), revision));
    // 跨设备同步可能保留模型 ID 却更换了模型名、渠道或服务地址。
    let selected = registry
        .find_model(&id)
        .cloned()
        .ok_or(PluginError::Conflict)?;
    let channel = registry
        .model_channel(&selected.channel_id)
        .ok()
        .flatten()
        .cloned();
    // 读系统密钥链可能阻塞。只用已确认的模型，绝不接收插件提供的 URL、请求头或额外参数。
    let llm = tokio::task::spawn_blocking(move || {
        let resolved = registry.resolve_model(&id)?;
        if resolved.credential_version != credential_version {
            return Err(AppError::Agent("渠道凭据已更改，请重新确认".into()));
        }
        let mut config = resolved.config;
        // 一次授权不能被渠道层的重试再次消费。旧版按钮保留原有的重试配置。
        if explicit_budget {
            config.max_retries = 0;
        }
        // extra_body 能覆盖完整消息、工具列表、续传标识和模型名。这里仅允许单条纯文本。
        config.extra_body = None;
        LlmManager::new_with_plugin(config, confirmed)
    })
    .await
    .map_err(|_| PluginError::Runtime("初始化模型失败".into()))?
    .map_err(|_| PluginError::Denied("无法使用当前模型，请检查模型渠道和登录状态".into()))?;
    let verify = async || {
        let settings = state.settings.read().await;
        let live = &settings.llm_registry;
        if current_model(state, live, request) != request.model_id
            || live.find_model(&selected.id) != Some(&selected)
            || live.model_channel(&selected.channel_id).ok().flatten() != channel.as_ref()
            || credential_version.is_some_and(|version| {
                crate::config::keychain::channel_credential_version(&selected.channel_id) != version
            })
        {
            return Err(PluginError::Denied("模型或渠道已更改，请重新确认".into()));
        }
        check_conversation(state, request)
    };
    verify().await?;
    let answer = Box::pin(llm.send_message(&[LlmMessage::user(request.input.as_str())], &[], None))
        .await
        .map_err(|_| PluginError::Runtime("模型请求失败，请检查所选渠道、授权和网络".into()))?;
    verify().await?;
    public_reply(&llm, answer)
}

fn public_reply(llm: &LlmManager, reply: LlmMessage) -> Result<String> {
    let config = llm.config();
    let content = Value::String(reply.content);
    // 复用插件服务的回显检查。短占位密钥（如本地模型的 x）不能误伤正文里的普通字母。
    let echoed = |name: &str, prefix: &str, value: &str| {
        !value.is_empty()
            && (content.as_str().is_some_and(|text| text.trim() == value)
                || AccountCredential {
                    header: name.into(),
                    prefix: prefix.into(),
                    secret: Zeroizing::new(value.to_owned()),
                }
                .echoed_json(&content))
    };
    let leaked = echoed("Authorization", "Bearer ", &config.api_key)
        || config
            .extra_headers
            .iter()
            .any(|(name, value)| echoed(name, "", value));
    let Value::String(mut text) = content else {
        unreachable!()
    };
    if leaked || text.trim().is_empty() || reply.tool_calls.is_some_and(|calls| !calls.is_empty()) {
        text.zeroize();
        return Err(PluginError::Runtime("模型没有返回可交付的纯文本".into()));
    }
    Ok(text)
}

fn new_memory(request: &AgentHostRequest) -> Result<NewMemory> {
    let text = request.input.trim();
    let title: String = text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(TITLE_MAX_CHARS)
        .collect();
    let inject = if text.chars().count() > CONTENT_MAX_CHARS {
        Inject::Title
    } else {
        Inject::Full
    };
    let (title, content) = normalize_text(&title, text, inject).map_err(PluginError::Invalid)?;
    Ok(NewMemory {
        scope: Scope::Host,
        scope_key: request.connection_id.clone(),
        kind: Kind::Fact,
        title,
        content,
        inject,
        pinned: false,
        source_conversation_id: Some(request.conversation_id.clone()),
        source_message_id: None,
    })
}

async fn memory_enabled(state: &AppState) -> Result<()> {
    if state.settings.read().await.memory_settings.enabled {
        Ok(())
    } else {
        Err(PluginError::Denied(
            "长期记忆已关闭，请先在设置中启用".into(),
        ))
    }
}

/// 确认期间也可能同步改写原 ID 的地址、账号或分组。只把比对值交给确认框，
/// 不把机器参数、分组名或连接地址传给记忆提供方。
async fn memory_target(
    state: &AppState,
    request: &AgentHostRequest,
    binding: &ProviderBinding,
) -> Result<(scope::ScopeContext, HostSelection)> {
    let mut choice = HostSelection::from_binding(binding)?;
    let target = {
        let store = state.connection_store.read().await;
        let id = &request.connection_id;
        if store.is_missing_server(id) {
            return Err(PluginError::Denied("连接已删除，请重新选择机器".into()));
        }
        let target = scope::from_connections(store.get_all(), Some(id));
        let endpoint = store.get_by_id(id).map(|c| (&c.host, c.port, &c.username));
        let identity = serde_json::to_vec(&(
            &binding.selection,
            &request.conversation_id,
            id,
            &target.connection_name,
            &target.group,
            endpoint,
        ))
        .map_err(|_| PluginError::Conflict)?;
        choice.selection = format!("{:x}", Sha256::digest(identity));
        target
    };
    memory_enabled(state).await?;
    check_conversation(state, request)?;
    Ok((target, choice))
}

async fn memory(
    state: &AppState,
    manager: &PluginManager,
    request: &AgentHostRequest,
) -> Result<String> {
    memory_enabled(state).await?;
    let (host, _, binding) = manager
        .invocation_extensions(
            &request.entry,
            &request.conversation_id,
            ProviderKind::Memory,
        )
        .await?;
    let binding = &binding;
    let confirmed = async || {
        let (target, choice) = memory_target(state, request, binding).await?;
        if request.memory.as_ref() != Some(&choice) {
            return Err(PluginError::Denied("记忆库或机器已更改，请重新确认".into()));
        }
        Ok(target)
    };
    let plugin = if binding.plugin_id.is_some() {
        host.check_invocation_target(&request.entry, &binding.target()?)
            .await?;
        Some(PluginMemory::bound(&host, binding, MemoryUse::Interactive).await?)
    } else {
        None
    };
    let target = confirmed().await?;
    // 选择和修订由服务守卫核对。排队结束后，入口本身也可能已在另一进程撤权。
    let before_guest = async {
        manager
            .check_ui_host(
                request.id.clone(),
                request.revision.clone(),
                request.entry.clone(),
                request.operation.clone(),
            )
            .await?;
        confirmed().await.map(|_| ())
    };
    if request.operation == "memory.search" {
        let query = request.input.trim();
        let text = match plugin {
            Some(service) => Box::pin(service.search(&target, query, before_guest)).await?,
            None => {
                let records = host
                    .while_builtin(binding, async {
                        state
                            .memory
                            .store
                            .search(&target.scopes(), query, RECALL_MEMORY_LIMIT)
                    })
                    .await?
                    .map_err(|_| PluginError::Runtime("无法查询内置记忆库，请稍后再试".into()))?;
                records
                    .into_iter()
                    .map(|item| format!("{}\n{}", item.title, item.content))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            }
        };
        // 搜索返回时可能已换组、归档对话或关闭了记忆，不能把旧内容交给入口。
        let current = manager
            .conversation_binding(&request.conversation_id, ProviderKind::Memory)
            .await?;
        if current != *binding {
            return Err(PluginError::Conflict);
        }
        confirmed().await?;
        return Ok(text);
    }
    let memory = new_memory(request)?;
    match plugin {
        Some(service) => {
            // 写权限不等于读权限。插件的返回正文不能作为读取旧记忆的额外通路。
            Box::pin(service.add(&target, &memory, before_guest)).await?;
        }
        None => {
            let batch = BatchContext::new(Source::User, Some(request.conversation_id.clone()));
            host.commit_builtin(binding, || {
                state.memory.store.apply(&batch, &[WriteOp::Add { memory }])
            })?
            .map_err(|error| match error {
                StoreError::Duplicate { .. } => {
                    PluginError::Invalid("这台机器已有同名记忆，请修改首行后再试".into())
                }
                _ => PluginError::Runtime("无法写入内置记忆库，请稍后再试".into()),
            })?;
        }
    }
    emit_changed(state, Source::User, Some(&request.conversation_id));
    Ok("已添加到当前机器的记忆".into())
}

#[cfg(all(test, target_os = "windows"))]
#[path = "plugin_host_tests.rs"]
mod tests;
