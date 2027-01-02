use serde::Serialize;

use crate::agent::approval::ApprovalManager;
use crate::agent::jev_approval::JevApprover;
use crate::agent::model_approval::{
    ApprovalJudgement, CommandApprover, ModelApprovalDecision, ModelApprover,
};
use crate::agent::risk::{split_command_chain, Disposition, RiskAssessor, RuleHit, SecurityPolicy};
use crate::agent::task::AgentMode;
use crate::agent::tools::sftp_probe::remote_file_exists;
use crate::agent::tools::{
    AgentTool, PathWrite, TaskTarget, ToolContext, ToolOutput, ToolRegistry, ToolSemantics,
};
use crate::config::settings::{AgentModeSettings, CommandApprovalEngine, CommandListMode};
use crate::emit_event;
use crate::error::AppError;
use crate::llm::jev::JevConfig;
use crate::llm::manager::LlmManager;
use crate::llm::provider::{LlmConfig, LlmMessage, ToolCall};
use crate::llm::registry::NetPolicy;
use crate::AppState;

#[path = "nested_queries.rs"]
mod nested_queries;
mod task_directory;
pub(super) use task_directory::PreparedCall;

/// 流程确认只投影参数；实际派发仍从原提案准备，不能把审批预览当作执行凭证。
pub(super) fn workflow_arguments(
    call: &ToolCall,
    input: crate::agent::tools::TaskDirectoryInput,
    directory: &str,
) -> Result<Option<serde_json::Value>, String> {
    Ok(task_directory::apply_directory(call, input, directory)?.map(|(call, _)| call.arguments))
}

/// 事件同步序列化，直接借用随后还要交给对话的参数、正文和附件。
#[derive(Serialize)]
#[serde(tag = "type", rename = "toolResult", rename_all = "camelCase")]
pub(crate) struct ToolResultEvent<'a> {
    tool_call_id: &'a str,
    tool_name: &'a str,
    arguments: &'a serde_json::Value,
    summary: &'a str,
    result: &'a str,
    success: bool,
    blocked: bool,
    was_timeout: bool,
    was_aborted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<&'a serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_paths: Option<&'a [String]>,
}

/// Event emitted when model-based approval check starts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelApprovalStartEvent {
    #[serde(rename = "type")]
    event_type: String,
    tool_call_id: String,
}

/// Event emitted when model-based approval check completes.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelApprovalDoneEvent {
    #[serde(rename = "type")]
    event_type: String,
    tool_call_id: String,
    /// "approve" | "route_to_human" | "block" | "error"
    decision: String,
    reasons: Vec<String>,
    /// 产出这次判定的引擎：`"model"` | `"jev"`。`None` = 判定失败，没有引擎信息。
    /// 前端据此在审批弹窗上标注「Jev 判定」，让用户知道自己在依赖谁。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    engine: Option<String>,
    /// 模型对自己这次判定的把握（0–1）。**只有 Jev 会给出**（chat 引擎恒为 `None`）。
    ///
    /// ⚠️ 官方定义是「概率分布的集中程度」，不是「判定正确的概率」，也不构成
    /// 执行许可。前端展示时必须按这个口径措辞，否则会误导用户。
    /// 它不参与任何判定分支——低置信度不会改变 approve/route_to_human/block。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confidence: Option<f32>,
}

/// Result of executing a single tool call (UI/event view).
pub(crate) struct DispatchResult {
    /// 仅工具入口实际返回后标记。预检失败、审批拒绝和插话让路都不属于执行。
    pub(super) executed: bool,
    pub summary: String,
    pub output: String,
    pub success: bool,
    pub blocked: bool,
    pub was_timeout: bool,
    pub was_aborted: bool,
    pub metadata: Option<serde_json::Value>,
    pub image_paths: Option<Vec<String>>,
    pub disposition: Disposition,
}

impl DispatchResult {
    fn cancelled_before_start(disposition: Disposition) -> Self {
        let mut result = Self::from_tool_output(
            ToolOutput::fail("已取消，未执行", "[任务已停止，本次工具调用未执行]"),
            disposition,
        );
        result.was_aborted = true;
        result
    }

    pub(crate) fn event<'a>(&'a self, call: &'a ToolCall) -> ToolResultEvent<'a> {
        ToolResultEvent {
            tool_call_id: &call.id,
            tool_name: &call.name,
            arguments: &call.arguments,
            summary: &self.summary,
            result: &self.output,
            success: self.success,
            blocked: self.blocked,
            was_timeout: self.was_timeout,
            was_aborted: self.was_aborted,
            metadata: self.metadata.as_ref(),
            image_paths: self.image_paths.as_deref(),
        }
    }

    fn from_tool_output(o: ToolOutput, disposition: Disposition) -> Self {
        let was_timeout = o
            .metadata
            .as_ref()
            .and_then(|m| m.get("was_timeout"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Self {
            executed: false,
            summary: o.summary,
            output: o.output,
            success: o.success,
            blocked: false,
            was_timeout,
            was_aborted: false,
            metadata: o.metadata,
            image_paths: o.image_paths,
            disposition,
        }
    }
    pub(super) fn blocked(
        summary: impl Into<String>,
        reason: impl Into<String>,
        disposition: Disposition,
    ) -> Self {
        Self {
            executed: false,
            summary: summary.into(),
            output: format!("BLOCKED: {}", reason.into()),
            success: false,
            blocked: true,
            was_timeout: false,
            was_aborted: false,
            metadata: None,
            image_paths: None,
            disposition,
        }
    }
    fn unknown(name: &str) -> Self {
        Self {
            executed: false,
            summary: format!("{} (not found)", name),
            output: format!("没有这个tool: {}", name),
            success: false,
            blocked: false,
            was_timeout: false,
            was_aborted: false,
            metadata: None,
            image_paths: None,
            disposition: Disposition::Approval,
        }
    }
}

/// 审批者构造失败时的替身：**每条命令都明确报错**，绝不无声放行。
///
/// 与「选了 Jev 却没配 Key」同一处理哲学（见 `build_jev_approver`）：那种情况下
/// `JevApprover::evaluate` 也是直接 `Err`，让 `dispatch` 把命令拦下、把原因回给
/// 用户与模型。构造失败（HTTP 客户端建不起来）同样不能变成"没有审批"——
/// `dispatch` 里 `if let Some(ref approver)` 一旦拿不到 approver 就整段跳过，
/// 那是最不该出现的静默失败模式。
struct UnavailableApprover {
    /// 给用户看的完整原因（含下一步该怎么办）。
    reason: String,
}

impl UnavailableApprover {
    fn new(cause: String) -> Self {
        Self {
            reason: format!(
                "命令审批引擎（Jev）初始化失败，为避免命令在无人审批的情况下执行，本次任务的命令都会被拦下：{}。\
                 请检查网络/代理设置后重新开始任务，或把「设置 → Agent → 命令执行策略 → 执行前模型审批」的审批引擎改回「跟随会话模型」。",
                cause
            ),
        }
    }
}

#[async_trait::async_trait]
impl CommandApprover for UnavailableApprover {
    async fn evaluate(
        &self,
        _command: &str,
        _recent_messages: &[LlmMessage],
    ) -> Result<ApprovalJudgement, AppError> {
        Err(AppError::Config(self.reason.clone()))
    }
}

/// `dispatch` 处置合成段（[`ToolDispatcher::resolve_call_disposition`]）的产物：
/// 本次调用的最终档位，加上后续「要不要确认 / 模型审批 / 拒绝理由」各段都要读的
/// 中间结论。
struct ResolvedDisposition {
    effective_disposition: Disposition,
    command_decision: Option<CommandDecision>,
    resolved_approval_mode: AgentMode,
    /// 写路径命中受保护路径时的规则档位（`None` = 没命中 / 规则关闭）。
    /// 审批弹窗据此补「受保护路径」理由与规则 id。
    protected_level: Option<Disposition>,
}

/// [`ToolDispatcher::resolve_call`] 的产物：一次调用「是什么、定什么档」。
/// `dispatch` 与模型审批预取共用，两边对同一个调用的结论因此不可能分叉。
struct CallFacts<'t> {
    tool: std::sync::Arc<dyn AgentTool>,
    semantics: Option<ToolSemantics>,
    /// 命令类工具从参数里取得的命令文本。
    command: Option<&'t str>,
    path: Option<&'t str>,
    path_write: PathWrite,
    plan: ResolvedDisposition,
    auto_force_approval: bool,
}

/// 模型审批换算成调度语义后的结论（与档位判定的「要不要人确认」合并留给 `dispatch`）。
enum ModelVerdict {
    /// 放行（含「转人审但当前模式没有人可问」的那一档）。
    Proceed,
    /// 要人点头；附模型给的理由（空 = 没给）。
    RouteToHuman(Option<Vec<String>>),
    /// 模型阻止，或判定本身失败：直接作为工具结果返回。
    Blocked(DispatchResult),
}

/// 一个调用的预判结果，连同**当时用的输入**一起带回，`dispatch` 据此核对能不能用。
struct PrefetchedVerdict {
    command: String,
    disposition: Disposition,
    auto_force_approval: bool,
    verdict: ModelVerdict,
}

/// 预取的投递端：一个调用一个，由 [`ToolDispatcher::prefetch_approval`] 填。
pub(crate) struct ApprovalSlot(tokio::sync::oneshot::Sender<PrefetchedVerdict>);

/// 一轮工具调用的模型审批预取表（tool_call_id → 等待中的判定）。
///
/// **为什么要预取**：命令是按顺序一条条执行的（执行顺序就是因果顺序，不能动），
/// 但模型审批只看「命令文本 + 本轮之前的对话」，和同轮前面那条命令的执行结果
/// 无关。以前一轮发了 N 条命令，就是「审 1 → 跑 1 → 审 2 → 跑 2 …」，每次审批
/// 都是一次完整的模型往返；现在 N 次审批在轮次开始时一起发出，执行仍按原顺序，
/// 轮到谁就取谁的结论，于是总等待从 N 次往返缩到约 1 次。
///
/// 人工审批弹窗、执行顺序、取消语义都不变：预取只把「去问审批模型」提前了，
/// 不改变谁先执行、谁弹窗。
pub(crate) struct ApprovalPrefetch {
    pending: parking_lot::Mutex<
        std::collections::HashMap<String, tokio::sync::oneshot::Receiver<PrefetchedVerdict>>,
    >,
}

impl ApprovalPrefetch {
    /// 取走某个调用的判定（只能取一次；锁不跨 await）。
    fn take(
        &self,
        tool_call_id: &str,
    ) -> Option<tokio::sync::oneshot::Receiver<PrefetchedVerdict>> {
        self.pending.lock().remove(tool_call_id)
    }
}

/// Dispatches tool calls through the registry with mode-aware security policy.
pub(crate) struct ToolDispatcher {
    mode: AgentMode,
    pub(super) hooks: crate::agent::hooks::PluginHooks,
    /// 审批判定实际使用的模式：`Some(m)` 覆盖 `mode`，`None` = 跟随 `mode`。
    /// Auto 父任务派发的只读调研子 agent 传 `Some(Auto)`：子 agent 自身是
    /// Plan（只读工具集），但命令确认语义按父任务 Auto 静默放行（不弹人审，
    /// 模型审批 route_to_human 也不转人审；风险评估硬拦截仍保留）。
    approval_mode: Option<AgentMode>,
    agent_settings: AgentModeSettings,
    task_id: String,
    state: AppState,
    approval: ApprovalManager,
    registry: std::sync::Arc<ToolRegistry>,
    /// LLM-backed command approver. `None` when the feature is disabled by
    /// settings or the tool is not `bash`. Inserted after the
    /// risk assessment and before the human-approval trigger.
    approver: Option<std::sync::Arc<dyn CommandApprover>>,
    /// 本任务内已观察过的路径（`read_file` / `write_file` / `edit_file` 成功
    /// 后按实际目标记账，任务目录保留 `..`）。`edit_file` 的目标必须已读取，
    /// `write_file` 覆盖已存在文件也必须已读取，否则工具直接失败并提示先读取。
    read_files: parking_lot::RwLock<std::collections::HashSet<String>>,
}

impl ToolDispatcher {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mode: AgentMode,
        approval_mode: Option<AgentMode>,
        agent_settings: AgentModeSettings,
        task_id: String,
        app: tauri::AppHandle,
        state: AppState,
        registry: std::sync::Arc<ToolRegistry>,
        llm_manager: std::sync::Arc<LlmManager>,
        approval_cfg: Option<LlmConfig>,
        jev_cfg: Option<JevConfig>,
        hooks: crate::agent::hooks::PluginHooks,
    ) -> Self {
        let enable = agent_settings.enable_model_command_approval;
        // 审批提示词是否按「Plan 模式只读」渲染：取决于本任务实际工具
        // 定位（自身 mode）。Auto 父派发的静默子 agent 自身仍是 Plan
        // 只读工具集，这里自然为 true——plan 提示词约束"不得修改系统"
        // 对只读调研场景更保守，与 approval_mode 静默放行互补。
        // 两个引擎共用同一个判定（Plan 追加段也共用同一份模板）。
        let is_plan_mode = matches!(mode, AgentMode::Plan);

        // 审批者**要么在、要么整个功能被设置关掉**：两个构造函数返回的就是
        // approver 本身（返回值类型里没有 `None`），所以"开关开着却没有审批"
        // 在类型上不可能。这是刻意的：静默降级成"没有审批"等于把关卡整段跳过。
        let approver: Option<std::sync::Arc<dyn CommandApprover>> = if enable {
            let approver = match agent_settings.command_approval_engine {
                CommandApprovalEngine::Jev => Self::build_jev_approver(
                    jev_cfg,
                    &agent_settings.jev_model_id,
                    &agent_settings.jev_base_url,
                    &agent_settings.jev_approval_prompt,
                    is_plan_mode,
                    agent_settings.jev_reason_followup,
                ),
                CommandApprovalEngine::Model => Self::build_model_approver(
                    approval_cfg,
                    llm_manager,
                    &agent_settings.model_approval_prompt,
                    is_plan_mode,
                ),
            };
            Some(approver)
        } else {
            None
        };
        Self {
            mode,
            hooks,
            approval_mode,
            agent_settings,
            task_id,
            approval: ApprovalManager::new(app, state.agent_interaction.clone()),
            state,
            registry,
            approver,
            read_files: parking_lot::RwLock::new(std::collections::HashSet::new()),
        }
    }

