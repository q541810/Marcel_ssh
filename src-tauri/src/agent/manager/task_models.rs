//! 主任务和子任务共用的模型组装。独立任务不读取任何渠道、槽位或密钥。

use super::{apply_reasoning_effort, AgentManager, AgentRole, AgentSpec, TaskExtensions};
use crate::agent::agent_loop::ModelRouting;
use crate::config::keychain::{self, SecretSlot};
use crate::config::settings::{AgentModeSettings, CommandApprovalEngine};
use crate::error::AppError;
use crate::llm::jev::JevConfig;
use crate::llm::manager::LlmManager;
use crate::llm::provider::LlmConfig;
use crate::llm::registry::LlmRegistry;

pub(super) struct TaskModels {
    pub(super) llm_manager: LlmManager,
    pub(super) model_id: Option<String>,
    pub(super) model_routing: Option<ModelRouting>,
    pub(super) approval_cfg: Option<LlmConfig>,
    pub(super) jev_cfg: Option<JevConfig>,
}

impl AgentManager {
    pub(super) fn task_models(
        &self,
        spec: &AgentSpec,
        llm_registry: Option<&LlmRegistry>,
        agent_settings: &mut AgentModeSettings,
        extensions: Option<&TaskExtensions>,
    ) -> Result<TaskModels, AppError> {
        let Some(llm_registry) = llm_registry else {
            // 不关闭审批开关。仅将本任务的模型审批接到下方禁用的 manager：
            // 不能调用 Jev，也不能把本轮未读取的密钥误报为用户未配置。
            if agent_settings.enable_model_command_approval {
                agent_settings.command_approval_engine = CommandApprovalEngine::Model;
            }
            return Ok(TaskModels {
                llm_manager: LlmManager::disabled()?,
                model_id: None,
                model_routing: None,
                approval_cfg: None,
                jev_cfg: None,
            });
        };

        // ── 2. 模型路由（主模型语义 = 会话级 → 全局最近使用 → 第一个） ──
        // - 主任务：`spec.model_override` 为空时，先查本会话内存模型记忆；
        //   无记忆 → 全局最近使用（resolve_default = last_used/首个）。
        // - 子任务：`subagent`/`local_subagent` 工具默认传父任务 model_id
        //   （继承会话模型）；用户配置了候选清单时，主 agent 可经工具的
        //   model 参数传候选的 ModelEntry id 覆盖。两者皆空时走
        //   resolve_default（最近使用/首个；会话记忆仅主任务查询）。
        // registry 解析会兜底补读 keychain（渠道密钥），无需再手动预取。
        let session_override = if spec.model_override.is_none() && spec.role == AgentRole::Main {
            self.state
                .session_models
                .read()
                .get(&spec.conversation_id)
                .filter(|s| !s.is_empty())
                .cloned()
        } else {
            None
        };
        let requested_model = spec
            .model_override
            .as_deref()
            .or(session_override.as_deref());
        let resolved = match requested_model {
            Some(id_or_name) => llm_registry.resolve_override(id_or_name)?,
            None => llm_registry.resolve_default()?,
        };
        // 模型级上下文窗口（>0）优先于全局设置；0 表示「用全局」。
        let global_window = agent_settings.context_window;
        if resolved.context_window > 0 {
            agent_settings.context_window = resolved.context_window;
        }

        // ── 2.5 会话级思考强度（`reasoning_effort`，**仅主任务**）──
        // 档位字符串（low/medium/high/max 等）由用户在会话内选择，按
        // 「会话 × 模型」双维存于 `session_efforts`（内存）；任务启动时取
        // **该会话当前生效模型**的记忆（实时生效语义：正在运行的任务不受
        // 后续切换影响，只影响之后发起/继续的任务；切到别的模型用那个
        // 模型自己的记忆，切回原模型原档位仍在）。
        // - 主任务：查 (会话, 生效模型) 记忆。
        // - 子任务：**不继承**父会话的档位（调研子 agent 只跟随自身模型默认），
        //   但认自己这次派发显式请求的 `spec.reasoning_effort`——那是主 agent
        //   按任务难度主动选的，语义与「继承父会话设置」不同。
        // 两条路径都要求档位在**实际落地模型**的声明内，否则不注入（见
        // `apply_reasoning_effort`）。
        let mut llm_config = resolved.config.clone();
        let requested_effort = if spec.role == AgentRole::Main {
            self.state
                .session_efforts
                .read()
                .get(&spec.conversation_id)
                .and_then(|m| m.get(&resolved.model_id))
                .filter(|s| !s.is_empty())
                .cloned()
        } else {
            spec.reasoning_effort.clone()
        };
        if let Some(e) = requested_effort {
            llm_config = apply_reasoning_effort(
                llm_config,
                &resolved.display_label,
                &resolved.reasoning_efforts,
                &e,
            );
            if let Some(v) = llm_config
                .extra_body
                .as_ref()
                .and_then(|b| b.get("reasoning_effort"))
                .and_then(|v| v.as_str())
            {
                log::info!(
                    "Agent task {} 会话 {} 模型 {} 思考强度: {}",
                    spec.task_id,
                    spec.conversation_id,
                    resolved.model_id,
                    v
                );
            }
        }
        let llm_manager =
            LlmManager::new(llm_config)?.with_agent(crate::llm::provider::AgentStream {
                conversation_id: spec.conversation_id.clone(),
                channel_id: resolved.channel_id.clone(),
                subtask: spec.role.is_subtask(),
                options: resolved.responses_ws,
            });
        log::info!(
            "Agent task {} 使用模型: {} ({:?})",
            spec.task_id,
            resolved.display_label,
            spec.mode
        );

        // ── 3. 命令审核模型：显式审核槽位 > 本任务主模型（会话/最近使用）。
        //    旧实现 `resolve_slot("")` 会把空槽位解析成"全局默认模型"——与
        //    主任务模型可能不同（会话内选了 A、审核却走全局 B）。现在空槽位
        //    直接回落主模型 manager（tool_dispatcher 无独立配置时本就复用
        //    主模型），只有显式选了审核模型才切换。
        //    失败不炸任务：审核是辅助能力，回落主模型即可（与旧行为一致）。
        let approval_cfg = if agent_settings.enable_model_command_approval
            && !llm_registry.slots.model_approval_model_id.is_empty()
        {
            match llm_registry.resolve_model(&llm_registry.slots.model_approval_model_id) {
                Ok(mut r) => {
                    // 审批调用不带自由参数（extra_body 针对主对话模型调参）。
                    r.config.extra_body = None;
                    Some(r.config)
                }
                Err(e) => {
                    log::warn!("命令审核专用模型解析失败，回落主模型: {}", e);
                    None
                }
            }
        } else {
            None
        };

        // ── 3.5 Jev 审批引擎配置：只在「审批开启 + 引擎 = Jev」时读密钥链。
        //    读不到 Key **不炸任务**，也不静默回退成会话模型——`None` 交给
        //    `ToolDispatcher::build_jev_approver`，它照常构造审批者，
        //    每次 bash 都返回一句明确的「去设置填 Key」错误。静默回退会让用户
        //    以为自己受 Jev 保护，其实没有，比直接失败糟。
        //    重试/超时参数取全局 `NetPolicy` **本身**（不是抄一份字段），
        //    与 `build_resolved` 灌进 `LlmConfig` 的是同一份数据。
        let jev_cfg = if agent_settings.enable_model_command_approval
            && agent_settings.command_approval_engine == CommandApprovalEngine::Jev
        {
            match keychain::get(&SecretSlot::JevApiKey) {
                Ok(Some(key)) if !key.trim().is_empty() => Some(
                    JevConfig::new(
                        key,
                        agent_settings.jev_model_id.clone(),
                        llm_registry.net_policy.clone(),
                    )
                    // 空 = 保持官方地址（`with_base_url` 的语义是「空即不动」，
                    // 不是「空即清空」）。
                    .with_base_url(&agent_settings.jev_base_url),
                ),
                Ok(_) => {
                    log::warn!(
                        "命令审批引擎为 Jev，但密钥链里没有 TypeSafe API Key——审批调用会明确报错"
                    );
                    None
                }
                Err(e) => {
                    log::warn!("读取 TypeSafe API Key 失败: {}", e);
                    None
                }
            }
        } else {
            None
        };
        let model_routing = extensions
            .and_then(TaskExtensions::model_routing)
            .map(|service| {
                // 主对话选择传的是模型 ID。原先的宽松解析可能匹配另一渠道同名模型
                // 或退回首项，都不能当作用户已选择的来源。
                let expected = requested_model.unwrap_or(&llm_registry.last_used_model_id);
                if !expected.is_empty() && expected != resolved.model_id {
                    return Err(AppError::Agent("当前模型已失效，请重新选择后发送".into()));
                }
                ModelRouting::new(
                    service,
                    llm_registry,
                    &resolved.model_id,
                    global_window,
                    resolved.credential_version,
                    self.state.session_efforts.read().get(&spec.conversation_id),
                )
            })
            .transpose()?;
        Ok(TaskModels {
            llm_manager,
            model_id: Some(resolved.model_id),
            model_routing,
            approval_cfg,
            jev_cfg,
        })
    }
}