    /// 任务自己的模式（未折算 Plan → Auto）。用来区分「真的是 Auto」与
    /// 「Plan 因未开审批而折成 Auto」—— 后者不该继承 Auto 的专用开关。
    fn raw_approval_mode(&self) -> &AgentMode {
        self.approval_mode.as_ref().unwrap_or(&self.mode)
    }

    /// 审批判定实际使用的模式：`approval_mode` 覆盖优先（Auto 父任务派发的子
    /// agent），否则跟随本任务 `mode`；Plan 再按设置折成 Auto（见
    /// [`effective_approval_mode`]）。
    fn resolved_approval_mode(&self) -> AgentMode {
        effective_approval_mode(self.raw_approval_mode(), &self.agent_settings)
    }

    /// 会话模型引擎（旧行为，逐字节保持不变）。
    fn build_model_approver(
        approval_cfg: Option<LlmConfig>,
        llm_manager: std::sync::Arc<LlmManager>,
        custom_prompt: &str,
        is_plan_mode: bool,
    ) -> std::sync::Arc<dyn CommandApprover> {
        // 审批专用配置由 AgentManager 按「命令审核槽位」解析（空/失效自动回落
        // 主模型）。extra_body 已在解析后剥离：自由参数（thinking、top_p 等）
        // 针对主对话模型调参，不应影响审批决策。
        let approval_manager = match approval_cfg {
            Some(cfg) => match LlmManager::new(cfg) {
                Ok(m) => {
                    log::info!("模型审批使用独立模型: {}", m.config().model);
                    std::sync::Arc::new(m)
                }
                Err(e) => {
                    log::warn!("模型审批专用模型创建失败，回退主模型: {}", e);
                    llm_manager.clone()
                }
            },
            None => {
                // 无独立配置：用主模型（剥离 extra_body）。
                let mut cfg = llm_manager.config().clone();
                cfg.extra_body = None;
                match LlmManager::new(cfg) {
                    Ok(m) => std::sync::Arc::new(m),
                    Err(e) => {
                        log::warn!("模型审批 manager 创建失败，回退主 manager: {}", e);
                        llm_manager.clone()
                    }
                }
            }
        };
        std::sync::Arc::new(ModelApprover::new(
            approval_manager,
            custom_prompt.to_string(),
            is_plan_mode,
        ))
    }

    /// Jev 引擎。
    ///
    /// `jev_cfg` 为 `None` = 用户选了 Jev 但还没配 API Key。这种情况下**仍然
    /// 构造 approver**（用空 Key 的配置），让每条 bash 都拿到一句明确的
    /// 「去设置里填 Key」错误，而不是静默回退到会话模型——静默回退会让用户
    /// 以为自己受 Jev 保护，其实没有。
    fn build_jev_approver(
        jev_cfg: Option<JevConfig>,
        model_id: &str,
        base_url: &str,
        custom_prompt: &str,
        is_plan_mode: bool,
        reason_followup: bool,
    ) -> std::sync::Arc<dyn CommandApprover> {
        let cfg = match jev_cfg {
            Some(cfg) => cfg,
            None => {
                log::warn!("命令审批引擎为 Jev 但未配置 TypeSafe API Key，每次 bash 将明确报错");
                JevConfig::new(String::new(), model_id.to_string(), NetPolicy::default())
            }
        };
        // 带根地址：配错地址时每条 bash 都会失败并指明打到了哪台机器，
        // 日志里也得能看出实际用的是官方地址还是自定义网关。
        let cfg = cfg.with_base_url(base_url);
        log::info!(
            "命令审批引擎: Jev ({} @ {}{}{})",
            cfg.model_id,
            cfg.endpoint_url(),
            if cfg.is_custom_base_url() {
                "，自定义根地址"
            } else {
                ""
            },
            if reason_followup {
                "，人审时追问原因（多一次请求）"
            } else {
                ""
            }
        );
        match JevApprover::new(
            cfg,
            custom_prompt.to_string(),
            is_plan_mode,
            reason_followup,
        ) {
            Ok(a) => std::sync::Arc::new(a),
            Err(e) => {
                // 构造失败（HTTP 客户端建不起来）属于极端情况。这里**不静默降级
                // 成"没有审批"**：返回一个每次调用都明确报错的替身，让每条命令
                // 都拿到"审批没能进行"，而不是在无人审批的情况下执行。
                log::error!("Jev 审批者创建失败，本任务的命令都将被拦下: {}", e);
                std::sync::Arc::new(UnavailableApprover::new(e.to_string()))
            }
        }
    }

    /// 原始调用先过同一个入口。未知、越权、直接拒绝或参数无效的调用不交给
    /// 改写器，保留原有错误。已单独确认的工作流动作不能被另一插件二次改写。
    async fn propose_tool_change(
        &self,
        tc: &ToolCall,
        effective: &ToolCall,
        ctx: &ToolContext,
    ) -> Result<Option<(ToolCall, String)>, String> {
        if !self.hooks.plans_tools() || self.hooks.is_workflow_call(tc) {
            return Ok(None);
        }
        let Ok(facts) = self.resolve_call(effective, ctx) else {
            return Ok(None);
        };
        if facts.tool.validate_arguments(&effective.arguments).is_err() {
            return Ok(None);
        }
        let propose = self
            .hooks
            .plan_tool(tc, &self.registry, &self.agent_settings, ctx);
        tokio::select! {
            biased;
            () = crate::agent::tools::task_cancelled(ctx) => Err("任务已取消".into()),
            result = Box::pin(self.hooks.guard_controls(Box::pin(propose))) => result?,
        }
    }

    /// 执行一次工具调用：定档 → 预检 → 模型审批 → 人工审批 → 执行。
    ///
    /// `prefetch` = 本轮的模型审批预取（见 [`ApprovalPrefetch`]）。给了且里面有
    /// 这个调用的判定，模型审批段直接取它，不再现发一次请求；没有就照旧现判。
    pub(super) async fn dispatch(
        self: &std::sync::Arc<Self>,
        tc: &ToolCall,
        ctx: &mut ToolContext,
        event_name: &str,
        recent_messages: &[LlmMessage],
        prefetch: Option<&ApprovalPrefetch>,
        prepared: Option<&PreparedCall>,
    ) -> DispatchResult {
        let change = prepared.and_then(|p| p.change.as_ref());
        let CallFacts {
            tool,
            semantics,
            command,
            path,
            path_write,
            plan,
            auto_force_approval,
        } = match self.resolve_prepared(tc, ctx, prepared).await {
            Ok(facts) => facts,
            Err(early) => return early,
        };
        let declares_command = command.is_some();
        let effective_disposition = plan.effective_disposition;
        // 插件提出了新的执行意图，必须按最终名称和参数确认一次。与本来需要的
        // 人审合并，不能被自动模式或模型批准跳过。
        let explicit_approval = auto_force_approval || change.is_some();

        let requires_default_approval = tool.requires_approval_by_default();

        // 0.4 必填参数预检 + 0.5/0.6 写前必须已读：注定失败的调用不进审批。
        if let Err(blocked) = self
            .run_entry_prechecks(
                tc,
                tool.as_ref(),
                ctx,
                path,
                path_write,
                effective_disposition,
            )
            .await
        {
            return blocked;
        }

        // 1. 需不需要人确认 —— 模式 × 档位 × 命令名单三者的交叉点。
        //    命令类工具的结论来自 `decide_command`（它把风险评估和名单一起算完，
        //    `deny` 已经在上面短路掉了）；其余工具按自己声明的档位走。
        let assessed_needs_confirm = needs_human_confirmation(
            // 传**未折算**的模式：函数内部会自己折 Plan → Auto，但 Auto 的
            // 专用开关只该对真正的 Auto 生效。
            self.raw_approval_mode(),
            plan.command_decision.as_ref(),
            effective_disposition,
            requires_default_approval,
            &self.agent_settings,
            !declares_command && self.agent_settings.tool_approval_level(&tc.name).is_some(),
        );

        // 2. 模型审批（命令类工具；详见 `run_model_approval`）。
        let (final_needs_confirm, model_reasons) = match self
            .run_model_approval(
                tc,
                ctx,
                event_name,
                recent_messages,
                command,
                declares_command,
                &plan.resolved_approval_mode,
                effective_disposition,
                assessed_needs_confirm,
                explicit_approval,
                prefetch,
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(blocked) => return blocked,
        };

        let child = if let Some(change) = change {
            match change.child_approval(&self.state, &self.task_id, tc).await {
                Ok(child) => child,
                Err(reason) => {
                    return DispatchResult::blocked("子任务改写未通过", reason, Disposition::Deny)
                }
            }
        } else {
            None
        };
        let reasons = merge_approval_reasons(model_reasons, change.map(|c| c.reason.clone()));
        let reasons = merge_approval_reasons(reasons, child.as_ref().map(|c| c.reason.clone()));

        // 3. 人工审批（整个 dispatch 里唯一打开审批对话框的地方，详见
        //    `request_human_approval`）。
        ctx.dispatch_approved = match self
            .request_human_approval(
                tc,
                ctx,
                tool.as_ref(),
                semantics,
                command,
                declares_command,
                &plan.resolved_approval_mode,
                effective_disposition,
                plan.protected_level,
                plan.command_decision.as_ref(),
                reasons,
                final_needs_confirm || change.is_some(),
                explicit_approval,
            )
            .await
        {
            Ok(false) if change.is_some() => {
                return DispatchResult::blocked(
                    "未确认插件改写",
                    "未取得用户确认，未执行",
                    effective_disposition,
                );
            }
            Ok(approved) => approved,
            Err(blocked) => return blocked,
        };

        // 写前探测或审批可长时间等待。失效时不再把最终操作交给 beforeTool。
        if self.hooks.checks_tools() {
            if let Err(blocked) = task_directory::verify_context(ctx).await {
                return blocked;
            }
            let source = match self
                .hooks
                .workflow_hook_input(tc, tool.task_directory_input(), ctx)
            {
                Ok(source) => source,
                Err(reason) => {
                    return DispatchResult::blocked("流程确认已失效", reason, Disposition::Deny);
                }
            };
            let hook_call = source.as_ref().unwrap_or(tc);
            tokio::select! {
                biased;
                () = crate::agent::tools::task_cancelled(ctx) => {
                    return DispatchResult::cancelled_before_start(effective_disposition);
                }
                decision = self.hooks.check_approved_tool(&self.registry, hook_call, change) => {
                    if let Err(reason) = decision {
                        return DispatchResult::blocked("插件已拦截", reason, effective_disposition);
                    }
                }
            }
        }

        if let Some(change) = change {
            if child.is_some()
                && change.child_approval(&self.state, &self.task_id, tc).await != Ok(child)
            {
                return DispatchResult::blocked(
                    "子任务绑定已变化",
                    "子任务使用的模式或模型已变化，未执行，请重新确认",
                    effective_disposition,
                );
            }
        }

        // 写前探测、审批或插件检查之后，实际调用前再次复核授权。
        if let Err(blocked) = task_directory::verify_context(ctx).await {
            return blocked;
        }

        // 人审放行、模型现判和预取命中都经过这道检查。停止先拿到任务锁时，
        // 不允许把已停止的任务切回执行态，更不能再调用工具。
        if !set_task_status(
            &self.state,
            &self.task_id,
            crate::agent::task::AgentStatus::Executing,
        ) {
            return DispatchResult::cancelled_before_start(effective_disposition);
        }
        ctx.invoke_tool = self.nested_invoker(ctx, &tool);
        let out = if self.hooks.manages_query(tool.as_ref()) {
            // 只有明确标记的只读查询进入可中断分支，命令、写入、收费服务无此路径。
            let ctx = &*ctx;
            let query = self.hooks.run_query(&tc.name, || async {
                // 查询策略可能在等待后重试；一次批准不代表目录仍有效。
                ctx.verify_task_context().await?;
                tool.execute(tc.arguments.clone(), ctx).await
            });
            tokio::select! {
                biased;
                () = crate::agent::tools::task_cancelled(ctx) => {
                    return DispatchResult::cancelled_before_start(effective_disposition);
                }
                result = Box::pin(self.hooks.guard_controls(Box::pin(query))) => match result.and_then(|value| value) {
                    Ok(out) => out,
                    Err(reason) => return DispatchResult::blocked("查询策略未通过", reason, Disposition::Deny),
                }
            }
        } else {
            tool.execute(tc.arguments.clone(), ctx)
                .await
                .unwrap_or_else(|e| {
                    ToolOutput::fail(format!("{} (error)", tc.name), format!("tool error: {e}"))
                })
        };
        // 只有宿主实际读取或写入过的路径才算已观察。替换工具可以返回自己的
        // 数据，但这不能为后续编辑或覆盖服务器上的同名文件解锁。
        if out.success && tool.plugin_extension().is_none() {
            if let Some(path) = path {
                self.read_files
                    .write()
                    .insert(observed_path(path, has_task_directory(ctx)));
            }
        }
        let mut result = DispatchResult::from_tool_output(out, effective_disposition);
        result.executed = true;
        result
    }

    /// 计划更新和取消仍可能纠正结果，观察者只接收最终成败。
    pub(super) fn notify_tool_result(&self, call: &ToolCall, result: &DispatchResult) {
        if result.executed {
            self.hooks.after_tool(&call.name, result.success);
        }
    }

    /// `dispatch` 的定档段：找到工具、取出命令文本与路径、合成最终档位（含「直接
    /// 拒绝」短路），算出 Auto 的强制审批开关。
    ///
    /// 单独提出来，是因为模型审批预取（[`Self::prefetch_approval`]）必须和真正
    /// 执行时**用同一套判据**决定「这条调用要不要过模型审批、拿什么去审」——
    /// 两边各写一份，迟早会出现「预取审了 A、执行时审的是 B」。
    #[allow(clippy::result_large_err)]
    fn resolve_call<'t>(
        &self,
        tc: &'t ToolCall,
        ctx: &ToolContext,
    ) -> Result<CallFacts<'t>, DispatchResult> {
        let Some(tool) = self.registry.get(&tc.name) else {
            return Err(DispatchResult::unknown(&tc.name));
        };
        if !self.hooks.allows_tool(&tc.name) {
            return Err(DispatchResult::blocked(
                "工具未向本轮开放",
                "当前插件模式没有开放此工具，请使用本轮提供的工具。",
                Disposition::Deny,
            ));
        }
        // 评测沙箱（只存在于测试编译）：作用在用户本机的工具不放行，见 `eval_runner`。
        #[cfg(test)]
        if let Some(reason) = crate::eval_runner::host_side_block(&tc.name) {
            return Err(DispatchResult {
                executed: false,
                summary: format!("{} (eval: host side unavailable)", tc.name),
                output: reason,
                success: false,
                blocked: true,
                was_timeout: false,
                was_aborted: false,
                metadata: None,
                image_paths: None,
                disposition: tool.disposition(),
            });
        }
        // 参数语义来自内置工具声明表（`tools/mod.rs` 的 BUILTIN_TOOLS_*）：
        // 哪个参数键是命令、哪个是路径、会不会写路径。
        // 动态工具（skill / MCP）没有条目 → 走通用路径。
        let semantics = self.registry.semantics(&tc.name);
        let command = semantics
            .and_then(|s| s.command_arg)
            .and_then(|key| tc.arguments.get(key))
            .and_then(|v| v.as_str());
        let declares_command = command.is_some();
        let path = semantics
            .and_then(|s| s.path_arg)
            .and_then(|key| tc.arguments.get(key))
            .and_then(|v| v.as_str());
        let path_write = semantics.map(|s| s.path_write).unwrap_or(PathWrite::None);

        // 处置档位合成（三个来源按严取一）+「直接拒绝」短路。
        let plan = self.resolve_call_disposition(
            tc,
            tool.as_ref(),
            ctx,
            command,
            declares_command,
            path,
            path_write,
        )?;
        // Auto 的「强制审批仍要问人」开关：只对**真正的 Auto** 生效，不能顺着
        // `effective_approval_mode` 把「默认静默的 Plan」也算进来。也只有
        // `ForceApproval` 这一档会被它放行到人工。
        let auto_force_approval = matches!(self.raw_approval_mode(), AgentMode::Auto)
            && self.agent_settings.auto_mode_force_approval
            && plan.effective_disposition == Disposition::ForceApproval;

        Ok(CallFacts {
            tool,
            semantics,
            command,
            path,
            path_write,
            plan,
            auto_force_approval,
        })
    }

    /// 为本轮的工具调用备好模型审批预取的「信箱」。
    ///
    /// 返回 `None` = 这一轮不值得预取：没开模型审批，或只有一个调用（一个调用
    /// 没有可并行的对象，照旧在执行时现判，路径与以前逐字一致）。否则返回
    /// 预取表与每个调用（按 `calls` 顺序）对应的投递端，交给
    /// [`Self::prefetch_approval`] 逐个填。
    pub(crate) fn plan_approval_prefetch(
        &self,
        calls: &[ToolCall],
    ) -> Option<(ApprovalPrefetch, Vec<ApprovalSlot>)> {
        if self.approver.is_none() || calls.len() < 2 {
            return None;
        }
        let mut pending = std::collections::HashMap::with_capacity(calls.len());
        let mut slots = Vec::with_capacity(calls.len());
        for tc in calls {
            let (tx, rx) = tokio::sync::oneshot::channel();
            pending.insert(tc.id.clone(), rx);
            slots.push(ApprovalSlot(tx));
        }
        Some((
            ApprovalPrefetch {
                pending: parking_lot::Mutex::new(pending),
            },
            slots,
        ))
    }

    /// 提前做一个调用的模型审批，结果投进 `slot`，等 `dispatch` 轮到它时取用。
    ///
    /// 只做**与执行顺序无关**的那部分：定档（`resolve_call`）与必填参数检查都是
    /// 纯函数，拿到的结论和执行时一样；「写前必须已读」依赖同轮前面调用的结果，
    /// 这里不碰，仍由 `dispatch` 按顺序做（命令类工具也没有写路径声明）。
    /// 不该过模型审批的调用（非命令工具、直接拒绝、参数不全）什么都不发，`slot`
    /// 随之丢弃 —— `dispatch` 那边本来就不会走到模型审批段。
    pub(super) async fn prefetch_approval(
        &self,
        tc: &ToolCall,
        ctx: &mut ToolContext,
        event_name: &str,
        recent_messages: &[LlmMessage],
        slot: ApprovalSlot,
        prepared: Option<&PreparedCall>,
    ) {
        let Some(approver) = self.approver.as_deref() else {
            return;
        };
        let Ok(facts) = self.resolve_prepared(tc, ctx, prepared).await else {
            return;
        };
        let Some(command) = facts.command else {
            return;
        };
        if facts.tool.validate_arguments(&tc.arguments).is_err() {
            return;
        }
        let explicit_approval =
            facts.auto_force_approval || prepared.is_some_and(|p| p.change.is_some());
        let verdict = self
            .judge_command(
                approver,
                tc,
                ctx,
                event_name,
                recent_messages,
                command,
                &facts.plan.resolved_approval_mode,
                facts.plan.effective_disposition,
                explicit_approval,
            )
            .await;
        let _ = slot.0.send(PrefetchedVerdict {
            command: command.to_string(),
            disposition: facts.plan.effective_disposition,
            auto_force_approval: explicit_approval,
            verdict,
        });
    }

    /// 处置档位合成段 —— 本次调用的最终档位，与「直接拒绝」短路。
    ///
    /// 纯提取自 `dispatch`（原 393-444 行）：参数就是原来的捕获变量，判定顺序、
    /// 档位文案与错误路径逐字节保持。
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::result_large_err)]
    fn resolve_call_disposition(
        &self,
        tc: &ToolCall,
        tool: &dyn AgentTool,
        ctx: &ToolContext,
        command: Option<&str>,
        declares_command: bool,
        path: Option<&str>,
        path_write: PathWrite,
    ) -> Result<ResolvedDisposition, DispatchResult> {
        // 处置档位有三个来源，按严取一：
        //   1. 命令类工具 —— 按命令文本现算（`decide_command`，与设置页的
        //      「命令测试」共用同一份判定，否则会出现"测出来一个样、跑起来一个样"）
        //   2. 写路径类工具写到受保护路径 → 强制审批
        //   3. 其余 → 工具自己声明的档位
        let resolved_approval_mode = self.resolved_approval_mode();
        let command_decision = declares_command.then(|| {
            let source = match ctx.task_target.as_deref() {
                Some(TaskTarget::Command(raw)) => ctx
                    .task_context
                    .as_ref()
                    .and_then(|snapshot| snapshot.directory())
                    .map(|dir| (dir, raw.as_str())),
                _ => None,
            };
            decide_command_in(
                command.unwrap_or(""),
                &resolved_approval_mode,
                &self.agent_settings,
                ctx.policy.as_deref(),
                source,
            )
        });
        // 写到受保护路径时的档位来自规则表（默认强制审批，用户可改档/关闭）。
        let mut protected_level = protected_path_level(path, path_write, ctx.policy.as_deref());
        if let Some(TaskTarget::Path(raw)) = ctx.task_target.as_deref() {
            // 例如自定义规则可以保护相对路径；加上目录不应取消原有保护。
            protected_level = protected_level.max(protected_path_level(
                Some(raw),
                path_write,
                ctx.policy.as_deref(),
            ));
            if let Some(path) = path.filter(|_| path_write != PathWrite::None) {
                protected_level = protected_level.max(protected_path_level(
                    Some(&task_directory::risk_path(path)),
                    path_write,
                    ctx.policy.as_deref(),
                ));
            }
        }
        let mut effective_disposition = resolve_disposition(
            command_decision.as_ref().map(|d| d.disposition),
            tool.disposition(),
            protected_level == Some(Disposition::ForceApproval),
        );
        if let Some(level) = protected_level {
            effective_disposition = effective_disposition.max(level);
        }
        // 用户给这个工具定的档位（设置页「需要审批的工具」）：与前面几个来源取最严。
        // 「请求审批」不抬高档位（它只让 Agent / Plan 下多问一次，见
        // `needs_human_confirmation` 的 `tool_level_asks`）；「强制审批」「直接拒绝」
        // 要进档位，Auto 的强制审批开关与 Deny 的短路才认得到它。
        // 命令类工具不读这张表：它们的审批完全由命令规则与
        // 命令确认方式决定，设置页里 bash 那一行是只读的、指向命令规则。
        if !declares_command {
            if let Some(level) = self.agent_settings.tool_approval_level(&tc.name) {
                effective_disposition = effective_disposition.max(level);
            }
        }

        // 直接拒绝：不执行、不弹窗，把原因回给模型（它得知道踩的是哪一步才改得回来）。
        //
        // 检查最终档位，确保不带命令文本的工具也能被拒绝。
        if effective_disposition == Disposition::Deny {
            let reason = command_decision
                .as_ref()
                .filter(|d| d.disposition == Disposition::Deny)
                .map(|d| d.reason_with_rule())
                .unwrap_or_else(|| {
                    format!(
                        "工具 `{}` 的处置档位是「直接拒绝」，未执行。请不要原样重试，改用其他方式完成目标。",
                        tc.name
                    )
                });
            let summary = if declares_command {
                format!("$ {}", command.unwrap_or(""))
            } else {
                tc.name.clone()
            };
            return Err(DispatchResult::blocked(summary, reason, Disposition::Deny));
        }

        Ok(ResolvedDisposition {
            effective_disposition,
            command_decision,
            resolved_approval_mode,
            protected_level,
        })
    }

    /// 预检段 —— 必填参数校验 + 写前必须已读：注定失败的调用在这里直接失败，
    /// 不进入任何审批流程。
    ///
    /// 纯提取自 `dispatch`（原 448-500 行）：顺序与 await 位置不变，读 guard
    /// 依旧不跨 `.await`。
    async fn run_entry_prechecks(
        &self,
        tc: &ToolCall,
        tool: &dyn AgentTool,
        ctx: &ToolContext,
        path: Option<&str>,
        path_write: PathWrite,
        effective_disposition: Disposition,
    ) -> Result<(), DispatchResult> {
        // 0.4 必填参数预检：参数不合格的调用既不弹审批、也不占用模型审批。
        //     与上面写前必须已读同一个道理——用户不该为一次注定失败的调用点批准，
        //     点完还得看它失败、等模型补参数后**再点一次**。
        if let Err(message) = tool.validate_arguments(&tc.arguments) {
            return Err(DispatchResult::from_tool_output(
                ToolOutput::fail(tc.name.clone(), message),
                effective_disposition,
            ));
        }

        // 0.5 / 0.6 写前必须已读：注定失败的写会直接失败并提示先读取，不进入审批
        // 流程（不值得让用户为一次注定失败的调用点确认）。强度由声明决定：
        //   Edit      —— 改写既有文件，目标必须已读过；
        //   Overwrite —— 覆盖已存在的目标前要求已读过，新建放行。
        // 「目标存不存在」这一问是**机器相关**的：先问工具（本机写工具会用本机
        // stat 回答），工具不回答（动态工具 / 远端工具）才回落到 SFTP stat。
        let task_directory = has_task_directory(ctx);
        match path_write {
            PathWrite::Edit => {
                if let Some(path) = path {
                    if !path_was_read(&self.read_files.read(), path, task_directory) {
                        return Err(DispatchResult::from_tool_output(
                            ToolOutput::fail(
                                format!("edit {}", path),
                                read_before_edit_error(path),
                            ),
                            effective_disposition,
                        ));
                    }
                }
            }
            PathWrite::Overwrite => {
                if let Some(path) = path {
                    // 已读判定单独一句：parking_lot 的读 guard 不能带过下面的 `.await`。
                    let already_read = path_was_read(&self.read_files.read(), path, task_directory);
                    if !already_read {
                        let exists = match tool.target_exists(ctx, &tc.arguments).await {
                            Some(exists) => exists,
                            None => remote_file_exists(&ctx.ssh, &ctx.session_id, path).await,
                        };
                        if exists {
                            return Err(DispatchResult::from_tool_output(
                                ToolOutput::fail(
                                    format!("write {}", path),
                                    read_before_write_error(path),
                                ),
                                effective_disposition,
                            ));
                        }
                    }
                }
            }
            PathWrite::Write => {
                // 纯写入（`upload_file`）：内容来自外部文件，没有「先读远端文本」
                // 这一步可做；受保护路径已在定档时单独查过。
            }
            PathWrite::None => {}
        }
        Ok(())
    }

    /// 模型审批段 —— 命令类工具在配置了审批引擎时先过一遍模型判定。模型只能
    /// 判，不能改写命令；返回并集后的「要不要人确认」与模型给的理由，模型
    /// `Block` / 判定失败在这里短路。
    ///
    /// 判定本身在 [`Self::judge_command`]。同一轮有多个调用时，判定已经由
    /// 预取并行发出（[`ApprovalPrefetch`]），这里只取结果；取不到（没预取、
    /// 预取时它不该审、或预取后命令文本 / 档位变了）就现判一次，结论语义不变。
    #[allow(clippy::too_many_arguments)]
    async fn run_model_approval(
        &self,
        tc: &ToolCall,
        ctx: &ToolContext,
        event_name: &str,
        recent_messages: &[LlmMessage],
        command: Option<&str>,
        declares_command: bool,
        resolved_approval_mode: &AgentMode,
        effective_disposition: Disposition,
        assessed_needs_confirm: bool,
        auto_force_approval: bool,
        prefetch: Option<&ApprovalPrefetch>,
    ) -> Result<(bool, Option<Vec<String>>), DispatchResult> {
        // 2. Model-based approval — runs for tools that declare a command
        //    argument (i.e. `bash`) when an approver is configured, regardless
        //    of whether the risk assessment requires human approval. The model can only
        //    judge; it cannot rewrite the command.
        //    Reuses the agent's normal model + retry path; failure after retries
        //    is surfaced as a blocked tool result.
        let mut final_needs_confirm = assessed_needs_confirm;
        let mut model_reasons: Option<Vec<String>> = None;

        if declares_command {
            if let Some(approver) = self.approver.as_deref() {
                let cmd = command.unwrap_or("");
                let prefetched = match prefetch.and_then(|p| p.take(&tc.id)) {
                    // 投递端被丢弃（预取判定它不该审，或预取被取消）→ 现判。
                    Some(rx) => rx.await.ok(),
                    None => None,
                };
                // 预取用的输入必须和现在一字不差才能用它的结论：命令文本、档位
                // （设置在两次定档之间被改过会让它变）、Auto 强制审批开关。
                // 对不上就丢掉重判 —— 审批结论绝不能张冠李戴。
                let reusable = prefetched.filter(|p| {
                    p.command == cmd
                        && p.disposition == effective_disposition
                        && p.auto_force_approval == auto_force_approval
                });
                let verdict = match reusable {
                    Some(p) => p.verdict,
                    None => {
                        self.judge_command(
                            approver,
                            tc,
                            ctx,
                            event_name,
                            recent_messages,
                            cmd,
                            resolved_approval_mode,
                            effective_disposition,
                            auto_force_approval,
                        )
                        .await
                    }
                };
                match verdict {
                    ModelVerdict::Proceed => {}
                    ModelVerdict::RouteToHuman(reasons) => {
                        final_needs_confirm = true;
                        model_reasons = reasons;
                    }
                    ModelVerdict::Blocked(blocked) => return Err(blocked),
                }
            }
        }

        Ok((final_needs_confirm, model_reasons))
    }

    /// 问一次审批模型，并把结论换算成调度语义（事件也在这里发）。
    ///
    /// 只依赖调用本身与任务级的静态配置，**不依赖同轮其它调用的执行结果**：
    /// 同一轮的工具结果要等整轮跑完才写回历史，所以第 N 个调用不论是现判还是
    /// 和前面的调用一起预判，审批模型看到的上下文都是同一份。这正是它能并行的前提。
    ///
    /// 事件按**实际结果**发：开判时 `modelApprovalStart`，出结论时
    /// `modelApprovalDone`（并行预判时，后面的调用可能先于前面的出结论，卡片上
    /// 就先看到它的判定，这是真实发生的顺序）。
    #[allow(clippy::too_many_arguments)]
    async fn judge_command(
        &self,
        approver: &dyn CommandApprover,
        tc: &ToolCall,
        ctx: &ToolContext,
        event_name: &str,
        recent_messages: &[LlmMessage],
        cmd: &str,
        resolved_approval_mode: &AgentMode,
        effective_disposition: Disposition,
        auto_force_approval: bool,
    ) -> ModelVerdict {
        // Signal the frontend that model approval is in progress.
        emit_event(
            &ctx.app_handle,
            event_name,
            ModelApprovalStartEvent {
                event_type: "modelApprovalStart".to_string(),
                tool_call_id: tc.id.clone(),
            },
        );

        // 现判与并行预取共用这里。只中断审批，已开始的工具仍走自己的清理流程。
        let result = tokio::select! {
            biased;
            () = crate::agent::tools::task_cancelled(ctx) => {
                return ModelVerdict::Blocked(DispatchResult::cancelled_before_start(
                    effective_disposition,
                ));
            }
            result = self.hooks.guard_controls(approver.evaluate(cmd, recent_messages)) =>
                result.unwrap_or_else(|reason| Err(AppError::Agent(reason))),
        };
        let judgement = match result {
            Ok(judgement) => judgement,
            Err(e) => {
                let err_msg = e.to_string();
                emit_event(
                    &ctx.app_handle,
                    event_name,
                    ModelApprovalDoneEvent {
                        event_type: "modelApprovalDone".to_string(),
                        tool_call_id: tc.id.clone(),
                        decision: "error".to_string(),
                        reasons: vec![err_msg.clone()],
                        engine: None,
                        confidence: None,
                    },
                );
                return ModelVerdict::Blocked(DispatchResult::blocked(
                    format!("$ {}", cmd),
                    format!("模型审批失败: {}", err_msg),
                    effective_disposition,
                ));
            }
        };

        // 判定元信息只用于**展示**（弹窗上标注这次是谁判的、把握多大）。下面的
        // 分支只看 `decision`——置信度不参与任何判定，两个引擎的决策语义因此完全等价。
        let engine = Some(judgement.engine.to_string());
        let confidence = judgement.confidence;
        let done = |decision: &str, reasons: Vec<String>| ModelApprovalDoneEvent {
            event_type: "modelApprovalDone".to_string(),
            tool_call_id: tc.id.clone(),
            decision: decision.to_string(),
            reasons,
            engine: engine.clone(),
            confidence,
        };
        match judgement.decision {
            ModelApprovalDecision::Block(rs) => {
                emit_event(&ctx.app_handle, event_name, done("block", rs.clone()));
                let reason = if rs.is_empty() {
                    "模型审批阻止".to_string()
                } else {
                    format!("模型审批阻止: {}", rs.join("; "))
                };
                let hint =
                    "\n如果你认为这个命令是被冤枉阻止的，请先解释你的理由，然后重新尝试执行。";
                ModelVerdict::Blocked(DispatchResult::blocked(
                    format!("$ {}", cmd),
                    format!("{}{}", reason, hint),
                    effective_disposition,
                ))
            }
            ModelApprovalDecision::RouteToHuman(rs) => {
                // 判据与「开不开窗」同源（`can_ask_human`）：没有人工介入的场合，
                // "转人审"就没有落点。Auto 下这一档的实际结果就是放行，事件按
                // **实际结果**发 `approve` —— 否则工具卡上会一直挂着「模型建议人工
                // 审批」，而根本没有问过任何人，用户会以为自己漏掉了什么。模型的
                // 原判据留在日志里备查。
                if can_ask_human(resolved_approval_mode, true, auto_force_approval) {
                    // Agent 模式弹窗（Plan 默认也走 Auto 那一支，除非开了
                    // 「Plan 模式也需要审批」——判定同样遵循 `resolved_approval_mode`）。
                    emit_event(
                        &ctx.app_handle,
                        event_name,
                        done("route_to_human", rs.clone()),
                    );
                    ModelVerdict::RouteToHuman(if rs.is_empty() { None } else { Some(rs) })
                } else {
                    log::info!(
                        "模型审批判定 route_to_human，但当前模式没有人工介入的落点，直接放行：$ {}",
                        cmd
                    );
                    emit_event(&ctx.app_handle, event_name, done("approve", vec![]));
                    ModelVerdict::Proceed
                }
            }
            ModelApprovalDecision::Approve => {
                emit_event(&ctx.app_handle, event_name, done("approve", vec![]));
                ModelVerdict::Proceed
            }
        }
    }

    /// 人工审批段 —— 打开审批对话框（预演、状态迁移、拒绝路径都在这里）。
    ///
    /// 仅用户点击同意才返回 true。无需人工审批返回 false，拒绝或失效直接中止。
    #[allow(clippy::too_many_arguments)]
    async fn request_human_approval(
        &self,
        tc: &ToolCall,
        ctx: &ToolContext,
        tool: &dyn AgentTool,
        semantics: Option<ToolSemantics>,
        command: Option<&str>,
        declares_command: bool,
        resolved_approval_mode: &AgentMode,
        effective_disposition: Disposition,
        protected_level: Option<Disposition>,
        command_decision: Option<&CommandDecision>,
        model_reasons: Option<Vec<String>>,
        final_needs_confirm: bool,
        auto_force_approval: bool,
    ) -> Result<bool, DispatchResult> {
        // 3. Human approval —— 整个 dispatch 里**唯一**打开审批对话框的地方。
        //
        //    所有来源（档位判定、模型转人审、插件改写）共用一次最终确认。
        if can_ask_human(
            resolved_approval_mode,
            final_needs_confirm,
            auto_force_approval,
        ) {
            let mut approval_metadata = tool.approval_metadata();
            // WebView 的 number 会舍入大整数。审批必须展示真正将交给插件的对象 ID。
            if let Some(metadata) = approval_metadata.as_mut() {
                if metadata.get("kind").and_then(serde_json::Value::as_str)
                    == Some("pluginApproval")
                {
                    if let Ok(text) = serde_json::to_string_pretty(&tc.arguments) {
                        metadata["argumentsJson"] = serde_json::Value::String(text);
                    }
                }
            }

            // 需要预演的工具（远端 `edit_file` / `write_file` 与本机 `local_*`）
            // 先做一次预读 + 校验再问用户：会让 execute() 失败的调用不该打开审批
            // 对话框。
            //
            // 预演是**机器相关**的：先问工具（本机编辑工具读的是用户自己电脑上那个
            // 文件），工具不回答（动态工具）才回落到远端实现（读 SFTP 上的同名路径）。
            // 失败走同一分支：这与远端现状一致 —— 预演失败 = 这次调用注定失败，
            // 直接把原因回给模型，不弹一个注定失败的审批。
            if semantics
                .map(|s| s.preview_before_approval)
                .unwrap_or(false)
            {
                // 文件存在性探测之后，预演还会另行读取远程内容。
                task_directory::verify_context(ctx).await?;
                let preview = match tool.preview_write(ctx, &tc.arguments).await {
                    Some(result) => result,
                    None => {
                        crate::agent::tools::file_ops::preview_edit_for_approval(
                            &ctx.ssh,
                            &ctx.session_id,
                            &tc.arguments,
                        )
                        .await
                    }
                };
                match preview {
                    Ok(meta) => approval_metadata = Some(meta),
                    Err(e) => {
                        return Err(DispatchResult {
                            executed: false,
                            summary: e.summary,
                            output: e.message,
                            success: false,
                            blocked: false,
                            was_timeout: false,
                            was_aborted: false,
                            metadata: None,
                            image_paths: None,
                            disposition: effective_disposition,
                        });
                    }
                }
            }

            if !set_task_status(
                &self.state,
                &self.task_id,
                crate::agent::task::AgentStatus::WaitingApproval,
            ) {
                return Err(DispatchResult::cancelled_before_start(
                    effective_disposition,
                ));
            }
            // 受保护路径这一层没有 `command_decision`（写文件类工具不走命令文本），
            // 它自己的理由与规则 id 在这里补上；否则弹窗只剩「强制审批」一个标签。
            let protected_reason =
                protected_level.map(|_| PROTECTED_PATH_APPROVAL_REASON.to_string());
            let approval_reasons = merge_approval_reasons(
                merge_approval_reasons(
                    model_reasons,
                    command_decision.map(|d| d.reason_with_rule()),
                ),
                protected_reason,
            );
            let mut rule_ids: Vec<String> = command_decision
                .map(|d| d.hits.iter().map(|h| h.rule_id.clone()).collect())
                .unwrap_or_default();
            if protected_level.is_some() && !rule_ids.iter().any(|id| id == "protected_paths") {
                rule_ids.push("protected_paths".to_string());
            }
            #[cfg(target_os = "android")]
            let approval_metadata = ctx.approval_endpoint(&tc.name, approval_metadata);
            let approval = self.approval.request_approval(
                self.task_id.clone(),
                ctx.session_id.clone(),
                ctx.task_id
                    .as_deref()
                    .and_then(|tid| {
                        self.state
                            .agent_tasks
                            .read()
                            .get(tid)
                            .map(|t| t.conversation_id.clone())
                    })
                    .unwrap_or_default(),
                tc.id.clone(),
                &tc.name,
                tc.arguments.clone(),
                effective_disposition,
                approval_reasons.as_deref(),
                approval_metadata,
                // 命中的风险规则：审批弹窗据此告诉用户"是哪几条规则要你点头"，并给出调整入口。
                rule_ids,
            );
            let answer = self.hooks.guard_controls(approval).await;
            if !set_task_status(
                &self.state,
                &self.task_id,
                crate::agent::task::AgentStatus::Executing,
            ) {
                return Err(DispatchResult::cancelled_before_start(
                    effective_disposition,
                ));
            }
            let answer = answer.map_err(|reason| {
                DispatchResult::blocked("插件授权已变化", reason, effective_disposition)
            })?;
            if !answer.approved {
                // 命令类工具的摘要用 `$ cmd`（用户看到的是被拒的那条命令），
                // 其余用工具名。
                let summary = if declares_command {
                    format!("$ {}", command.unwrap_or(""))
                } else {
                    tc.name.clone()
                };
                return Err(DispatchResult::blocked(
                    summary,
                    rejection_message(answer.reason.as_deref()),
                    effective_disposition,
                ));
            }
            return Ok(true);
        }
        Ok(false)
    }
}

fn set_task_status(
    state: &AppState,
    task_id: &str,
    status: crate::agent::task::AgentStatus,
) -> bool {
    state
        .agent_tasks
        .write()
        .get_mut(task_id)
        .is_some_and(|task| task.status.is_running() && task.transition_to(status))
}

fn has_task_directory(ctx: &ToolContext) -> bool {
    !ctx.local_side
        && ctx
            .task_context
            .as_ref()
            .is_some_and(|s| s.directory().is_some())
}

/// 风险评估会额外检查折叠后的路径，但远端可能经过符号链接。
/// 读取 `/link/../a` 不能授权覆盖 `/a`，反之亦然。
fn observed_path(path: &str, task_directory: bool) -> String {
    if !task_directory || !path.starts_with('/') {
        return crate::agent::risk::normalize_path(path);
    }
    let mut key = String::new();
    for part in path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
    {
        key.push('/');
        key.push_str(part);
    }
    key
}

fn path_was_read(
    read_files: &std::collections::HashSet<String>,
    path: &str,
    task_directory: bool,
) -> bool {
    read_files.contains(&observed_path(path, task_directory))
}

/// read-before-edit 拦截时的固定错误文案（xxx 为本次 edit 传入的 path）。
fn read_before_edit_error(path: &str) -> String {
    format!(
        "错误：编辑操作需要先读取\"{}\" —— 请先读取该文件，然后再重试。",
        path
    )
}

/// read-before-overwrite 拦截时的固定错误文案（xxx 为本次 write 传入的 path）。
fn read_before_write_error(path: &str) -> String {
    format!(
        "错误：覆盖已有文件需要先读取\"{}\" —— 请先读取该文件，然后再重试。",
        path
    )
}

/// 一条命令的最终处置结论。
pub(crate) struct CommandDecision {
    pub disposition: Disposition,
    /// 一句话说明为什么是这个档位（拒绝时回给模型，其余情况显示在审批弹窗/设置页）。
    pub reason: String,
    pub requires_confirmation: bool,
    /// 决定这个档位的风险规则（规则表 id，或自定义规则 id）；档位来自命令名单时为 `None`。
    pub rule_id: Option<String>,
    /// 同上，给人看的名字。
    pub rule_title: Option<String>,
    /// 这条命令命中的全部风险规则，设置页「命令测试」展示用。
    pub hits: Vec<RuleHit>,
}

impl CommandDecision {
    /// 理由 + 命中规则的名字：审批弹窗与回给模型的拒绝说明用它，
    /// 用户（和模型）才知道该去哪条规则调整。
    pub(crate) fn reason_with_rule(&self) -> String {
        match &self.rule_title {
            Some(title) if !self.reason.is_empty() => format!("{}（规则：{}）", self.reason, title),
            _ => self.reason.clone(),
        }
    }
}

/// 写路径类工具这次要写的路径命中受保护路径时，返回规则表里 `protected_paths`
/// 的当前档位；其余情况返回 `None`。
///
/// 纯函数，便于单测：`dispatch` 依赖 SSH 会话与 `AppHandle`，跑不起来。它只回答
/// 「受保护路径这一层有没有意见」，与命令文本、工具声明、工具档位表的合成在
/// [`resolve_call_disposition`] 里完成。
fn protected_path_level(
    path: Option<&str>,
    path_write: PathWrite,
    policy: Option<&SecurityPolicy>,
) -> Option<Disposition> {
    let path = path?;
    let policy = policy?;
    (path_write != PathWrite::None && policy.is_protected_path(path))
        .then(|| policy.protected_path_level())
}

/// 一次工具调用的最终处置档位 —— **三个来源按严取一**。
///
///   1. `command_disposition` —— 命令文本算出来的档位（没有命令时为 `None`）
///   2. `protected_path_write` —— 写路径类工具写到受保护路径 → 强制审批
///   3. `declared` —— 工具自己声明的档位
pub(crate) fn resolve_disposition(
    command_disposition: Option<Disposition>,
    declared: Disposition,
    protected_path_write: bool,
) -> Disposition {
    let mut worst = declared;
    if protected_path_write {
        worst = worst.max(Disposition::ForceApproval);
    }
    if let Some(from_command) = command_disposition {
        worst = worst.max(from_command);
    }
    worst
}

/// 审批判定实际使用的模式 —— **Plan 默认与 Auto 同档**。
///
/// 规划阶段绝大多数命令是只读研究（`ls` / `grep` / `tail`…），逐条弹窗是纯摩擦，
/// 所以关掉「Plan 模式也需要审批」时 Plan 复用 Auto 那一套判定，而不是另写一份：
/// 两边都一次不问（`Deny` 的提前短路照旧，它不看模式）。打开开关则原样返回
/// `Plan`，走命令名单与人工审批。
///
/// 幂等 —— `decide_command` / `needs_human_confirmation` 内部也调它，所以设置页的
/// 「命令测试」直接传 `Plan` 进来时，结论与真实执行一致（那两处曾经不一致过）。
///
/// 折的范围是**整个审批层**，不止 bash：Plan 工具集里唯一声明 `Approval` 的非命令类
/// 工具（`job_kill`）同样随之静默，与它在 Auto 下一致。`ForceApproval` 在 `decide_command`
/// 里仍照算（档位不受模式影响），只是到了 `needs_human_confirmation` 才因为 Auto 而不问；
/// `Deny` 两处都不受影响。Auto 的 `auto_mode_force_approval` 例外口只对**真正的
/// Auto** 生效，Plan 折成的 Auto 不继承（`needs_human_confirmation` 据此看原始模式）。
pub(crate) fn effective_approval_mode(mode: &AgentMode, settings: &AgentModeSettings) -> AgentMode {
    match mode {
        AgentMode::Plan if !settings.plan_mode_requires_approval => AgentMode::Auto,
        other => other.clone(),
    }
}

/// 命令文本评估出的档位 + 模式 + 命令名单 → 这条命令要不要确认（`decide_command` 的核心）。
///
/// 单独成函数是为了设置页的「什么时候问你」总览表（`agent_approval_overview`）：
/// 表里的每个格子都是拿「某一档 × 某个模式」直接喂进这里再喂 `needs_human_confirmation`
/// 算出来的，不另抄一份逻辑，所以这里一改表自动跟着变。`cmd` 只有档位是「放行 / 请求审批」
/// 且走到命令名单时才用得上（白名单按基础命令名匹配）。
pub(crate) fn command_requires_confirmation(
    disposition: Disposition,
    cmd: &str,
    mode: &AgentMode,
    settings: &AgentModeSettings,
) -> bool {
    match disposition {
        Disposition::Deny => false,
        // 强制审批不看模式、不看名单：命中了就是要人点头（Auto 下问不问由
        // `needs_human_confirmation` 另算）。
        Disposition::ForceApproval => true,
        Disposition::Allow | Disposition::Approval => match effective_approval_mode(mode, settings)
        {
            AgentMode::Auto => false,
            AgentMode::Plan | AgentMode::Agent => {
                disposition == Disposition::Approval || command_list_requires_confirm(cmd, settings)
            }
        },
    }
}

/// 给一条命令下结论：**风险评估 + 命令名单一起算，这是唯一一份实现**。
///
/// dispatcher 用它决定要不要拦、要不要弹窗，设置页的「命令测试」也用它 —— 那两处
/// 曾经各写了一份，导致设置页测出来的结论和真实执行时的行为可以不一样（设置页那
/// 份甚至完全不看风险评估）。改这里就是改两处。
///
/// 四档的产生方式：
///   - `Deny` —— 灾难模式判定 + 「该淘汰的写法」（按名字批量杀进程、管道进
///     shell、`source`/藏变量执行）都能产出；不征求意见，理由里写明替代写法，
///     模型会照着换
///   - `ForceApproval` —— 系统级命令 / 受保护路径 …，覆盖命令名单：Agent / Plan
///     （开了「Plan 模式也需要审批」时）下必须人点一次，Auto 下不问
///   - `Approval` —— sudo 包装保底抬到这一档（`base_assessment`）；普通模式下也由
///     命令名单产生，且会被名单降成放行
///   - `Allow` —— 其余交命令名单定（白名单命中就放行）
pub(crate) fn decide_command(
    cmd: &str,
    mode: &AgentMode,
    settings: &AgentModeSettings,
    policy: Option<&SecurityPolicy>,
) -> CommandDecision {
    decide_command_in(cmd, mode, settings, policy, None)
}

fn decide_command_in(
    cmd: &str,
    mode: &AgentMode,
    settings: &AgentModeSettings,
    policy: Option<&SecurityPolicy>,
    source: Option<(&str, &str)>,
) -> CommandDecision {
    let assessor = RiskAssessor::from_optional(policy);
    let mut assessment = assessor.assess_command(cmd);
    if let Some((dir, raw)) = source {
        assessment = assessment.worst(task_directory::command_risk(&assessor, dir, raw));
    }
    // 命中规则的名字：规则表或自定义规则里查得到才有（档位来自命令名单时没有）。
    let rule_title = assessment
        .rule_id
        .as_deref()
        .and_then(|id| assessor.policy().rules.title_of(id));
    let rule_id = assessment.rule_id.clone();
    let hits = assessment.hits.clone();
    // Plan 默认折成 Auto（见 `effective_approval_mode`）：命令名单这一层不参与，
    // 与真实执行时走的是同一个判定，不能只有 dispatcher 那边折。
    let mode = &effective_approval_mode(mode, settings);

    match assessment.disposition {
        Disposition::Deny => CommandDecision {
            disposition: Disposition::Deny,
            reason: assessment
                .reason
                .unwrap_or_else(|| "判定为灾难性操作".to_string()),
            requires_confirmation: false,
            rule_id,
            rule_title,
            hits,
        },
        // 强制审批不看模式、不看名单：命中了就是要人点头。
        Disposition::ForceApproval => CommandDecision {
            disposition: Disposition::ForceApproval,
            reason: assessment.reason.unwrap_or_default(),
            requires_confirmation: true,
            rule_id,
            rule_title,
            hits,
        },
        _ => {
            // 基础定档自己抬到「请求审批」的（sudo 包装保底，见 `base_assessment`）
            // 与名单命中同样要确认；Auto 模式跳过这一档 —— 这正是它与强制审批的
            // 唯一差别。名单看的是剥壳后的 base（`sudo -n tail` 在它眼里就是
            // `sudo`），只有基础档知道"经 sudo 提权"这回事，所以理由优先用它的。
            let needs_confirm =
                command_requires_confirmation(assessment.disposition, cmd, mode, settings)
                    || source.is_some_and(|(_, raw)| {
                        command_requires_confirmation(assessment.disposition, raw, mode, settings)
                    });
            // 档位来自风险规则（sudo 保底等）时带上规则名；来自命令名单时没有规则。
            let from_rule = needs_confirm && assessment.reason.is_some();
            CommandDecision {
                disposition: if needs_confirm {
                    Disposition::Approval
                } else {
                    Disposition::Allow
                },
                reason: if needs_confirm {
                    assessment
                        .reason
                        .unwrap_or_else(|| "命中命令名单的确认规则，需要用户确认".to_string())
                } else {
                    "按当前命令名单判定为可直接执行".to_string()
                },
                requires_confirmation: needs_confirm,
                rule_id: if from_rule { rule_id } else { None },
                rule_title: if from_rule { rule_title } else { None },
                hits,
            }
        }
    }
}

/// 拒绝后回给模型的那段话。
///
/// 抽成纯函数是为了能单测：它是模型唯一能看到的"用户为什么不让我做"，措辞错一点
/// 模型就理解不到点上（以前这里只有两个字「用户拒绝」，模型于是换个写法再提一次，
/// 用户被迫反复拒绝）。
pub(crate) fn rejection_message(reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => format!(
            "用户拒绝了这次调用，理由是：{}

请按这个理由调整方案；不要原样重试被拒的调用。",
            r
        ),
        None => "用户拒绝了这次调用，但没有说明原因。

请先向用户说明你的意图或换个方案，不要原样重试。"
            .to_string(),
    }
}

/// 「这次调用需不需要人确认」的完整判定。
///
/// 抽成纯函数不是为了让 `dispatch` 好看：它是整条链路里安全语义最集中的一处，
/// 而 `dispatch` 依赖 SSH 会话与 AppHandle、单测跑不起来 —— 留在里面就只能靠读
/// 代码确认「Auto 到底拦不拦得住强制审批」，而那正是最容易悄悄退化的地方
/// （把 Auto 分支改回只看 `requires_default_approval`，这里会立刻变红）。
///
/// 判据是**最终档位**（`resolve_disposition` 的产物），不是命令文本单独算出来的
/// 那份：`command_decision` 的入参里没有工具声明，所以「声明了强制审批
/// + 命令文本只算放行」这种组合在 `d.requires_confirmation` 上是 `false`，只看它
/// 就等于把声明整条丢掉。
///
/// **Auto 默认不问，但可被 `auto_mode_force_approval` 打开一道窄门**：打开后只有
/// `ForceApproval` 档（系统级命令、受保护路径、工具声明）会征求人工确认；
/// `Approval` / `Allow` 仍不弹。Plan 因未开审批而折成的 Auto **不继承**这道门
/// （判据看调用方传入的原始模式，见函数内的 `was_auto`）。
/// 不在这里的是 `Deny`：`dispatch` 在调用本函数之前已把「最终档位 = 直接拒绝」
/// 的调用短路掉了（那种档位既不执行、也不弹窗），它根本到不了这里。
pub(crate) fn needs_human_confirmation(
    approval_mode: &AgentMode,
    command_decision: Option<&CommandDecision>,
    effective_disposition: Disposition,
    requires_default_approval: bool,
    settings: &AgentModeSettings,
    tool_level_asks: bool,
) -> bool {
    // 折叠前先记下它是不是**真正的** Auto：Plan 默认也会折成 Auto，但那是
    // 「Plan 没开审批」的实现细节，不该连带继承 Auto 的专用开关。
    let was_auto = matches!(approval_mode, AgentMode::Auto);
    // 与 `decide_command` 同一处折法（幂等）：两处若只折一处，就会出现「档位算静默、
    // 这里却弹窗」的错位。
    let approval_mode = &effective_approval_mode(approval_mode, settings);

    match approval_mode {
        // 能在这里看到 `Plan`，只可能是「Plan 模式也需要审批」开着。
        AgentMode::Plan | AgentMode::Agent => match command_decision {
            Some(d) => {
                d.requires_confirmation || effective_disposition == Disposition::ForceApproval
            }
            None => {
                requires_default_approval
                    || match effective_disposition {
                        Disposition::Allow => false,
                        Disposition::Approval => settings.confirm_each_command,
                        Disposition::ForceApproval | Disposition::Deny => true,
                    }
                    || tool_level_asks
            }
        },
        // Auto 默认一次都不问；只有用户显式打开「强制审批仍要人工」且这一发确实是
        // ForceApproval 时才问。危险命令的兜底不靠弹窗：灾难性写法仍由 `Deny` 在
        // `dispatch` 里更早地拒掉（那条路没有"能批准"的按钮），命令审批模型也照常
        // 跑（它只能拦、不能问人）。
        AgentMode::Auto => {
            was_auto
                && settings.auto_mode_force_approval
                && effective_disposition == Disposition::ForceApproval
        }
    }
}

/// 这件事能不能交给用户。
///
/// `dispatch` 里有两个地方需要回答这个问题，且必须给同一个答案：
///   1. 打不打开审批对话框（档位判定与命令审批模型提出"要人确认"之后）；
///   2. 命令审批模型判 `route_to_human` 时，这个"转人审"要不要真的转过去
///      （转不过去就只能按放行呈现给前端，否则工具卡上会挂着一次根本没发生的
///      人工审批）。
///
/// 普通调用在 Auto 下只有用户开启的「强制审批仍需确认」可以转人审。
/// 插件改写属于新的执行意图，同样经此处合并为一次显式确认。
fn can_ask_human(approval_mode: &AgentMode, wants_human: bool, auto_force_approval: bool) -> bool {
    wants_human && (*approval_mode != AgentMode::Auto || auto_force_approval)
}

/// 写文件类工具命中受保护路径时的审批理由。
///
/// 命令类工具的这条理由由 `decide_command` 产出（带具体路径与规则名）；写文件类
/// 工具没有命令文本，用这句中性说明补上，口径与「写入受保护路径」一致。
const PROTECTED_PATH_APPROVAL_REASON: &str = "会改动受保护路径，需要你确认";

/// 审批弹窗上给用户看的理由列表：模型审批的理由 + 静态评估命中的理由。
///
/// 静态理由（"命令经 sudo 提权执行"、"`systemctl` 是系统级命令…"）以前只落库、
/// 从不进弹窗 —— 用户只看到档位标签，不知道为什么被拦。模型理由与静态理由是
/// 两类信息，模型说批准或转人审都不能把静态理由顶掉；去重只为同一句话不出现两次。
/// 抽成纯函数是为了能单测：合并规则写在 `dispatch` 里就没人能验了。
fn merge_approval_reasons(
    model: Option<Vec<String>>,
    static_reason: Option<String>,
) -> Option<Vec<String>> {
    let Some(static_reason) = static_reason.filter(|r| !r.trim().is_empty()) else {
        return model;
    };
    let mut list = model.unwrap_or_default();
    if !list.iter().any(|r| r == &static_reason) {
        list.push(static_reason);
    }
    Some(list)
}

/// 命令确认方式这一层（风险规则命中的档位另算，见 `decide_command`）：
/// 「每条都确认」全问；黑名单不在这里问 —— 它就是「只看风险规则」；白名单里的命令
/// 不问、其余都问。
fn command_list_requires_confirm(cmd: &str, settings: &AgentModeSettings) -> bool {
    let segments = match split_command_chain(cmd) {
        Ok(segs) => segs,
        Err(_) => return true, // conservative: if we can't parse, require confirm
    };
    for seg in &segments {
        let base = seg
            .trim()
            .split_whitespace()
            .next()
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("");
        let needs_confirm = match settings.list_mode {
            CommandListMode::Allowlist => {
                if settings.allow_commands.iter().any(|c| c == base) {
                    settings.confirm_each_command
                } else {
                    true
                }
            }
            CommandListMode::Denylist => settings.confirm_each_command,
        };
        if needs_confirm {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::risk::{CustomRiskRule, RuleConfig};
    use std::collections::BTreeMap;

    #[test]
    fn tool_result_event_borrows_output_and_preserves_wire_format() {
        let call = ToolCall {
            id: "call-1".into(),
            name: "read_file".into(),
            arguments: serde_json::json!({"path": "中文.txt"}),
        };
        let mut result =
            DispatchResult::from_tool_output(ToolOutput::ok("读取", "甲\n乙"), Disposition::Allow);
        let event = result.event(&call);
        assert!(std::ptr::eq(event.arguments, &call.arguments));
        assert!(std::ptr::eq(event.result, result.output.as_str()));
        assert_eq!(
            serde_json::to_string(&event).unwrap(),
            concat!(
                r#"{"type":"toolResult","toolCallId":"call-1","toolName":"read_file","#,
                r#""arguments":{"path":"中文.txt"},"summary":"读取","result":"甲\n乙","#,
                r#""success":true,"blocked":false,"wasTimeout":false,"wasAborted":false}"#
            )
        );
        result.metadata = Some(serde_json::json!({"pages": 2}));
        result.image_paths = Some(vec!["1.png".into(), "2.png".into()]);
        let event = result.event(&call);
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["metadata"], serde_json::json!({"pages": 2}));
        assert_eq!(json["imagePaths"], serde_json::json!(["1.png", "2.png"]));
    }

    fn default_settings() -> AgentModeSettings {
        AgentModeSettings {
            list_mode: CommandListMode::Denylist,
            allow_commands: vec![],
            confirm_each_command: false,
            plan_mode_requires_approval: false,
            enable_model_command_approval: false,
            command_approval_engine: CommandApprovalEngine::Model,
            jev_model_id: String::new(),
            jev_base_url: String::new(),
            jev_reason_followup: false,
            jev_approval_prompt: String::new(),
            model_approval_model: String::new(),
            model_approval_prompt: String::new(),
            system_prompt: String::new(),
            max_tool_rounds: 500,
            context_window: 0,
            tool_approval_levels: BTreeMap::new(),
            auto_mode_force_approval: false,
        }
    }

    // ──────────── 受保护路径：写文件类工具的定档 ────────────

    /// `upload_file` 声明 `remote_path` + `PathWrite::Write` 后，写到受保护目录
    /// 必须拿到规则表里的档位；非受保护路径 / 非写工具不受影响。这里直接钉纯函数，
    /// `dispatch` 需要 SSH 会话与 `AppHandle`，跑不起来。
    #[test]
    fn upload_file_protected_remote_path_gets_protected_level() {
        let policy = SecurityPolicy::default();
        assert_eq!(
            protected_path_level(
                Some("/etc/nginx/nginx.conf"),
                PathWrite::Write,
                Some(&policy)
            ),
            Some(Disposition::ForceApproval)
        );
        assert_eq!(
            protected_path_level(Some("/tmp/nginx.conf"), PathWrite::Write, Some(&policy)),
            None
        );
        assert_eq!(
            protected_path_level(
                Some("/etc/nginx/nginx.conf"),
                PathWrite::None,
                Some(&policy)
            ),
            None
        );
    }

    // ──────────── 拒绝后回给模型的话 ────────────

    /// 用户写了理由，理由必须原样出现在给模型的话里 —— 它是模型唯一能看到的
    /// 「为什么不让我做」。
    #[test]
    fn rejection_message_carries_the_users_reason() {
        let msg = rejection_message(Some("这台机器上不许动 nginx 配置"));
        assert!(msg.contains("这台机器上不许动 nginx 配置"));
        assert!(msg.contains("不要原样重试"), "要明确挡住它换个写法再来一次");
    }

    /// 没写理由时也不能只回一句「用户拒绝」—— 得告诉模型下一步该怎么办。
    #[test]
    fn rejection_message_without_reason_still_guides_the_model() {
        let msg = rejection_message(None);
        assert!(msg.contains("没有说明原因"));
        assert!(msg.contains("先向用户说明") || msg.contains("换个方案"));
    }

    /// 只有空白等于没填，别给模型塞一串空格。
    #[test]
    fn blank_reason_counts_as_no_reason() {
        assert_eq!(rejection_message(Some("   ")), rejection_message(None));
        assert_eq!(rejection_message(Some("")), rejection_message(None));
    }

    // ──────────── decide_command：四档是怎么落地的 ────────────

    /// 直接拒绝：不进入审批流程，也不需要人确认 —— 原因会被回给模型。
    #[test]
    fn deny_wins_in_every_mode_and_needs_no_confirmation() {
        let s = default_settings();
        for mode in [AgentMode::Plan, AgentMode::Agent, AgentMode::Auto] {
            let d = decide_command("rm -rf /etc", &mode, &s, None);
            assert_eq!(
                d.disposition,
                Disposition::Deny,
                "{:?} 模式下也应当拒绝",
                mode
            );
            assert!(!d.requires_confirmation, "拒绝不是「要不要确认」的问题");
            assert!(d.reason.contains("/etc"), "理由要能让模型知道踩了哪一步");
        }
    }

    /// 强制审批档在 Auto 下**默认不弹窗**（`auto_mode_force_approval` 关闭时，
    /// Auto = 全自主），但在 Agent 下必须弹 —— 这两种行为都要钉住。
    ///
    /// 走的是 `needs_human_confirmation`（`dispatch` 调的同一个函数），不是
    /// `decide_command` —— 后者在 Auto 下也一样返回"要确认"，只测它就等于没测
    /// `dispatch` 真正读的那个判据。
    #[test]
    fn force_approval_is_silent_in_auto_and_forced_in_agent() {
        let mut s = default_settings();
        // 名单里没有 reboot，且关掉了「逐条确认」—— 按名单逻辑它本该静默放行。
        s.confirm_each_command = false;

        for cmd in ["reboot", "systemctl restart nginx", "useradd bob"] {
            // 档位与模式无关：命令文本该判强制审批还是强制审批。
            let d = decide_command(cmd, &AgentMode::Auto, &s, None);
            assert_eq!(
                d.disposition,
                Disposition::ForceApproval,
                "`{}` 的档位不受模式影响",
                cmd
            );
            assert!(
                d.requires_confirmation,
                "`{}` 的档位本身仍标着「需要确认」（Agent 模式读它）",
                cmd
            );

            // Auto：一次都不问。
            assert!(
                !needs_human_confirmation(
                    &AgentMode::Auto,
                    Some(&d),
                    d.disposition,
                    false,
                    &s,
                    false
                ),
                "`{}` 在 Auto 下不该有任何确认",
                cmd
            );

            // Agent：必须问。
            assert!(
                needs_human_confirmation(
                    &AgentMode::Agent,
                    Some(&d),
                    d.disposition,
                    false,
                    &s,
                    false
                ),
                "`{}` 在 Agent 下必须要求人确认",
                cmd
            );
        }
    }

    /// sudo 包装保底抬到「请求审批」；Auto 两种都不问（Auto 里连提权改系统状态也
    /// 不问），Agent 两档都要问。
    #[test]
    fn sudo_wrapping_needs_approval_but_not_in_auto() {
        let s = default_settings();
        // 默认黑名单（rm/mkfs/dd）里没有 sudo，普通模式靠基础定档的保底档要确认。
        let d = decide_command(
            "sudo -n tail -n 20 /var/log/nginx/access.log",
            &AgentMode::Agent,
            &s,
            None,
        );
        assert_eq!(d.disposition, Disposition::Approval);
        assert!(d.requires_confirmation);
        assert!(
            d.reason.contains("sudo"),
            "理由要说清是 sudo 提权，实际 {:?}",
            d.reason
        );

        // Auto 模式跳过这一档 —— 提权看日志不再弹窗。
        let auto = decide_command(
            "sudo -n tail -n 20 /var/log/nginx/access.log",
            &AgentMode::Auto,
            &s,
            None,
        );
        assert_eq!(auto.disposition, Disposition::Allow);
        assert!(!auto.requires_confirmation);

        // 提权改系统状态的照样被里面的规则抬回强制审批：Agent 要人点头，Auto 不问。
        let forced = decide_command("sudo systemctl restart nginx", &AgentMode::Auto, &s, None);
        assert_eq!(forced.disposition, Disposition::ForceApproval);
        assert!(!needs_human_confirmation(
            &AgentMode::Auto,
            Some(&forced),
            forced.disposition,
            false,
            &s,
            false
        ));
        assert!(needs_human_confirmation(
            &AgentMode::Agent,
            Some(&forced),
            forced.disposition,
            false,
            &s,
            false
        ));
    }

    /// 静态理由要进弹窗：模型没给理由时它单独出现，模型给了就并排在后面，
    /// 同一句话不重复，空理由不算数。
    #[test]
    fn static_reasons_reach_the_approval_dialog() {
        assert_eq!(
            merge_approval_reasons(None, Some("命令经 sudo 提权执行".into())),
            Some(vec!["命令经 sudo 提权执行".to_string()])
        );
        assert_eq!(
            merge_approval_reasons(
                Some(vec!["模型判定有风险".to_string()]),
                Some("命令经 sudo 提权执行".into())
            ),
            Some(vec![
                "模型判定有风险".to_string(),
                "命令经 sudo 提权执行".to_string()
            ])
        );
        // 去重：decide_command 的理由与模型理由撞句时不出现两次。
        assert_eq!(
            merge_approval_reasons(
                Some(vec!["命令经 sudo 提权执行".to_string()]),
                Some("命令经 sudo 提权执行".into())
            ),
            Some(vec!["命令经 sudo 提权执行".to_string()])
        );
        // 空白理由与两头皆空都保持 None（前端按"没有理由"渲染）。
        assert_eq!(merge_approval_reasons(None, Some("  ".into())), None);
        assert_eq!(merge_approval_reasons(None, None), None);
    }

    /// Auto 默认对**任何**档位都不问：`Approval`、`ForceApproval`、以及外置工具
    /// 自己提的 `requires_default_approval` 一视同仁（`auto_mode_force_approval`
    /// 关闭时的行为）。Agent 下同样的输入必须问。
    #[test]
    fn auto_never_prompts_for_any_disposition() {
        let s = default_settings();
        for disposition in [
            Disposition::Allow,
            Disposition::Approval,
            Disposition::ForceApproval,
        ] {
            for requires_default_approval in [false, true] {
                assert!(
                    !needs_human_confirmation(
                        &AgentMode::Auto,
                        None,
                        disposition,
                        requires_default_approval,
                        &s,
                        false
                    ),
                    "Auto 下 {disposition:?}（requires_default_approval={requires_default_approval}）不该问"
                );
            }
        }
        // 非命令类工具的强制审批档在 Agent 下仍然要问。
        assert!(needs_human_confirmation(
            &AgentMode::Agent,
            None,
            Disposition::ForceApproval,
            false,
            &s,
            false
        ));
        // 外置工具自己提的审批要求同理。
        assert!(needs_human_confirmation(
            &AgentMode::Agent,
            None,
            Disposition::Allow,
            true,
            &s,
            false
        ));
    }

    /// 「交给用户」的唯一判定：Auto 默认无论谁提出要人都交不出去；只有显式打开
    /// 「强制审批仍要人工」且这一发确实是 ForceApproval 时才例外。其余模式只看那个
    /// 布尔。
    ///
    /// 这是 Auto 不变量的收口 —— 上面两条"要人确认"的路径任一漏写，这里仍然拦住。
    #[test]
    fn auto_never_hands_anything_to_a_human_unless_force_approval_opt_in() {
        for wants_human in [false, true] {
            assert!(
                !can_ask_human(&AgentMode::Auto, wants_human, false),
                "Auto 下未开启强制审批例外，wants_human={wants_human} 也不该交给用户"
            );
        }
        // 例外口只认发起方算好的 auto_force_approval（真的 Auto + 设置开 + ForceApproval）。
        assert!(can_ask_human(&AgentMode::Auto, true, true));
        for mode in [AgentMode::Plan, AgentMode::Agent] {
            assert!(
                !can_ask_human(&mode, false, false),
                "{mode:?} 下没人要求人参与就不该交给用户"
            );
            assert!(
                can_ask_human(&mode, true, false),
                "{mode:?} 下有人要求人参与就得交给用户"
            );
        }
    }

    /// Auto 的窄门：只有显式打开开关且档位是 ForceApproval 才回到人工确认；
    /// Approval / Allow 仍然静默，Plan 折成的 Auto 也不继承这个开关。
    #[test]
    fn auto_force_approval_opt_in_only_covers_force_approval() {
        let mut s = default_settings();
        s.auto_mode_force_approval = false;
        assert!(!needs_human_confirmation(
            &AgentMode::Auto,
            None,
            Disposition::ForceApproval,
            false,
            &s,
            false
        ));

        s.auto_mode_force_approval = true;
        assert!(needs_human_confirmation(
            &AgentMode::Auto,
            None,
            Disposition::ForceApproval,
            false,
            &s,
            false
        ));
        for disposition in [Disposition::Allow, Disposition::Approval] {
            assert!(
                !needs_human_confirmation(&AgentMode::Auto, None, disposition, false, &s, false),
                "Auto 的例外口只开给 ForceApproval，{disposition:?} 仍应静默"
            );
        }

        // Plan 默认折成 Auto，但它不是「真正的 Auto」——开关不该把它叫醒。
        assert!(!needs_human_confirmation(
            &AgentMode::Plan,
            None,
            Disposition::ForceApproval,
            false,
            &s,
            false
        ));
    }

    /// 只看命令文本会忽略工具自己声明的强制审批。
    #[test]
    fn declared_force_approval_reaches_the_prompt_in_agent_mode() {
        let mut s = default_settings();
        // 让「逐条确认」不参与兜底：必须靠声明本身拦住。
        s.confirm_each_command = false;

        // 只读查询：不在黑名单、逐条确认也关着 → 命令文本判定为放行。
        let d = decide_command("ls -la", &AgentMode::Agent, &s, None);
        assert_eq!(d.disposition, Disposition::Allow, "命令文本算放行");
        assert!(!d.requires_confirmation, "命令文本本身不要求确认");

        // 工具声明 ForceApproval，最终档位取严。
        let effective = resolve_disposition(Some(d.disposition), Disposition::ForceApproval, false);
        assert_eq!(effective, Disposition::ForceApproval);

        assert!(
            needs_human_confirmation(&AgentMode::Agent, Some(&d), effective, false, &s, false),
            "Agent 下工具声明的强制审批必须弹窗"
        );
        assert!(
            !needs_human_confirmation(&AgentMode::Auto, Some(&d), effective, false, &s, false),
            "Auto 下工具声明的强制审批也不问"
        );
    }

    /// 内建 `bash` 的档位下限是 `Approval`（见 `tools/bash.rs`）：命令文本算到
    /// `ForceApproval` 时取严仍是 `ForceApproval`，Agent 要人点头；Auto 与默认的
    /// Plan（折成 Auto）都不问。普通命令在任何模式下都静默。
    #[test]
    fn builtin_bash_prompting_is_unchanged() {
        // bash 的声明值；命令类工具的真实档位由命令文本现算后再与它取严。
        let declared = Disposition::Approval;

        for mode in [AgentMode::Plan, AgentMode::Agent, AgentMode::Auto] {
            let mut s = default_settings();
            s.confirm_each_command = false;

            // 系统级命令：命令文本自己就要人点头。
            let d = decide_command("systemctl restart nginx", &mode, &s, None);
            assert_eq!(d.disposition, Disposition::ForceApproval);
            assert!(d.requires_confirmation);
            let effective = resolve_disposition(Some(d.disposition), declared, false);
            let expect_prompt = mode == AgentMode::Agent;
            assert_eq!(
                needs_human_confirmation(&mode, Some(&d), effective, false, &s, false),
                expect_prompt,
                "{mode:?} 下系统级命令的弹窗判定不对"
            );

            // 普通命令：名单不命中 + 关掉逐条确认 → 任何模式都静默放行。
            let d = decide_command("ls -la", &mode, &s, None);
            assert_eq!(d.disposition, Disposition::Allow);
            let effective = resolve_disposition(Some(d.disposition), declared, false);
            assert_eq!(effective, Disposition::Approval, "bash 的声明是档位下限");
            assert!(
                !needs_human_confirmation(&mode, Some(&d), effective, false, &s, false),
                "{mode:?} 下普通命令不该弹窗"
            );
        }
    }

    /// 只读的非命令类工具（`read_history` 这种：`Disposition::Allow` + 没有命令参数
    /// + 不要求默认审批）在三档模式下都**不弹窗** —— 它不是命令、也不碰路径，
    /// 不该被逐条确认拖住。
    #[test]
    fn allow_only_non_command_tools_never_prompt() {
        let s = default_settings();
        for mode in [AgentMode::Plan, AgentMode::Agent, AgentMode::Auto] {
            assert!(
                !needs_human_confirmation(&mode, None, Disposition::Allow, false, &s, false),
                "{mode:?} 下只读工具不该弹窗"
            );
        }
    }

    /// 「需要审批的工具」独立于「每条都手动确认」：关掉逐条确认后，被用户点名的工具
    /// 仍按自己的档位弹窗；Auto 依旧一次不问（强制审批档另有 Auto 的专用开关）。
    #[test]
    fn tool_level_asks_independently_of_confirm_each_command() {
        let mut s = default_settings();
        s.confirm_each_command = false;

        // 没点名：写入类工具（Disposition::Approval）在 Agent 下静默。
        assert!(!needs_human_confirmation(
            &AgentMode::Agent,
            None,
            Disposition::Approval,
            false,
            &s,
            false
        ));

        // 点名了：Agent 下问一次。
        assert!(needs_human_confirmation(
            &AgentMode::Agent,
            None,
            Disposition::Approval,
            false,
            &s,
            true
        ));

        // Auto 不看这一项。
        assert!(!needs_human_confirmation(
            &AgentMode::Auto,
            None,
            Disposition::Approval,
            false,
            &s,
            true
        ));
    }

    /// 档位表的查表规则：本机工具与远端同名工具共用一条；`Allow` 等于没写；
    /// 默认就是编辑、写入文件各「请求审批」。
    #[test]
    fn tool_approval_level_lookup() {
        let mut s = default_settings();
        assert_eq!(s.tool_approval_level("edit_file"), None, "测试夹具是空表");

        let d = AgentModeSettings::default();
        assert_eq!(
            d.tool_approval_level("edit_file"),
            Some(Disposition::Approval)
        );
        assert_eq!(
            d.tool_approval_level("local_write_file"),
            Some(Disposition::Approval),
            "本机族与远端同名工具共用一条"
        );
        assert_eq!(d.tool_approval_level("read_file"), None);

        s.tool_approval_levels
            .insert("edit_file".into(), Disposition::Deny);
        s.tool_approval_levels
            .insert("write_file".into(), Disposition::Allow);
        assert_eq!(
            s.tool_approval_level("local_edit_file"),
            Some(Disposition::Deny)
        );
        assert_eq!(s.tool_approval_level("write_file"), None, "Allow 等于没写");
    }

    /// 用户在规则表里调低「直接拒绝」档的规则后，命令进入审批流程，而不是被短路拒绝；
    /// 决定档位的规则名要带在结论里（审批弹窗与回给模型的说明据此告诉用户去哪条规则调整）。
    #[test]
    fn rule_table_overrides_reach_the_command_decision() {
        use crate::agent::risk::{RiskRuleOverride, RuleConfig};
        let mut s = default_settings();
        s.confirm_each_command = false;

        let d = decide_command("pkill -f myapp", &AgentMode::Agent, &s, None);
        assert_eq!(d.disposition, Disposition::Deny);
        assert_eq!(d.rule_id.as_deref(), Some("name_based_kill"));
        assert!(
            d.reason_with_rule().contains("规则：按名字批量杀进程"),
            "{}",
            d.reason_with_rule()
        );

        let policy = SecurityPolicy::default().with_rules(RuleConfig::new(
            [(
                "name_based_kill".to_string(),
                RiskRuleOverride {
                    level: Some(Disposition::ForceApproval),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            vec![],
        ));
        let d = decide_command("pkill -f myapp", &AgentMode::Agent, &s, Some(&policy));
        assert_eq!(d.disposition, Disposition::ForceApproval);
        assert!(
            d.requires_confirmation,
            "调低后应进入人工审批，而不是直接拒绝"
        );
        assert!(d.hits.iter().any(|h| h.rule_id == "name_based_kill"));
    }

    /// 受保护路径 → 强制审批，而且**用户自定义的那份也算**（档位不看模式；
    /// 弹窗只看模式：Agent 问、Auto 不问）。
    #[test]
    fn protected_paths_force_approval() {
        let mut s = default_settings();
        s.confirm_each_command = false;
        let policy = SecurityPolicy {
            custom_protected_paths: vec!["/srv/prod".into()],
            ..Default::default()
        };

        let d = decide_command(
            "tee /srv/prod/app.conf",
            &AgentMode::Auto,
            &s,
            Some(&policy),
        );
        assert_eq!(d.disposition, Disposition::ForceApproval);
        assert!(d.requires_confirmation);
        assert!(needs_human_confirmation(
            &AgentMode::Agent,
            Some(&d),
            d.disposition,
            false,
            &s,
            false
        ));
        assert!(!needs_human_confirmation(
            &AgentMode::Auto,
            Some(&d),
            d.disposition,
            false,
            &s,
            false
        ));
    }

    /// 普通命令在 Auto 下静默 —— 强制审批那一档不能把整个 Auto 模式变成逐条弹窗。
    #[test]
    fn ordinary_commands_stay_silent_in_auto() {
        let s = default_settings();
        let d = decide_command("ls -la", &AgentMode::Auto, &s, None);
        assert_eq!(d.disposition, Disposition::Allow);
        assert!(!needs_human_confirmation(
            &AgentMode::Auto,
            Some(&d),
            d.disposition,
            false,
            &s,
            false
        ));
    }

    /// **Plan 默认与 Auto 同档，「Plan 模式也需要审批」打开后回到 Agent 那一套。**
    ///
    /// 诉求是「Plan 下执行 bash 默认不需要审批（和 Auto 一样），但要能关回去」。
    /// 两侧都要钉：默认静默时 Plan 的结论必须与 Auto **逐项相等**（不是"也静默"
    /// 就算 —— 系统级命令的判定得一起搬过来），打开开关后必须回到走名单的旧行为。
    /// 只测一侧等于给一半的护栏。
    #[test]
    fn plan_mode_is_silent_by_default_and_the_setting_gates_it_back() {
        // bash 的声明值（`tools/bash.rs`）：命令文本现算后再与它取严。
        let declared = Disposition::Approval;

        let mut silent = default_settings();
        // 默认设置里 `confirm_each_command` 就是 true —— 摩擦的来源。
        silent.confirm_each_command = true;
        let mut gated = silent.clone();
        gated.plan_mode_requires_approval = true;

        for cmd in ["ls -la", "grep -rn TODO /var/log"] {
            // 开关关着：Plan 与 Auto 逐项相等，且不弹窗。
            let plan = decide_command(cmd, &AgentMode::Plan, &silent, None);
            let auto = decide_command(cmd, &AgentMode::Auto, &silent, None);
            assert_eq!(
                plan.disposition, auto.disposition,
                "`{cmd}` 的档位要与 Auto 一致"
            );
            assert_eq!(plan.requires_confirmation, auto.requires_confirmation);
            assert_eq!(plan.disposition, Disposition::Allow);
            assert!(
                !needs_human_confirmation(
                    &AgentMode::Plan,
                    Some(&plan),
                    resolve_disposition(Some(plan.disposition), declared, false),
                    false,
                    &silent,
                    false
                ),
                "`{cmd}` 在 Plan 下不该弹窗"
            );

            // 开关打开：回到「走名单 + 逐条确认」。
            let plan = decide_command(cmd, &AgentMode::Plan, &gated, None);
            assert_eq!(plan.disposition, Disposition::Approval, "开关打开后走名单");
            assert!(plan.requires_confirmation);
            assert!(
                needs_human_confirmation(
                    &AgentMode::Plan,
                    Some(&plan),
                    resolve_disposition(Some(plan.disposition), declared, false),
                    false,
                    &gated,
                    false
                ),
                "`{cmd}` 开着开关时必须弹窗"
            );
        }

        // 开关打开后 Plan 才回到「走名单 + 人工审批」；开关关着时 Plan 折成 Auto，
        // 连系统级命令也不问。所以**同一个开关**同时决定这两件事。
        let silent_system =
            decide_command("systemctl restart nginx", &AgentMode::Plan, &silent, None);
        assert_eq!(silent_system.disposition, Disposition::ForceApproval);
        assert!(
            !needs_human_confirmation(
                &AgentMode::Plan,
                Some(&silent_system),
                resolve_disposition(Some(silent_system.disposition), declared, false),
                false,
                &silent,
                false
            ),
            "开关关着时 Plan 折成 Auto，系统级命令也不问"
        );

        let gated_system =
            decide_command("systemctl restart nginx", &AgentMode::Plan, &gated, None);
        assert_eq!(gated_system.disposition, Disposition::ForceApproval);
        assert!(gated_system.requires_confirmation, "强制审批档自己就要确认");
        assert!(needs_human_confirmation(
            &AgentMode::Plan,
            Some(&gated_system),
            resolve_disposition(Some(gated_system.disposition), declared, false),
            false,
            &gated,
            false
        ));

        // 开关只对 Plan 生效：Agent / Auto 的档位与弹窗判定前后一模一样。
        for cmd in ["ls -la", "systemctl restart nginx"] {
            for mode in [AgentMode::Agent, AgentMode::Auto] {
                let before = decide_command(cmd, &mode, &silent, None);
                let after = decide_command(cmd, &mode, &gated, None);
                assert_eq!(
                    before.disposition, after.disposition,
                    "{mode:?} 不受开关影响"
                );
                assert_eq!(
                    needs_human_confirmation(
                        &mode,
                        Some(&before),
                        resolve_disposition(Some(before.disposition), declared, false),
                        false,
                        &silent,
                        false
                    ),
                    needs_human_confirmation(
                        &mode,
                        Some(&after),
                        resolve_disposition(Some(after.disposition), declared, false),
                        false,
                        &gated,
                        false
                    ),
                    "{mode:?} 的弹窗判定不受开关影响"
                );
            }
        }
    }

    /// 黑名单 = 自定义规则决定 `Approval` / `Allow`：命中规则就审、没命中就放；
    /// 白名单 = `allow_commands`：命中 → 放行，不命中 → 审批。
    #[test]
    fn rules_and_the_allow_list_decide_between_approval_and_allow() {
        let mut s = default_settings();
        s.confirm_each_command = false;

        // 黑名单模式：撞上自定义规则 → 审批；没撞上 → 放行。名单在这个模式下不起作用。
        let policy = SecurityPolicy::default().with_rules(RuleConfig::new(
            Default::default(),
            vec![CustomRiskRule::approval_for("t".into(), "rm")],
        ));
        assert_eq!(
            decide_command("rm -rf /tmp/x", &AgentMode::Agent, &s, Some(&policy)).disposition,
            Disposition::Approval
        );
        assert_eq!(
            decide_command("ls -la", &AgentMode::Agent, &s, Some(&policy)).disposition,
            Disposition::Allow
        );
        s.allow_commands = vec!["rm".into()];
        assert_eq!(
            decide_command("rm -rf /tmp/x", &AgentMode::Agent, &s, Some(&policy)).disposition,
            Disposition::Approval,
            "黑名单模式不读白名单名单，名单里有 rm 也不能把规则的审批压掉"
        );

        // 白名单模式：命中 → 放行；不命中 → 审批。
        s.list_mode = CommandListMode::Allowlist;
        s.allow_commands = vec!["ls".into()];
        assert_eq!(
            decide_command("ls -la", &AgentMode::Agent, &s, None).disposition,
            Disposition::Allow
        );
        assert_eq!(
            decide_command("cat /tmp/x", &AgentMode::Agent, &s, None).disposition,
            Disposition::Approval
        );
    }

    // ──────────── resolve_disposition：声明的档位必须被读到 ────────────

    /// 工具声明的档位是下限。
    #[test]
    fn a_declared_force_approval_survives_a_benign_command() {
        // 命令文本只算到 Allow（`top -bn1` 是只读查询），声明是强制审批 → 取强制审批。
        assert_eq!(
            resolve_disposition(Some(Disposition::Allow), Disposition::ForceApproval, false),
            Disposition::ForceApproval,
            "工具声明的强制审批不能被命令文本顶掉"
        );
        // 声明 Deny 同理（文档承诺「不执行」）。
        assert_eq!(
            resolve_disposition(Some(Disposition::Allow), Disposition::Deny, false),
            Disposition::Deny
        );
    }

    /// 工具声明 Allow 不能降低命令文本的风险判定。
    #[test]
    fn a_declared_allow_cannot_downgrade_the_command_text() {
        assert_eq!(
            resolve_disposition(Some(Disposition::Deny), Disposition::Allow, false),
            Disposition::Deny
        );
        assert_eq!(
            resolve_disposition(Some(Disposition::ForceApproval), Disposition::Allow, false),
            Disposition::ForceApproval
        );
    }

    /// 受保护路径那一支同样只升不降，而且对**没有命令文本**的工具也成立
    /// （`write_file` 这类走的就是这一支）。
    #[test]
    fn a_protected_path_write_raises_but_never_lowers() {
        assert_eq!(
            resolve_disposition(None, Disposition::Allow, true),
            Disposition::ForceApproval
        );
        assert_eq!(
            resolve_disposition(None, Disposition::Deny, true),
            Disposition::Deny,
            "已经声明成拒绝的，不能被受保护路径那一支降下来"
        );
        assert_eq!(
            resolve_disposition(None, Disposition::Allow, false),
            Disposition::Allow,
            "只有工具自己声明时，声明就是结论"
        );
    }

    /// 解析不了的命令在**三档模式下都是拒绝**，而且不是"要确认" —— 直接回给模型改写。
    ///
    /// 这条曾经断言 `Approval`（Agent 模式下被命令名单保守拦下）。只测 Agent 会漏掉
    /// 真正的洞：Auto 分支不看名单，那时它落到 `Allow`（无判定、无弹窗、直接执行），
    /// 所以必须逐档钉住。
    #[test]
    fn unparsable_commands_are_denied_in_every_mode() {
        let mut s = default_settings();
        s.confirm_each_command = false;
        for mode in [AgentMode::Plan, AgentMode::Agent, AgentMode::Auto] {
            let d = decide_command("echo $(cat /etc/shadow)", &mode, &s, None);
            assert_eq!(
                d.disposition,
                Disposition::Deny,
                "{:?} 下解析不了也必须拒绝",
                mode
            );
            assert!(!d.requires_confirmation, "拒绝不是「要不要确认」的问题");
            assert!(
                d.reason.contains("无法解析"),
                "理由要让模型看懂是解析问题，实际是 {:?}",
                d.reason
            );
        }
    }

    /// 黑名单模式这一层只看「每条都确认」；要问哪些命令由风险规则（含自定义规则）定。
    #[test]
    fn denylist_ignores_the_allow_list() {
        let mut s = default_settings();
        s.allow_commands = vec!["rm".into(), "mkfs".into()];
        assert!(!command_list_requires_confirm("rm -rf /tmp", &s));
        assert!(!command_list_requires_confirm("mkfs /dev/sda", &s));
    }

    #[test]
    fn denylist_not_in_list_respects_confirm_flag() {
        let s = default_settings();
        assert!(!command_list_requires_confirm("ls -la", &s));

        let mut s2 = default_settings();
        s2.confirm_each_command = true;
        assert!(command_list_requires_confirm("ls -la", &s2));
    }

    #[test]
    fn allowlist_in_list_respects_confirm_flag() {
        let s = AgentModeSettings {
            list_mode: CommandListMode::Allowlist,
            allow_commands: vec!["ls".into(), "cat".into()],
            confirm_each_command: false,
            plan_mode_requires_approval: false,
            enable_model_command_approval: false,
            command_approval_engine: CommandApprovalEngine::Model,
            jev_model_id: String::new(),
            jev_base_url: String::new(),
            jev_reason_followup: false,
            jev_approval_prompt: String::new(),
            model_approval_model: String::new(),
            model_approval_prompt: String::new(),
            system_prompt: String::new(),
            max_tool_rounds: 80,
            context_window: 0,
            tool_approval_levels: BTreeMap::new(),
            auto_mode_force_approval: false,
        };
        assert!(!command_list_requires_confirm("ls -la", &s));

        let mut s2 = s.clone();
        s2.confirm_each_command = true;
        assert!(command_list_requires_confirm("ls -la", &s2));
    }

    #[test]
    fn allowlist_not_in_list_always_confirms() {
        let s = AgentModeSettings {
            list_mode: CommandListMode::Allowlist,
            allow_commands: vec!["ls".into()],
            confirm_each_command: false,
            plan_mode_requires_approval: false,
            enable_model_command_approval: false,
            command_approval_engine: CommandApprovalEngine::Model,
            jev_model_id: String::new(),
            jev_base_url: String::new(),
            jev_reason_followup: false,
            jev_approval_prompt: String::new(),
            model_approval_model: String::new(),
            model_approval_prompt: String::new(),
            system_prompt: String::new(),
            max_tool_rounds: 80,
            context_window: 0,
            tool_approval_levels: BTreeMap::new(),
            auto_mode_force_approval: false,
        };
        assert!(command_list_requires_confirm("rm -rf /tmp", &s));
    }

    #[test]
    fn strips_path_prefix_from_base_command() {
        let mut s = default_settings();
        s.list_mode = CommandListMode::Allowlist;
        s.allow_commands = vec!["ls".into()];
        assert!(!command_list_requires_confirm("/bin/ls -la", &s));
        assert!(command_list_requires_confirm("/usr/bin/mkfs -t ext4", &s));
    }

    #[test]
    fn handles_empty_and_whitespace() {
        let s = default_settings();
        assert!(!command_list_requires_confirm("", &s));
        assert!(!command_list_requires_confirm("   ", &s));
    }

    #[test]
    fn confirm_each_command_true_overrides() {
        let s = AgentModeSettings {
            list_mode: CommandListMode::Denylist,
            allow_commands: vec![],
            confirm_each_command: true,
            plan_mode_requires_approval: false,
            enable_model_command_approval: false,
            command_approval_engine: CommandApprovalEngine::Model,
            jev_model_id: String::new(),
            jev_base_url: String::new(),
            jev_reason_followup: false,
            jev_approval_prompt: String::new(),
            model_approval_model: String::new(),
            model_approval_prompt: String::new(),
            system_prompt: String::new(),
            max_tool_rounds: 80,
            context_window: 0,
            tool_approval_levels: BTreeMap::new(),
            auto_mode_force_approval: false,
        };
        assert!(command_list_requires_confirm("echo hello", &s));
        assert!(command_list_requires_confirm("git status", &s));
    }

    #[test]
    fn a_disallowed_cmd_hidden_after_newline_is_still_caught() {
        let mut s = default_settings();
        s.list_mode = CommandListMode::Allowlist;
        s.allow_commands = vec!["ls".into(), "echo".into()];
        // 全是白名单里的命令 → 不问
        assert!(!command_list_requires_confirm("ls\necho hi", &s));
        // "ls\nrm -rf /etc" — rm 藏在换行后面，必须被抓到
        assert!(command_list_requires_confirm("ls\nrm -rf /etc", &s));
        // CRLF variant
        assert!(command_list_requires_confirm("ls\r\nrm -rf /etc", &s));
        // 多段，不在名单里的是最后一段
        assert!(command_list_requires_confirm(
            "ls\necho hi\nmkfs /dev/sda",
            &s
        ));
        // 分号之后
        assert!(command_list_requires_confirm("ls; rm -rf /", &s));
    }

    #[test]
    fn conservative_on_unparseable_input() {
        let s = default_settings();
        // Subshell detected → conservative: require confirm
        assert!(command_list_requires_confirm("ls $(rm -rf /)", &s));
        // Backtick subshell
        assert!(command_list_requires_confirm("ls `rm -rf /`", &s));
    }

    // ── 审批者构造：闸门不许无声消失 ──

    /// **回归：`build_jev_approver` 构造失败曾返回 `None`，那等于该任务没有模型审批。**
    ///
    /// `dispatch` 里是 `if let Some(ref approver)`，拿不到 approver 就整段跳过（注释
    /// 写着"不静默降级"，行为却正相反）。现在构造失败给出一个每次调用都明确报错的
    /// 替身：命令被拦下并带上原因，与"选了 Jev 却没配 Key"走同一条路。
    /// `build_*_approver` 的返回类型里也不再是 `Option`，这条不变式由类型保证。
    #[tokio::test]
    async fn failed_approver_construction_blocks_instead_of_vanishing() {
        let approver = UnavailableApprover::new("Jev HTTP 客户端初始化失败".to_string());
        let err = approver
            .evaluate("ls -la", &[])
            .await
            .expect_err("替身必须拒绝每一次判定");

        let msg = err.to_string();
        assert!(msg.contains("Jev HTTP 客户端初始化失败"), "实际是 {msg}");
        assert!(
            msg.contains("拦下"),
            "要让用户知道命令没被执行，实际是 {msg}"
        );
        assert!(msg.contains("设置"), "要给出下一步，实际是 {msg}");
    }

    /// 另一条「闸门必须还在」的路：选了 Jev 但没配 Key。它的 approver 也得每次
    /// 明确报错，而不是回退成放行 —— 由 `build_jev_approver` 的返回类型（没有
    /// `None`）保证构造出口只有这一个。
    #[tokio::test]
    async fn unconfigured_jev_approver_reports_itself_on_every_call() {
        let approver = ToolDispatcher::build_jev_approver(None, "", "", "", false, false);
        let err = approver
            .evaluate("ls -la", &[])
            .await
            .expect_err("没配 Key 必须明确报错");
        assert!(
            err.to_string().contains("TypeSafe API Key"),
            "实际是 {}",
            err
        );
    }

    // ── read-before-edit ──

    #[test]
    fn read_before_edit_error_message_format() {
        let msg = read_before_edit_error("/var/www/app.js");
        assert_eq!(
            msg,
            "错误：编辑操作需要先读取\"/var/www/app.js\" —— 请先读取该文件，然后再重试。"
        );
    }

    #[test]
    fn read_before_write_error_message_format() {
        let msg = read_before_write_error("/var/www/app.js");
        assert_eq!(
            msg,
            "错误：覆盖已有文件需要先读取\"/var/www/app.js\" —— 请先读取该文件，然后再重试。"
        );
    }

    #[test]
    fn task_directory_read_is_not_proof_of_reading_a_different_symlink_target() {
        let read = std::collections::HashSet::from([observed_path("/work/link/../a", true)]);
        assert!(path_was_read(&read, "/work//./link/../a", true));
        assert!(!path_was_read(&read, "/work/a", true));
        let direct = std::collections::HashSet::from([observed_path("/work/a", true)]);
        assert!(!path_was_read(&direct, "/work/link/../a", true));
    }

    #[test]
    fn path_was_read_matches_after_normalization() {
        let mut read = std::collections::HashSet::new();
        // 读取时带了冗余路径成分，编辑时用干净路径 → 归一化后应匹配
        read.insert(crate::agent::risk::normalize_path("/var//www/./app.js"));
        assert!(path_was_read(&read, "/var/www/app.js", false));
        // 尾斜杠差异也应匹配
        assert!(path_was_read(&read, "/var/www/app.js/", false));
        // 未读过的路径不匹配
        assert!(!path_was_read(&read, "/var/www/other.js", false));
        // 空集合不匹配任何路径
        let empty = std::collections::HashSet::new();
        assert!(!path_was_read(&empty, "/var/www/app.js", false));
    }
}
