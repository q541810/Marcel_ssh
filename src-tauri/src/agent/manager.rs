//! AgentManager — 统一 agent 的组装与生命周期管理。
//!
//! 职责边界（manager 而非纯功能）：
//! - **组装**：从 [`AgentSpec`]（声明式描述）派生出 provider / registry /
//!   messages，收敛 Plan / Agent / Auto 三种模式在工具集与 system prompt 上的差异。
//! - **生命周期**：注册 [`AgentTask`]、spawn [`run_agent_loop`]、统一终态
//!   更新、取消信号清理与 panic 兜底。
//!
//! 主任务与子任务（`subagent` 工具派发）共用同一个 [`AgentManager::spawn`]
//! 入口，子代理只是 [`AgentSpec`] 叠加了角色约束，不再复制组装逻辑。
//!
//! 调用方（`commands/agent_lifecycle`、`agent/tools/subagent`）负责「决定要
//! 跑什么」（spec）与前后的事件/对话准备，不各自实现组装与 spawn。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Instant;

use futures::FutureExt;
use parking_lot::RwLock as PlRwLock;
use tauri::{AppHandle, Manager};

use crate::agent::agent_loop::{run_agent_loop, LoopContext};
use crate::agent::completion::LoopOutcome;
use crate::agent::context::meter::ToolSchema;
use crate::agent::conversation_persister::{ConversationPersister, PromptOrigin};
use crate::agent::extensions::{finish_registry, prepare_memory, TaskExtensions};
use crate::agent::system_prompt::build_system_prompt;
use crate::agent::task::{AgentMode, AgentStatus, AgentTask, AgentTaskPlan, TurnState};
use crate::agent::templates::TemplateManager;
use crate::agent::tools::subagent::{resolve_subagent_candidates, SubagentModelCandidate};
use crate::agent::tools::{mcp::register_mcp_tools, subagent, ToolRegistry};
use crate::config::keychain::{self, SecretSlot};
use crate::config::settings::{CommandApprovalEngine, ExperimentalSettings};
use crate::error::AppError;
use crate::llm::jev::JevConfig;
use crate::llm::manager::LlmManager;
use crate::llm::provider::{LlmConfig, LlmMessage, LlmRole, ToolDefinition};
use crate::llm::registry::LlmRegistry;
use crate::mcp::manager::StartupTools;
use crate::mcp::store::McpServerConfig;
use crate::AppState;

/// 任务启动时，对"从没发现过工具"的 MCP 服务器最多等多久。已有缓存（成功或失败）
/// 的服务器一律不等。
const MCP_STARTUP_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// 一个 agent 实例的角色。
#[derive(Debug, Clone, PartialEq)]
pub enum AgentRole {
    /// 主任务：由用户直接发起。
    Main,
    /// 子任务：由 `subagent` 工具派发的调研子 agent。
    Sub { parent_task_id: String },
    /// 由 `local_subagent` 派发，执行位置为桌面本机或本次任务绑定的 Android Linux 环境。
    ///
    /// 与 `Sub` 的差别只有执行侧（工具集、ctx、目标机器），见 [`audience_of`] 与
    /// `agent_loop` 的本机 ctx 分支；生命周期、级联取消、`read_history(scope=parent)`
    /// 的窗口冻结与 `Sub` 完全一致 —— 它同样有 `parent_task_id`。
    LocalSub { parent_task_id: String },
}

impl AgentRole {
    /// 是不是子 agent（`Sub` 与 `LocalSub` 都是：跳过完成通知、不进对话列表的
    /// 「主任务」语义、MCP / 多机一律不加载）。
    fn is_subtask(&self) -> bool {
        matches!(self, AgentRole::Sub { .. } | AgentRole::LocalSub { .. })
    }

    fn parent_task_id(&self) -> Option<&str> {
        match self {
            AgentRole::Sub { parent_task_id } | AgentRole::LocalSub { parent_task_id } => {
                Some(parent_task_id)
            }
            AgentRole::Main => None,
        }
    }

    /// 这个角色的 ctx 是否指向**用户自己这台电脑**（而不是 SSH 会话那台服务器）。
    /// 由 `spawn` 写进 [`LoopContext::local_side`]，agent loop 据此把 ctx 挂上
    /// `AppState.local_command_exec` 并置 `local_side = true`。
    fn is_local_side(&self) -> bool {
        matches!(self, AgentRole::LocalSub { .. })
    }
}

/// 声明式描述一次 agent 组装与运行。
pub struct AgentSpec {
    /// Frozen when the parent starts. A subsequent default switch cannot move
    /// a running task, its subagents or a pending file transfer.
    #[cfg(target_os = "android")]
    pub(crate) linux: Option<crate::linux_runtime::Environment>,
    /// 任务实例标识，由调用方生成：主任务要返回给前端，子任务要在 spawn
    /// 前 emit `SubTaskStart` 注册子对话流监听。
    pub task_id: String,
    pub mode: AgentMode,
    pub role: AgentRole,
    pub session_id: String,
    pub conversation_id: String,
    /// 主任务可直接使用快照末尾的本轮用户消息，此时不再单独传一份正文。
    pub prompt: Option<String>,
    /// 前端传入的历史消息（子任务通常为空）。
    pub history: Vec<LlmMessage>,
    /// 覆盖主模型的 model 名（子任务可选）。
    pub model_override: Option<String>,
    /// 子任务显式请求的思考强度档位（`subagent` / `local_subagent` 的
    /// `reasoning_effort` 参数，trim 后非空）。`None` = 不发送该参数，跟随模型
    /// 自身默认（旧行为）。
    ///
    /// **主任务恒为 `None`**：主任务的档位来自会话级选择（`session_efforts`），
    /// 见 `spawn` 的 2.5 段。子 agent 不继承父会话的档位，只认自己这次派发
    /// 显式请求的那一档；档位须在**实际落地模型**的声明内才会注入。
    pub reasoning_effort: Option<String>,
    /// 追加到 system prompt 的角色约束段（子任务的调研约束）。
    /// 作为拼装组件传入，与基础段一样由模板拼装器统一拼接。
    pub prompt_extra: Vec<String>,
    /// 本轮 prompt 的来源（用户输入 / 作业结算告知）。决定它在会话里的身份
    /// （落库 role，见 [`PromptOrigin`]）与「算不算用户输入」（自动继续的预算
    /// 只由用户输入重置）。主任务由 IPC 给，子任务恒为用户输入。
    pub prompt_origin: PromptOrigin,
    /// 本轮用户输入的展示快照和图片仅发路径的约定。模型正文仍取自 prompt。
    pub user_input: Option<serde_json::Value>,
    /// 审批语义覆盖：`None` = 跟随自身 `mode`（Plan 模式默认与 Auto 一样不弹
    /// 人审，除非设置了 `plan_mode_requires_approval`）；`Some(Auto)` = 命令执行
    /// 静默放行不弹人审（模型审批的 route_to_human 也不转人审），仅保留 风险
    /// 评估的「直接拒绝」硬拦截。Auto 父任务派发的只读调研子 agent 用它，避免主
    /// 任务在 Auto 全自主时子 agent 的只读命令仍弹审批窗 —— 这条覆盖**优先于**上面
    /// 的设置，用户把「Plan 模式也需要审批」打开后 Auto 父任务的子 agent 依然静默。
    pub approval_mode: Option<AgentMode>,
}

/// [`AgentManager::spawn`] 返回的任务句柄。
///
/// 主任务通常 fire-and-forget（drop 句柄即可，spawn 内部已保证终态与取消
/// 清理）；子任务通过 `join_with_status` 拿回报告和终态。
pub struct AgentTaskHandle {
    pub task_id: String,
    join: tokio::task::JoinHandle<JoinedTask>,
}

#[derive(Default)]
pub(super) struct JoinedTask {
    pub(super) report: Option<String>,
    pub(super) timed_out: bool,
}

impl AgentTaskHandle {
    pub async fn join(self) -> Option<String> {
        self.join_with_status().await.report
    }

    pub(super) async fn join_with_status(self) -> JoinedTask {
        let task_id = self.task_id.clone();
        match self.join.await {
            Ok(result) => result,
            Err(e) => {
                log::error!("agent task {} join error: {}", task_id, e);
                JoinedTask::default()
            }
        }
    }
}

// ── 「组装期间收到的停止」墓碑 ──

/// 墓碑有效期（安全网）。
///
/// 正常路径下墓碑活不过一次 `spawn`：`spawn` 开头就把它取走、注册取消表后再认领，
/// 所以只有「任务根本没起来 / 前端发了停止却没有对应的启动」才会留下它。留个上限
/// 免得这类请求永久堆积，也避免 task_id 复用（极端情况下前端可能重发同一个 id）
/// 在很久之后被一枚旧墓碑误伤。
const PENDING_CANCEL_TTL: std::time::Duration = std::time::Duration::from_secs(600);
/// 墓碑条数上限：组装窗口是秒级、来源只有用户点击；超量丢最旧的，
/// 保证这张表不会无限增长（真被塞满也只是退化回「组装期停止可能丢」）。
const PENDING_CANCEL_MAX: usize = 64;

/// `task_id → 请求停止的时间点`。进程级表：`AppState` 里没有这一类槽位，
/// 而墓碑只服务于「同一次 spawn 的组装窗口」这一瞬间。
fn pending_cancels() -> &'static std::sync::Mutex<std::collections::VecDeque<(String, Instant)>> {
    static TABLE: OnceLock<std::sync::Mutex<std::collections::VecDeque<(String, Instant)>>> =
        OnceLock::new();
    TABLE.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::new()))
}

/// 记下一枚「还没出生就被要求停止」的墓碑（同 id 去重、顺带清理过期条目）。
fn record_pending_cancel(task_id: &str) {
    let now = Instant::now();
    let mut table = pending_cancels().lock().unwrap_or_else(|e| e.into_inner());
    table.retain(|(id, at)| id != task_id && now.duration_since(*at) < PENDING_CANCEL_TTL);
    table.push_back((task_id.to_string(), now));
    while table.len() > PENDING_CANCEL_MAX {
        table.pop_front();
    }
}

/// 认领（一次性消费）某任务的停止请求。
///
/// **过期的墓碑不算命中**：它是一条陈旧的请求（上一次运行留下的），认领会把
/// 这一次才起来的同名任务开场就收掉。命中与清理在同一次遍历里完成。
fn take_pending_cancel(task_id: &str) -> bool {
    let now = Instant::now();
    let mut table = pending_cancels().lock().unwrap_or_else(|e| e.into_inner());
    let mut hit = false;
    table.retain(|(id, at)| {
        let fresh = now.duration_since(*at) < PENDING_CANCEL_TTL;
        if id == task_id {
            if fresh {
                hit = true;
            }
            return false; // 认领即消费（过期的也一并摘掉）
        }
        fresh
    });
    hit
}

/// 记录一次「停止这个任务」的请求——**无论任务在不在册都不丢**。
///
/// 为什么需要它：`spawn` 在把任务写进 `agent_tasks` 之前要读设置、解析模型
/// （密钥链）、构建工具注册表（对从没发现过工具的 MCP server 最多等几秒，见
/// `MCP_STARTUP_WAIT`）、拼 system prompt——这段窗口不是零，哪怕现在已经不会
/// 被慢 MCP 拖到几十秒。前端点「停止」时任务可能**还没在册**，若那时只回一句 `Task not
/// found`，这次停止就被整个丢掉：任务随后照常启动、照常跑完，远端命令、审批
/// 弹窗、消息落库一样不少，用户以为自己已经停下了它。
///
/// 所以：
/// - 任务在册 → 置取消态（`transition_to`，Cancelled 是吸收态、重复写幂等）
///   并置位取消信号；级联（子 agent / 后台作业 / 待审批交互）仍由调用方负责 ——
///   完整的停止语义见 [`stop_task_cascade`]，这里只落实「在册 / 不在册」两条最小分支。
/// - 任务不在册 → 记一枚墓碑，等 `spawn` 注册完取消表后认领。
///
/// **不要在持有 `agent_tasks` 写锁时调用**：本函数要读写同一把锁
/// （`parking_lot::RwLock` 不可重入，同线程再取读锁会死锁）。调用点先
/// `drop(tasks)` 再调。
pub(crate) fn request_cancel(state: &AppState, task_id: &str) {
    // 在读锁内记下请求，防止刚查到未登记，spawn 就已经完成登记和最后一次认领。
    let tasks = state.agent_tasks.read();
    if !tasks.contains_key(task_id) {
        record_pending_cancel(task_id);
        return;
    }
    drop(tasks);
    apply_pending_cancel(&state.agent_tasks, &state.task_cancel, task_id);
}

/// 应用一次停止：任务收成 `Cancelled` 并发出取消信号。
///
/// 抽成自由函数（只依赖任务表与取消表，不依赖整个 `AppState`）是为了让「取消
/// 表已有接收端」这条顺序约束可测——顺序错就退化成「用户以为停了，任务照常在
/// 后台跑完」。任务记录已被剪掉时不写状态（无从写起），但信号照发。
fn apply_pending_cancel(
    tasks: &std::sync::Arc<PlRwLock<HashMap<String, AgentTask>>>,
    cancel: &crate::cancel::CancellationRegistry,
    task_id: &str,
) {
    if let Some(task) = tasks.write().get_mut(task_id) {
        if task.status.is_running() {
            task.transition_to(AgentStatus::Cancelled);
        }
    }
    // 必须在取消表注册**之后**调用：表里没有接收端时 send 会丢，而 agent loop
    // 只在取消信号上中断正在进行的 LLM 调用（任务状态是每轮开头才查）。
    cancel.cancel(task_id);
}

/// 从这个任务往上找到整棵任务树的根（`parent_task_id` 链的最顶层）。
///
/// 为什么停止要先找根：子 agent 永远只是父任务**同步等待中的一次调用**，用户从任何
/// 一个节点点停止（子 agent 的审批弹窗里就有「拒绝并停止任务」）想停的都是这一整件活。
/// 只停下层的话，父任务会拿到一个「已取消」的工具结果，然后照常继续这一轮、甚至可以
/// 立刻再派一个续派——表现就是「点了停止，agent 还在调子 agent」。
///
/// 父任务记录已不在表里（被剪枝）或链上有环时，停在最远能确认的那一层：没有记录就
/// 无从判断再往上的归属，硬猜只会停错树。
pub(crate) fn root_task_id(tasks: &HashMap<String, AgentTask>, task_id: &str) -> String {
    const MAX_DEPTH: usize = 16;
    let mut current = task_id.to_string();
    let mut seen = std::collections::HashSet::new();
    seen.insert(current.clone());
    for _ in 0..MAX_DEPTH {
        let Some(parent) = tasks
            .get(&current)
            .and_then(|t| t.parent_task_id.as_deref())
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
        else {
            break;
        };
        if !tasks.contains_key(&parent) || !seen.insert(parent.clone()) {
            break;
        }
        current = parent;
    }
    current
}

/// 收集 task_id 及其全部后代子任务（`subagent` / `local_subagent` 工具派发的
/// 子 agent）。
///
/// 子agent不能再派发子agent（plan 工具集无 subagent 工具 + 工具内嵌套防御），
/// 一层即可覆盖全部后代；这里仍用 BFS，防御任何残留的多层结构。
pub(crate) fn collect_descendant_tasks(
    tasks: &HashMap<String, AgentTask>,
    task_id: &str,
) -> Vec<String> {
    let mut to_cancel: Vec<String> = vec![task_id.to_string()];
    let mut idx = 0;
    while idx < to_cancel.len() {
        let parent = to_cancel[idx].clone();
        for (tid, t) in tasks.iter() {
            if t.parent_task_id.as_deref() == Some(parent.as_str()) && !to_cancel.contains(tid) {
                to_cancel.push(tid.clone());
            }
        }
        idx += 1;
    }
    to_cancel
}

/// 停止一个任务及其全部后代 —— **「点停止」的唯一实现**。
///
/// 以下入口共用它，保证停止语义逐项一致：
/// - 用户点停止按钮或强制插入；
/// - SSH 会话断开观察者（见 [`stop_tasks_for_disconnected_session`]）。
///
/// 任务收成 `Cancelled`（吸收态、幂等）、解除挂起的审批 / 提问、置位取消信号
/// （中断在飞的 LLM 调用），并取消任务名下的传输、远端和本机命令及后台作业。
///
/// 返回本次涉及的 task id 个数（含后代，以及「不在册」时那枚墓碑），供调用方记日志。
pub(crate) async fn stop_task_cascade(app: &AppHandle, state: &AppState, task_id: &str) -> usize {
    // 先找根：停止永远指「这一整件活」，不管用户点的是主 agent 还是某个子 agent。
    // （子 agent 只是父任务同步等待中的一次调用，只停下层会让父任务拿到「已取消」后
    // 继续这一轮、甚至再派一个续派。）
    let root_id = {
        let tasks = state.agent_tasks.read();
        root_task_id(&tasks, task_id)
    };
    if root_id != task_id {
        log::info!(
            "Stop requested on sub-agent task {}; stopping the whole tree from root {}",
            task_id,
            root_id
        );
    }
    // 级联取消：停掉该任务及其全部子agent。子任务与主任务一样要置
    // Cancelled——子agent loop 的退出检查（is_task_cancelled）只看 status，
    // 不置状态的话取消场景会被 subagent 工具误报为「执行失败」。
    // 收集后代与置取消态必须在同一把写锁里：否则新子任务可能插在快照与写入之间，
    // 既没被本次级联收走，登记时又看到父任务仍在运行。
    let (tasks_to_cancel, requested_while_absent) = {
        let mut tasks = state.agent_tasks.write();
        let tasks_to_cancel = collect_descendant_tasks(&tasks, &root_id);
        let mut found = false;
        for tid in &tasks_to_cancel {
            if let Some(task) = tasks.get_mut(tid) {
                // 只停「还在消耗算力」的任务。`transition_to` 只把 Cancelled 当
                // 吸收态，对已完成 / 已失败的任务写 Cancelled 会实打实改写历史；
                // 用 `hand_back` 交回的子 agent 也已经收场（后端记录是 Completed，
                // 前端是非 busy 的「已交回」、仍可续派）——把它改成已取消既改写
                // 历史，又和前端分叉，并不会少烧一秒 token。
                if task.status.is_running() {
                    task.transition_to(AgentStatus::Cancelled);
                }
                // `found` 只表示「记录在册」，与上面写没写状态无关：任务已终态时
                // 仍要走下面的命令 / 作业 / 交互清理，也不能退回墓碑路径——那会
                // 在 `apply_pending_cancel` 里把终态任务重新写成 Cancelled。
                found = true;
            }
        }
        (tasks_to_cancel, !found)
    };

    // 任务还没在册：组装期间点停止（`spawn` 要先做设置/MCP/skill 读取与模型解析
    // 才把任务写进表，首次发现 MCP 工具时这个窗口可达数秒）。这里必须把取消
    // 请求**记下来**并当成功返回，而不是回一句 Task not found——那会变成前端看不见
    // 的 rejection，任务随后照常启动、照常跑完。
    // 注意：必须在释放上面的写锁之后再调用（本函数要再取同一把锁）。
    if requested_while_absent {
        request_cancel(state, &root_id);
        log::info!(
            "Stop requested before task {} was registered; recording it",
            root_id
        );
        return tasks_to_cancel.len();
    }

    // 解除挂起交互：经 AgentInteractionManager 取消并在队列中淘汰，通知前端更新
    for tid in &tasks_to_cancel {
        state.task_cancel.cancel(tid);
        state.agent_interaction.cancel_task_interactions(app, tid);
    }

    for tid in &tasks_to_cancel {
        // 工具返回后才会走 finalize_task。排队和传输中的工具现在就要收到取消。
        crate::agent::transfer::cancel_task_transfers(state, tid).await;
    }
    for tid in &tasks_to_cancel {
        // bash 以 Agent task_id 注册到统一命令 manager；任务停止属级联
        // 取消 → Task，与界面直接取消（User）、Agent job_kill（Agent）
        // 区分，job_output 的终止来源文案据此渲染。
        // 前台执行走 cancel_with_reason（注册表最后一条 exec）；
        // 后台作业可能多条并存，cancel_task_jobs 逐个 kill + 释放
        // 结算通知通道（让挂起的 agent loop 立即醒来以取消收场）。
        let _ = state
            .command_exec
            .cancel_with_reason(tid, crate::command_exec::CancelReason::Task)
            .await;
        let _ = state.command_exec.cancel_task_jobs(tid).await;
        // 本机执行是另一套 manager（没有 SSH 会话可断连级联，见 AppState 的
        // `local_command_exec` 注释），停止任务同样要停它名下的本机作业与前台
        // 执行——否则用户点了停止，本机上跑的构建 / 脚本还在继续。两类调用的
        // 分工与上面完全一致（前台走注册表，后台作业逐个终止）。
        let _ = state
            .local_command_exec
            .cancel_with_reason(tid, crate::command_exec::CancelReason::Task)
            .await;
        let _ = state.local_command_exec.cancel_task_jobs(tid).await;
    }
    if tasks_to_cancel.len() > 1 {
        log::info!(
            "Cancelled task {} and {} sub-agent(s)",
            task_id,
            tasks_to_cancel.len() - 1
        );
    }
    tasks_to_cancel.len()
}

/// 会话 → 绑在它上面、**仍在运行**的任务 id 列表（纯函数，便于测试）。
///
/// 只取运行中的：终态任务不收停止——`transition_to` 只把 `Cancelled` 当吸收态，
/// 对一个刚 `Completed` 的任务写 `Cancelled` 是实打实地改写状态。
fn running_task_ids_in(tasks: &HashMap<String, AgentTask>, session_id: &str) -> Vec<String> {
    tasks
        .values()
        .filter(|t| t.session_id == session_id && t.status.is_running())
        .map(|t| t.id.clone())
        .collect()
}

/// [`running_task_ids_in`] 的 `AppState` 版本。
pub(crate) fn running_task_ids_for_session(state: &AppState, session_id: &str) -> Vec<String> {
    running_task_ids_in(&state.agent_tasks.read(), session_id)
}

/// SSH 会话断开：把绑在该会话上的在跑任务逐个按「点停止」收场（各带子 agent 级联）。
///
/// 为什么要停：会话没了，这些任务依赖的工具一个也做不成；而前端在断连路径上会
/// 把任务就地收成「已取消」并拆掉事件通道，之后它们在界面上既看不见、也没有入口
/// 再停（停止按钮只对运行中的任务亮）。不停的话就是白烧 token 往会话里写消息。
///
/// 为什么走「点停止」这套：它已是四层（任务状态 / 落库 turn_state / 前端 store /
/// UI）验证过的一致性收尾，另起一套只会分叉。
///
/// 停的范围是**这一棵棵任务树**：同一棵树上的子 agent 可能跑在别的机器上
/// （multi_host），它们照样在级联里被停掉 —— 会话断了，这次行动已经没有意义。
pub(crate) async fn stop_tasks_for_disconnected_session(
    app: &AppHandle,
    state: &AppState,
    session_id: &str,
) {
    let task_ids = running_task_ids_for_session(state, session_id);
    if task_ids.is_empty() {
        return;
    }
    log::info!(
        "SSH 会话 {} 断开：级联停止 {} 个 agent 任务（含其子 agent）",
        session_id,
        task_ids.len()
    );
    for tid in &task_ids {
        // 同一棵树可能有多个任务都绑在这个会话上（子 agent 不传 host 时继承父
        // 会话），逐个调是幂等的。
        stop_task_cascade(app, state, tid).await;
    }
}

/// 统一管理 agent 的组装与生命周期。
pub struct AgentManager {
    state: AppState,
    role_tools: Option<std::collections::HashSet<String>>,
}

impl AgentManager {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            role_tools: None,
        }
    }

    pub(super) fn with_subagent_role(
        mut self,
        role: Option<&super::conversation::SubagentRole>,
    ) -> Self {
        self.role_tools = role.map(|role| role.tools.iter().cloned().collect());
        self
    }

    /// 按当前设置解析「工具集输入」：启用技能、启用的 MCP server、实验开关。
    ///
    /// `spawn` 与 [`Self::current_tool_definitions`] 共用同一来源——两处各写一份
    /// 必然分叉，而工具清单一分叉，摘要调用与常规请求的 tools 段就不再一致
    /// （上下文压缩把"与常规请求对齐"当作减少信息丢失的手段）。
    async fn resolve_tool_inputs(
        &self,
    ) -> (
        Vec<crate::skills::store::Skill>,
        Vec<McpServerConfig>,
        ExperimentalSettings,
    ) {
        let settings = self.state.settings.read().await;
        let skills = self.state.skill_store.read().await;
        let mcp_store = self.state.mcp_store.read().await;
        let experimental_settings = settings.experimental_settings.clone();
        let mut enabled_skills = skills
            .list()
            .iter()
            .filter(|s| s.enabled)
            .cloned()
            .collect::<Vec<_>>();
        let enabled_mcp_servers = mcp_store
            .list()
            .iter()
            .filter(|s| s.enabled)
            .cloned()
            .collect::<Vec<_>>();

        if !crate::agent::tools::html_render_enabled(&experimental_settings) {
            enabled_skills.retain(|skill| skill.id != crate::skills::builtin::VISUALIZE_SKILL_ID);
        }
        (enabled_skills, enabled_mcp_servers, experimental_settings)
    }

    /// 「该会话下一次常规请求」会下发的工具 schema（角色 Main，模式取设置里持久化的
    /// 当前模式）：供手动压缩（无运行中任务）复用，让摘要调用与常规请求的 tools 段
    /// 一致。走 `spawn` 同一个 `build_registry`，工具集将来怎么变都自动跟上。
    ///
    /// 与常规请求同样过一遍状态门控（见 `apply_state_gate`）。这里问的是**压缩前**
    /// 那一刻的状态——摘要要解释的是压缩之前那段历史里的工具调用；首次压缩时那段
    /// 历史里不可能有 `read_history` 调用（工具当时还没出现），所以不会因此失配。
    ///
    /// 模式来源：前端切换模式时经 `taskStore.setMode` 写入 `defaultAgentMode`，
    /// 即下一次请求实际会用的模式；未知值回落 `Agent`，只影响工具清单不影响安全边界。
    pub async fn current_tool_definitions(
        &self,
        conversation_id: &str,
        vision: bool,
    ) -> ToolSchema {
        let (enabled_skills, enabled_mcp_servers, experimental_settings) =
            self.resolve_tool_inputs().await;
        // 与 spawn 同源：手动压缩的摘要请求要拿到和常规请求一致的 tools 段
        // （含配置了候选清单时的 subagent model 参数）。
        let (mode, llm_registry) = {
            let settings = self.state.settings.read().await;
            (
                AgentMode::from_settings_str(&settings.default_agent_mode),
                settings.llm_registry.clone(),
            )
        };
        // 手动压缩只构建同源工具定义，不运行 WASM 或触发任何事件。
        let extensions = match self.state.memory.app() {
            Some(app) => TaskExtensions::load(app, conversation_id, true)
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let registry = self
            .build_registry(
                &AgentRole::Main,
                #[cfg(target_os = "android")]
                crate::linux_runtime::environment(None).await.ok(),
                &mode,
                &enabled_skills,
                &enabled_mcp_servers,
                &experimental_settings,
                &llm_registry,
                vision,
                extensions.as_ref(),
            )
            .await;
        let expose = self
            .state
            .conversation_db
            .has_readable_history(conversation_id)
            .unwrap_or(true);
        ToolSchema::new(apply_state_gate(
            build_definitions(&registry, &mode),
            expose,
        ))
    }

    /// 组装并启动一个 agent 实例。负责：
    /// 1. 注册 [`AgentTask`]（主任务额外恢复最近一次 plan）；
    /// 2. 从 spec 派生 provider / registry / messages；
    /// 3. spawn [`run_agent_loop`] 并统一终态更新、取消清理与 panic 兜底。
    pub async fn spawn(
        &self,
        app: &AppHandle,
        spec: AgentSpec,
    ) -> Result<AgentTaskHandle, AppError> {
        let permit = self
            .state
            .conversation_activity
            .try_turn(&spec.conversation_id)?;
        self.spawn_reserved(app, spec, permit).await
    }

    /// 入口在读取历史之前就取得占用，成功后随任务一起移入后台。
    pub(crate) async fn spawn_reserved(
        &self,
        app: &AppHandle,
        spec: AgentSpec,
        permit: crate::agent::activity::TurnPermit,
    ) -> Result<AgentTaskHandle, AppError> {
        if !permit.covers(&self.state.conversation_activity, &spec.conversation_id) {
            return Err(AppError::Agent("任务与占用的会话不一致".into()));
        }
        let task_id = spec.task_id.clone();

        // 组装开始前就存在的停止请求：**当场消费掉**。它落在这里的两种情形都是
        // 「任务还没起来就被要求停止」——记下来，注册完取消表后立刻收场。消费（而
        // 不是留给后面再取）还保证墓碑不会陪着一路组装的失败路径长期残留。
        let cancel_requested_before_spawn = take_pending_cancel(&task_id);

        // ── 1. 读取设置 ──
        let (llm_registry, mut agent_settings) = {
            let settings = self.state.settings.read().await;
            (
                settings.llm_registry.clone(),
                settings.agent_mode_settings.clone(),
            )
        };
        let (enabled_skills, enabled_mcp_servers, experimental_settings) =
            self.resolve_tool_inputs().await;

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
        let extensions = match spec.role.parent_task_id() {
            Some(id) => {
                let parent = self
                    .state
                    .agent_tasks
                    .read()
                    .get(id)
                    .and_then(|task| task.extensions.as_ref().map(TaskExtensions::for_child));
                if parent.is_none() && app.try_state::<crate::plugins::PluginManager>().is_some() {
                    return Err(AppError::Agent(
                        "父任务的插件选择已失效，请重新发起任务".into(),
                    ));
                }
                parent
            }
            None => {
                TaskExtensions::load(
                    app,
                    &spec.conversation_id,
                    spec.prompt_origin.is_user_input(),
                )
                .await?
            }
        };
        let hooks = extensions
            .as_ref()
            .map(TaskExtensions::hooks)
            .unwrap_or_default();
        let model_routing = extensions
            .as_ref()
            .and_then(TaskExtensions::model_routing)
            .map(|service| {
                // 主对话选择传的是模型 ID。原先的宽松解析可能匹配另一渠道同名模型
                // 或退回首项，都不能当作用户已选择的来源。
                let expected = requested_model.unwrap_or(&llm_registry.last_used_model_id);
                if !expected.is_empty() && expected != resolved.model_id {
                    return Err(AppError::Agent("当前模型已失效，请重新选择后发送".into()));
                }
                super::agent_loop::ModelRouting::new(
                    service,
                    &llm_registry,
                    &resolved.model_id,
                    global_window,
                    resolved.credential_version,
                    self.state.session_efforts.read().get(&spec.conversation_id),
                )
            })
            .transpose()?;
        let registry = self
            .build_registry(
                &spec.role,
                #[cfg(target_os = "android")]
                spec.linux.clone(),
                &spec.mode,
                &enabled_skills,
                &enabled_mcp_servers,
                &experimental_settings,
                &llm_registry,
                resolved.config.vision,
                extensions.as_ref(),
            )
            .await;
        let tools = build_definitions(&registry, &spec.mode);

        // ── 4.5 多机操控：主任务注入机器清单段（子任务不注入——它们的
        //     目标机器由父任务经 subagent(host=...) 显式指定，系统提示已含约束）──
        let mut prompt_extra = spec.prompt_extra.clone();
        #[cfg(target_os = "android")]
        if let Some(guest) = spec.linux.as_ref() {
            let local_sub = spec.role.is_local_side();
            let primary = !local_sub
                && self
                    .state
                    .ssh_manager
                    .get_connection_id(&spec.session_id)
                    .await
                    .as_deref()
                    == Some(guest.connection_id().as_str());
            prompt_extra.push(TemplateManager.render_fragment(
                "本机Linux",
                &serde_json::json!({
                    "primary":primary,
                    "local_sub":local_sub,
                    "phone_mounted":guest.phone_mounted,
                    "shared_folder":guest.shared_folder,
                    "transfers":!local_sub && registry.get("upload_file").is_some()
                }),
            ));
        }
        if spec.role == AgentRole::Main {
            if let Some(section) = crate::multi_host::build_prompt_section(
                &self.state,
                &spec.session_id,
                registry.get("upload_file").is_some(),
            )
            .await
            {
                prompt_extra.push(section);
            }
        }

        // ── 4.6 长期记忆段：主任务取本会话冻结的快照（同一段对话里逐字节不变，
        //     前缀缓存不被打穿）；子 agent 取目标机器的只读版（本机子 agent 的哨兵
        //     会话不在 SSH 管理器里，自然只剩全局）。记忆关闭时为空串。
        let (memory_scope, memory_section, plugin_memory) = prepare_memory(
            extensions.as_ref(),
            &self.state,
            &spec.conversation_id,
            &spec.session_id,
            spec.role.is_subtask(),
        )
        .await?;

        // ── 5. 组装 messages（含角色约束段统一拼装） ──
        let messages = build_agent_messages(
            &TemplateManager,
            &spec.session_id,
            &tools,
            spec.history,
            // 这一轮的 prompt 照常作为新的 user 消息接在子 agent 对话后面（续派
            // 与首次派发走同一条路）。
            spec.prompt,
            &agent_settings.system_prompt,
            &spec.mode,
            audience_of(&spec.role),
            &prompt_extra,
            // 手机端的 Browser 会在搜索时降级成 Html，同样属于噪音档，所以只认「不是 Api」。
            !extensions
                .as_ref()
                .is_some_and(TaskExtensions::custom_search)
                && experimental_settings.web_search_v2.mode
                    != crate::config::settings::WebSearchMode::Api,
            &memory_section,
        )?;

        // 子任务：冻结"父会话回读窗口"的上界 —— 派发这一刻父会话最后一条已落库
        // 消息（主 agent 此刻的上下文末尾）。子代理 `read_history(scope=parent)`
        // 靠它把可读范围钉死在"派发我之前"。记不下来就留 None：工具会明确报错，
        // 而不是把窗口放开成"不限上界"。
        let parent_history_upto: Option<String> = spec
            .role
            .parent_task_id()
            .and_then(|pid| {
                let tasks = self.state.agent_tasks.read();
                tasks.get(pid).map(|t| t.conversation_id.clone())
            })
            .and_then(|parent_conversation_id| {
                self.state
                    .conversation_db
                    .history_tail_anchor(&parent_conversation_id)
                    .ok()
                    .flatten()
            });

        // 所有可能失败的组装步骤完成后再提交运行态。spawn 返回 Err 时，
        // 不会留下前端拿不到 task_id、后端却永久视为 running 的幽灵任务。
        {
            let mut task = AgentTask {
                id: task_id.clone(),
                session_id: spec.session_id.clone(),
                conversation_id: spec.conversation_id.clone(),
                // 原文已交给本轮消息，任务列表从前端取。保留字段形状，避免最近
                // 200 个已结束任务各自再留一份正文、文本附件和 Skill 全文。
                prompt: String::new(),
                mode: spec.mode.clone(),
                status: AgentStatus::Planning,
                has_plan: false,
                created_at: chrono::Utc::now(),
                parent_task_id: spec.role.parent_task_id().map(String::from),
                // 本任务实际使用的模型 id：子 agent 派发时据此继承父模型
                model_id: Some(resolved.model_id.clone()),
                // 回合锚点由 agent loop 开头 `begin_turn` 回填（那里才落库
                // user 消息）；此处先置空。
                turn_anchor_id: None,
                parent_history_upto,
                failure: None,
                handed_back: false,
                interjection: super::interjection::InterjectionSlot::new(resolved.config.vision),
                extensions: extensions.clone(),
            };
            let mut tasks = self.state.agent_tasks.write();
            // 子工具的准备/组装可能跨过父任务的停止。与级联停止共用同一把锁，
            // 保证「先登记就被级联找到；后登记就继承父任务取消态」。
            if task
                .parent_task_id
                .as_deref()
                .and_then(|parent_id| tasks.get(parent_id))
                .is_some_and(|parent| parent.status.is_cancelled())
            {
                task.transition_to(AgentStatus::Cancelled);
            }
            tasks.insert(task_id.clone(), task);
        }
        if spec.role == AgentRole::Main {
            self.restore_latest_plan(&task_id, &spec.conversation_id);
            // 后台复盘：本会话还在继续（挂着的空闲定时器作废）；同一台机器上别的
            // 会话挂着的定时器立即触发——用户已经转去干别的了。
            self.state.memory.reflector.on_turn_started(
                &self.state,
                &spec.conversation_id,
                memory_scope.connection_id.as_deref(),
            );
        }
        // 主任务收尾时挂空闲定时器（见下方 spawn 里的 finalize 之后）。
        let reflect_hook: Option<(String, String, String)> =
            (spec.role == AgentRole::Main).then(|| {
                (
                    spec.conversation_id.clone(),
                    memory_scope.connection_id.clone().unwrap_or_default(),
                    spec.session_id.clone(),
                )
            });

        // ── 6. spawn + 生命周期 ──
        // 取消通道注册进统一表。guard 必须**活到任务结束**，所以它随下面
        // `tokio::spawn` 的 future 一起被捕获：在外面建、在外面 drop 的话，表里
        // 唯一的 sender 立刻消失，而 agent loop 把「通道关闭」也当成取消
        // （`llm/manager.rs` 的 `select!` 里 `rx.changed()` 的 Err 同样命中取消
        // 分支）—— 任务会在开跑前把自己取消掉。
        let cancel_registration = self.state.task_cancel.register(&task_id);

        // 组装期间用户点过停止（见 `request_cancel`）？认领这枚墓碑：任务收成
        // `Cancelled` 并置位取消信号，agent loop 第一轮开头就按取消退出——不发
        // 请求、不执行任何工具，收尾走 `TurnState::Cancelled`。
        //
        // 位置很讲究：必须在 `register` **之后**（信号要发给在册的那条通道，
        // 注册前 send 会因为表里没有接收端而丢），又不能靠把 `agent_tasks.insert`
        // 提前来实现（提交放最后是为了不留「前端拿不到 task_id、后端却永久
        // running」的幽灵任务，见上面的注释）。
        //
        // 两次取用分开写（不用 `||` 短路）：组装**期间**记下的那枚墓碑也必须
        // 被消费掉，否则它会留在表里，之后被同一 id 的另一次启动误领。
        let cancel_requested_during_spawn = take_pending_cancel(&task_id);
        // 任务登记后、取消通道登记前也可能收到停止；继承父任务取消态走同一条路。
        // 此时补发信号，避免只改了状态却没取消正在进行的模型调用。
        let already_cancelled = self
            .state
            .agent_tasks
            .read()
            .get(&task_id)
            .is_some_and(|task| task.status.is_cancelled());
        if cancel_requested_before_spawn || cancel_requested_during_spawn || already_cancelled {
            log::info!(
                "Agent task {} 在组装期间已被要求停止，注册取消表后立即收场",
                task_id
            );
            // 任务记录此刻已提交 → 走「在册」那条路（置取消态 + 发信号）。
            request_cancel(&self.state, &task_id);
        }

        // 此处到 tokio::spawn 之间不能再 await。否则调用方退出时表里的任务无人收尾。
        // 组装期间断开的 SSH 会话在 loop 入口补查，断开观察者也已能找到这个任务。
        let loop_ctx = LoopContext {
            ssh: self.state.ssh_manager.clone(),
            session_id: spec.session_id.clone(),
            app: app.clone(),
            state: self.state.clone(),
            registry,
            conversation_id: spec.conversation_id.clone(),
            conv_db: self.state.conversation_db.clone(),
            cancel_rx: cancel_registration.receiver(),
            is_subtask: spec.role.is_subtask(),
            // 本机子 agent：目标机器是用户自己这台电脑 —— agent loop 据此把
            // `ToolContext` 挂上 `AppState.local_command_exec` 并置 `local_side`。
            local_side: spec.role.is_local_side(),
            prompt_origin: spec.prompt_origin,
            plugin_memory,
            model_routing,
            extensions,
            hooks: hooks.clone(),
            user_input: spec.user_input,
        };

        let app = app.clone();
        let is_subtask = loop_ctx.is_subtask;
        let state_cleanup = self.state.clone();
        let task_id_owned = task_id.clone();
        let mode_owned = spec.mode.clone();
        let approval_mode_owned = spec.approval_mode.clone();
        let join = tokio::spawn(async move {
            // catch_unwind：无论 run_agent_loop 内部是否 panic，终态更新与
            // 取消清理都保证执行（此前主任务丢弃 JoinHandle，panic 时泄漏）。
            let result = std::panic::AssertUnwindSafe(run_agent_loop(
                task_id_owned.clone(),
                llm_manager,
                messages,
                tools,
                mode_owned,
                approval_mode_owned,
                agent_settings,
                approval_cfg,
                jev_cfg,
                loop_ctx,
            ))
            .catch_unwind()
            .await;
            let mut outcome = match result {
                Ok(outcome) => outcome,
                Err(e) => {
                    log::error!("agent task {} panicked: {:?}", task_id_owned, e);
                    LoopOutcome::failed("Agent 任务意外中断，请重试".into())
                }
            };
            crate::agent::plan_handler::emit_final_plan_normalized(
                &app,
                &state_cleanup,
                &task_id_owned,
            );
            if let Some(turn_state) = finalize_task(&state_cleanup, &task_id_owned, &mut outcome) {
                log::info!(
                    "Agent task {} 收尾状态: {}",
                    task_id_owned,
                    turn_state.as_str()
                );
            }
            // 长期记忆：这一轮结束，挂空闲定时器（一段时间没有新回合 = 告一段落，
            // 后台复盘；停止 / 失败的回合同样复盘——教训往往就在那里）。
            if let Some((conversation_id, connection_id, session_id)) = &reflect_hook {
                state_cleanup
                    .memory
                    .reflector
                    .on_turn_finished_with_callback(
                        &state_cleanup,
                        conversation_id,
                        connection_id,
                        session_id,
                        hooks.finish(&outcome),
                    );
            }
            drop(cancel_registration);
            drop(permit);
            // 停止与失败在 finalize_task 中定序。随 join 交付最终标记，避免任务表清理后丢失超时。
            let timed_out = matches!(
                outcome,
                LoopOutcome::Failed {
                    timed_out: true,
                    ..
                }
            );
            let report = outcome
                .publish(&app, &state_cleanup, &task_id_owned, is_subtask)
                .await;
            prune_terminal_tasks(&state_cleanup, 200);
            JoinedTask { report, timed_out }
        });

        log::info!("Agent task started: {} ({:?})", task_id, spec.mode);
        Ok(AgentTaskHandle { task_id, join })
    }

    /// 按模式派生工具集（含 MCP 注册）。
    ///
    /// 「谁能拿到哪些内置工具」的收敛发生在 [`build_role_registry`]（角色 × 模式 +
    /// 本机收窄）；这里为主任务注册 MCP 工具。
    async fn build_registry(
        &self,
        role: &AgentRole,
        #[cfg(target_os = "android")] linux: Option<crate::linux_runtime::Environment>,
        mode: &AgentMode,
        enabled_skills: &[crate::skills::store::Skill],
        enabled_mcp_servers: &[McpServerConfig],
        experimental_settings: &ExperimentalSettings,
        llm_registry: &LlmRegistry,
        vision: bool,
        extensions: Option<&TaskExtensions>,
    ) -> Arc<ToolRegistry> {
        let mut registry = build_role_registry(
            role,
            mode,
            enabled_skills,
            experimental_settings,
            &resolve_subagent_candidates(llm_registry),
        );
        // 子 agent 只携带核心工具，不连接 MCP 服务器。
        // 「子 agent 没有 subagent / plan 三件套」这一条不在本处删减：
        // 它由工具声明表的 `ToolRoles::MainOnly` 表达，见
        // `tools/mod.rs` 的 `BUILTIN_TOOLS_COMMON`。
        #[cfg(target_os = "android")]
        registry.bind_linux(linux);
        if !role.is_subtask() {
            // MCP 工具：用上次发现的缓存，不为慢 / 连不上的服务器拖住任务启动
            // （详见 `McpManager::tools_for_startup`）。各服务器并行问，互不拖累。
            let mut set = tokio::task::JoinSet::new();
            for server in enabled_mcp_servers {
                let mgr = self.state.mcp_manager.clone();
                let server = server.clone();
                set.spawn(async move {
                    let tools = mgr.tools_for_startup(&server, MCP_STARTUP_WAIT).await;
                    (server, tools)
                });
            }
            while let Some(result) = set.join_next().await {
                match result {
                    Ok((server, StartupTools::Unavailable(reason))) => {
                        log::warn!("MCP [{}] 本次任务未带上其工具: {}", server.name, reason)
                    }
                    Ok((server, found)) => {
                        register_mcp_tools(&mut registry, &server, found.into_tools())
                    }
                    Err(join_err) => log::warn!("MCP 刷新任务 panic: {}", join_err),
                }
            }
        }
        // 长期记忆总开关关着：记忆工具整对摘掉（系统提示词也不会有记忆段，见
        // `memory::inject`）——不给模型一条注定失败的路。
        if !self.state.settings.read().await.memory_settings.enabled {
            for name in crate::agent::tools::MEMORY_TOOLS {
                registry.remove(name);
            }
        }
        finish_registry(registry, mode, extensions, self.role_tools.as_ref(), vision)
    }

    /// 主任务：从 SQLite 恢复该 conversation 最近一条 plan 挂到新 task。
    fn restore_latest_plan(&self, task_id: &str, conversation_id: &str) {
        if self.state.plans.read().get(task_id).is_some() {
            return;
        }
        match self
            .state
            .conversation_db
            .load_latest_plan_by_conversation(conversation_id)
        {
            Ok(Some(plan_json)) => match serde_json::from_str::<AgentTaskPlan>(&plan_json) {
                Ok(mut plan) => {
                    plan.task_id = task_id.to_string();
                    self.state.plans.write().insert(task_id.to_string(), plan);
                    if let Some(task) = self.state.agent_tasks.write().get_mut(task_id) {
                        task.has_plan = true;
                    }
                    log::info!(
                        "Restored plan for new task {} from conversation {}",
                        task_id,
                        conversation_id
                    );
                }
                Err(e) => {
                    log::warn!(
                        "Failed to deserialize plan for conversation {}: {}",
                        conversation_id,
                        e
                    );
                }
            },
            Ok(None) => {}
            Err(e) => {
                log::warn!(
                    "Failed to load latest plan for conversation {}: {}",
                    conversation_id,
                    e
                );
            }
        }
    }
}

// ── 私有组装辅助 ──

/// 按角色构建 Plan 模式工具集。
///
/// `AgentRole` 是 manager 的概念，`ToolAudience` 是工具层的概念；这里做一次映射，
/// 免得 `tools` 反向依赖 manager（子 agent 的工具收敛规则本身写在声明表的
/// `ToolRoles` 里，不在这里删减）。
///
/// 抽成自由函数便于单测，避免为 `build_registry` 私有方法构造整个 `AppState`。
fn build_plan_registry(
    role: &AgentRole,
    enabled_skills: &[crate::skills::store::Skill],
    experimental_settings: &ExperimentalSettings,
) -> ToolRegistry {
    ToolRegistry::build_for_plan_mode(audience_of(role), enabled_skills, experimental_settings)
}

/// `AgentRole` → 工具层可见性角色。
///
/// 穷尽 `match` 是刻意的：新增角色时这里必须显式回答「它的工具集面向谁」，
/// 不会被 `_ =>` 悄悄继承成 Main。
fn audience_of(role: &AgentRole) -> crate::agent::tools::ToolAudience {
    match role {
        AgentRole::Main => crate::agent::tools::ToolAudience::Main,
        AgentRole::Sub { .. } => crate::agent::tools::ToolAudience::Sub,
        AgentRole::LocalSub { .. } => crate::agent::tools::ToolAudience::LocalSub,
    }
}

/// 按「角色 × 模式」派生 registry（含本机子 agent 的收窄）。
///
/// 抽成自由函数可单测本机子 agent 的工具集，无需准备 MCP 服务器与 AppState。
///
/// 收窄只对本机角色发生：`ToolRegistry::remove` 按名字剔（清单与理由见
/// [`crate::agent::tools::LOCAL_SUB_EXCLUDED_TOOLS`]）——`roles` 这一维表达不了
/// 「`Both` 里哪些是远端语义」，`side` 声明也没法在这里按角色过滤。
///
/// **Plan 模式同样收窄**：Plan 的 `build_for_plan_mode` 会放进 `read_file` /
/// `list_directory` / `search_files` / `system_info` 这些远端只读工具，对本机子
/// agent 全是错的机器。
fn build_role_registry(
    role: &AgentRole,
    mode: &AgentMode,
    enabled_skills: &[crate::skills::store::Skill],
    experimental_settings: &ExperimentalSettings,
    subagent_choices: &[SubagentModelCandidate],
) -> ToolRegistry {
    let mut registry = match mode {
        AgentMode::Plan => build_plan_registry(role, enabled_skills, experimental_settings),
        AgentMode::Agent | AgentMode::Auto => ToolRegistry::build_mut_for_mode(
            audience_of(role),
            enabled_skills,
            experimental_settings,
        ),
    };
    if role.is_local_side() {
        for name in crate::agent::tools::LOCAL_SUB_EXCLUDED_TOOLS {
            registry.remove(name);
        }
    }
    inject_subagent_model_choices(&mut registry, role, subagent_choices);
    registry
}

/// 把用户配置的子agent 候选模型注入 `subagent` / `local_subagent` 工具实例。
///
/// 仅主任务 registry 做注入：这两个工具都是 `ToolRoles::MainOnly`，角色收敛已在
/// 上面完成；用 `get()` 探测而不是按名字盲插，声明表将来怎么变都不会注错对象。
/// `register` 同名后者胜，直接覆盖声明表建出的无候选实例。候选为空时不注入，
/// 工具定义与未配置前逐字节一致。
fn inject_subagent_model_choices(
    registry: &mut ToolRegistry,
    role: &AgentRole,
    choices: &[SubagentModelCandidate],
) {
    if *role != AgentRole::Main || choices.is_empty() {
        return;
    }
    // 探测不中且候选非空 = 候选功能静默失效（典型：声明表移除/改名了工具），
    // 必须留痕——静默失效会让用户以为配置了却不生效是别处的问题。
    if registry.get("subagent").is_some() {
        registry.register(Arc::new(subagent::SubagentTool::with_choices(
            choices.to_vec(),
        )));
    } else {
        log::warn!("子agent 候选清单已配置，但主任务工具集没有 subagent 工具，候选未生效");
    }
    #[cfg(any(desktop, target_os = "android"))]
    if registry.get("local_subagent").is_some() {
        registry.register(Arc::new(
            crate::agent::tools::local_subagent::LocalSubagentTool::with_choices(choices.to_vec()),
        ));
    } else {
        log::warn!("子agent 候选清单已配置，但主任务工具集没有 local_subagent 工具，候选未生效");
    }
}

fn build_definitions(registry: &Arc<ToolRegistry>, mode: &AgentMode) -> Vec<ToolDefinition> {
    match mode {
        AgentMode::Plan | AgentMode::Agent | AgentMode::Auto => registry
            .definitions()
            .into_iter()
            .map(|d| ToolDefinition {
                name: d.name,
                description: d.description,
                parameters: d.parameters,
            })
            .collect(),
    }
}

/// 按会话状态过滤「该下发的工具清单」：`has_readable_history` 为假时去掉
/// [`crate::agent::tools::STATE_GATED_TOOLS`] 里的工具。
///
/// 为什么是过滤而不是在注册表里不注册：注册表在任务启动时全量构建、整任务共用，
/// 而"这个会话有没有读不到的东西"会随压缩**在任务中途翻转**。所以
/// - `spawn` 交给循环的必须是**未过滤**的清单（循环每轮自己再过滤一次，
///   否则第 0 轮就少了那个工具、之后再也加不回来——过滤只能删不能加）；
/// - 循环在**每次发请求前**问一次状态；压缩这一步本身用的仍是压缩前那一刻的
///   清单（摘要要解释的是压缩**之前**那段历史里的工具调用）。
///
/// "只增不减"由判据的单调性保证（见 `ConversationDb::has_readable_history`）。
/// 判据算不出来时调用方按"宁可早给"传 `true`：少给一次工具会让模型失去一个它
/// 需要的能力，比多付一份说明严重得多。
pub(crate) fn apply_state_gate(
    mut defs: Vec<ToolDefinition>,
    has_readable_history: bool,
) -> Vec<ToolDefinition> {
    if has_readable_history {
        return defs;
    }
    defs.retain(|d| !crate::agent::tools::STATE_GATED_TOOLS.contains(&d.name.as_str()));
    defs
}

/// 每个任务独立持有启动时构建的工具。每轮照常查门控，结果不变时复用
/// 清单和估算；开放历史工具后即释放过滤副本。子代理始终能读父会话。
pub(super) struct TaskTools {
    base: ToolSchema,
    filtered: Option<ToolSchema>,
}

impl TaskTools {
    pub(super) fn new(base: Vec<ToolDefinition>) -> Self {
        Self {
            base: ToolSchema::new(base),
            filtered: None,
        }
    }

    pub(super) fn tools_for_round(
        &mut self,
        is_subtask: bool,
        conv_db: &crate::agent::conversation::ConversationDb,
        conversation_id: &str,
    ) -> &ToolSchema {
        let expose = is_subtask
            || conv_db
                .has_readable_history(conversation_id)
                .unwrap_or(true);
        if expose {
            self.filtered = None;
            return &self.base;
        }
        self.filtered.get_or_insert_with(|| {
            ToolSchema::new(apply_state_gate(self.base.definitions().to_vec(), false))
        })
    }
}

/// 把会话级思考强度注入 LLM 配置（纯函数，便于单测）。
///
/// 语义：
/// - `session_effort` 须在模型声明的 `declared` 内才注入；否则**原样返回**
///   config（不注入、不改动已有 extra_body），只记 warn。
/// - 注入方式：把 `reasoning_effort` 键写入 `config.extra_body` 顶层对象
///   （openai.rs 构建请求体时把 extra_body 合并进请求体顶层，等效顶层字段）。
///   若模型已有非对象 extra_body（异常数据）则保留原样返回，不污染。
pub(crate) fn apply_reasoning_effort(
    config: LlmConfig,
    model_label: &str,
    declared: &[String],
    session_effort: &str,
) -> LlmConfig {
    let effort = session_effort.trim();
    if effort.is_empty() {
        return config;
    }
    if !declared.iter().any(|x| x == effort) {
        log::warn!(
            "会话思考强度档位 \"{}\" 不在模型 \"{}\" 声明内（{:?}），已忽略",
            effort,
            model_label,
            declared
        );
        return config;
    }
    let Some(mut extra) = config.extra_body.clone() else {
        let mut obj = serde_json::Map::new();
        obj.insert(
            "reasoning_effort".to_string(),
            serde_json::Value::String(effort.to_string()),
        );
        let mut next = config;
        next.extra_body = Some(serde_json::Value::Object(obj));
        return next;
    };
    match extra.as_object_mut() {
        Some(obj) => {
            obj.insert(
                "reasoning_effort".to_string(),
                serde_json::Value::String(effort.to_string()),
            );
            let mut next = config;
            next.extra_body = Some(extra);
            next
        }
        None => {
            log::warn!(
                "模型 {} 的 extra_body 非 JSON 对象，无法注入 reasoning_effort={}",
                model_label,
                effort
            );
            config
        }
    }
}

/// 给主 agent 的用户消息标上发送时刻（模型在请求里看到的时间标记，见 `LlmMessage::sent_at`）。
///
/// 历史里的用户 / 告知消息已带着各自的落库时刻（`project_llm_history`）；本轮 prompt 的
/// 发送时刻 = `now`。前端的历史快照里通常已带着这条（transient、没有落库时刻），所以
/// 「已在末尾」的分支也要补上；落库时 `save_last_user_msg` 会把这个时刻原样写成
/// `created_at`，下一轮读回来的标记就和这一轮发出去的一致。
///
/// 时间标记只给主 agent 的对话：子 agent 的任务是主 agent 写给它的，不是用户说的话，
/// 带上时间只会让它困惑。
fn apply_sent_at(
    messages: &mut Vec<LlmMessage>,
    prompt: Option<String>,
    audience: crate::agent::tools::ToolAudience,
    now: chrono::DateTime<chrono::Utc>,
) {
    if let Some(prompt) = prompt {
        match messages.last_mut() {
            Some(last) if last.role == LlmRole::User && last.content == prompt => {
                last.sent_at = Some(now);
            }
            _ => {
                let mut msg = LlmMessage::user(prompt);
                msg.sent_at = Some(now);
                messages.push(msg);
            }
        }
    } else if let Some(last) = messages.last_mut() {
        // 入口已校验复用的正文来自未落库的本轮用户消息，图片路径仍在同一条消息上。
        if last.role == LlmRole::User && last.db_id.is_none() && last.sent_at.is_none() {
            last.sent_at = Some(now);
        }
    }
    if !matches!(audience, crate::agent::tools::ToolAudience::Main) {
        for msg in messages.iter_mut() {
            msg.sent_at = None;
        }
    }
}

fn build_agent_messages(
    template_manager: &TemplateManager,
    session_id: &str,
    tools: &[ToolDefinition],
    history: Vec<LlmMessage>,
    prompt: Option<String>,
    agent_system_prompt: &str,
    mode: &AgentMode,
    audience: crate::agent::tools::ToolAudience,
    extra_sections: &[String],
    web_search_noisy: bool,
    memory_section: &str,
) -> Result<Vec<LlmMessage>, AppError> {
    // 提示词段由「已注册工具的声明」推导，不按工具名 hardcode：
    // 声明表里给工具写了 `prompt_section`，它出现在本次注册里就会带上对应段落。
    let mut tool_sections: std::collections::BTreeSet<crate::agent::tools::PromptSection> = tools
        .iter()
        .filter_map(|t| crate::agent::tools::prompt_section_of(&t.name))
        .collect();
    if web_search_noisy {
        tool_sections.insert(crate::agent::tools::PromptSection::WebSearchNoisy);
    }
    // skills 是动态注册的工具（`skill_<id>`），不在声明表里，只能按前缀判断。
    let has_skills = tools.iter().any(|t| {
        t.name
            .starts_with(crate::agent::tools::skill::SKILL_TOOL_PREFIX)
    });
    let system_prompt = build_system_prompt(
        template_manager,
        session_id,
        has_skills,
        &tool_sections,
        agent_system_prompt,
        mode,
        audience,
        extra_sections,
        memory_section,
    )?;
    let mut messages = start_messages(system_prompt, history);
    apply_sent_at(&mut messages, prompt, audience, chrono::Utc::now());
    Ok(messages)
}

/// 历史已经归当前任务所有。只移动消息结构，正文、工具参数和回程票保留原分配。
fn start_messages(system_prompt: String, history: Vec<LlmMessage>) -> Vec<LlmMessage> {
    let mut messages = Vec::with_capacity(history.len() + 2);
    messages.push(LlmMessage::system(system_prompt));
    messages.extend(
        history
            .into_iter()
            .filter(|msg| msg.role != LlmRole::System),
    );
    messages
}

/// 统一的任务收尾：更新终态 + **记录回合收尾状态** + 清理作业结算通道 +
/// 级联清理子资源。
/// （取消表的注销不在这里：由 spawned future 持有的 `Registration` 在 Drop 时
/// 完成，见 `spawn` 里的注释。）
/// 停止路径已置 Cancelled 则保留；自然结束=Completed，其余（LLM 失败 /
/// 达最大轮数 / panic）=Failed。
///
/// 返回本回合的收尾状态（`TurnState`）——它是「这一轮到底怎么停的」的唯一
/// 记录点：写在回合锚点行（agent loop 开头 `begin_turn` 标成 running 的那行）
/// 上，回合折叠据此决定要不要把过程收起来（只有 `Completed` 才收）。
/// 任务记录已被剪掉 / 锚点缺失 / 写库失败都不影响任务终态与界面：返回 None。
fn finalize_task(state: &AppState, task_id: &str, outcome: &mut LoopOutcome) -> Option<TurnState> {
    // 任务记录已被剪枝（只可能发生在本函数之外的清理竞态）时也要走完下面的
    // 通道清理与级联回收 —— 所以这里只把「写库要用的三样东西」取出来，
    // 不用 `?` 提前返回。
    let resolved = {
        let mut tasks = state.agent_tasks.write();
        match tasks.get_mut(task_id) {
            Some(task) => {
                outcome.record(task);
                task.extensions = None;
                // 交回完成本次任务，保留待续派的回合标记。
                let turn = match TurnState::from_status(&task.status) {
                    TurnState::Completed if task.handed_back => TurnState::AwaitingParent,
                    other => other,
                };
                Some((
                    turn,
                    task.conversation_id.clone(),
                    task.turn_anchor_id.clone(),
                ))
            }
            None => None,
        }
    };

    let turn_state = match resolved {
        Some((turn, conversation_id, anchor_id)) => {
            match anchor_id {
                Some(anchor_id) => {
                    ConversationPersister::new(state.conversation_db.clone(), conversation_id)
                        .end_turn(&anchor_id, turn)
                }
                None => log::debug!(
                    "任务 {} 没有回合锚点（未落库 user 消息），跳过收尾状态写入",
                    task_id
                ),
            }
            Some(turn)
        }
        None => None,
    };
    // 只关闭已无任务或作业使用的临时连接。后台作业结束时会再检查一次。
    let mh_state = state.clone();
    let mh_task = task_id.to_string();
    tokio::spawn(async move {
        crate::multi_host::cleanup_task_targets(&mh_state).await;
        // Agent 传输级联取消：任务终态取消其名下仍进行的传输（只取消
        // 传输本身；进行中的传输收到 cancel 后自行清理 .part/sidecar）。
        crate::agent::transfer::cancel_task_transfers(&mh_state, &mh_task).await;
    });
    turn_state
}

fn prune_terminal_tasks(state: &AppState, max_terminal: usize) {
    let mut tasks = state.agent_tasks.write();
    let mut terminal: Vec<(String, chrono::DateTime<chrono::Utc>)> = tasks
        .iter()
        .filter(|(_, task)| task.status.is_terminal())
        .map(|(id, task)| (id.clone(), task.created_at))
        .collect();
    if terminal.len() <= max_terminal {
        return;
    }
    terminal.sort_by_key(|(_, created_at)| *created_at);
    let remove_count = terminal.len() - max_terminal;
    let remove_ids: Vec<String> = terminal
        .into_iter()
        .take(remove_count)
        .map(|(task_id, _)| task_id)
        .collect();
    for task_id in &remove_ids {
        tasks.remove(task_id);
    }
    drop(tasks);
    let mut plans = state.plans.write();
    for task_id in &remove_ids {
        plans.remove(task_id);
    }
    drop(plans);
    // 剪枝只回收已空闲的临时会话。作业可能活得比任务记录更久，不能直接抹掉记账。
    // 传输需先清理再遗忘：收尾与剪枝的两个异步任务先后不定，不能让晚到的清理取空。
    let prune_state = state.clone();
    tokio::spawn(async move {
        crate::multi_host::cleanup_task_targets(&prune_state).await;
        for task_id in &remove_ids {
            crate::agent::transfer::cancel_task_transfers(&prune_state, task_id).await;
            let leftover_transfers = prune_state
                .agent_transfer_by_task
                .forget_owner(task_id)
                .await;
            if !leftover_transfers.is_empty() {
                log::warn!(
                    "任务 {} 记录剪枝时仍残留传输 {:?}，清理未完成",
                    task_id,
                    leftover_transfers
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_a_turn_moves_history_and_reuses_the_complete_prompt() {
        let mut reply = LlmMessage::assistant("答".repeat(256 * 1024));
        reply.provider_output = Some("ticket".repeat(1024));
        let mut user = LlmMessage::user("附件原文".repeat(128 * 1024));
        user.image_paths = Some(vec!["conv/image.webp".into()]);
        let text = reply.content.as_ptr();
        let ticket = reply.provider_output.as_ref().unwrap().as_ptr();
        let prompt = user.content.as_ptr();
        let history = vec![reply, LlmMessage::system("old"), user];
        let mut messages = start_messages("new".into(), history);
        let now = chrono::Utc::now();
        apply_sent_at(
            &mut messages,
            None,
            crate::agent::tools::ToolAudience::Main,
            now,
        );
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].content, "new");
        assert_eq!(messages[1].content.as_ptr(), text);
        assert_eq!(
            messages[1].provider_output.as_ref().unwrap().as_ptr(),
            ticket
        );
        assert_eq!(messages[2].content.as_ptr(), prompt);
        assert_eq!(
            messages[2].image_paths.as_ref().unwrap()[0],
            "conv/image.webp"
        );
        assert_eq!(messages[2].sent_at, Some(now));
    }

    #[test]
    fn apply_sent_at_stamps_prompt_for_main_and_strips_for_subagents() {
        use crate::agent::tools::ToolAudience;
        let now = chrono::Utc::now();
        let earlier = now - chrono::Duration::hours(3);

        // 历史里已带着本轮 prompt（transient）：补上 now，不重复追加。
        let mut old = LlmMessage::user("旧消息");
        old.sent_at = Some(earlier);
        let mut msgs = vec![old.clone(), LlmMessage::user("新问题")];
        apply_sent_at(&mut msgs, Some("新问题".into()), ToolAudience::Main, now);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].sent_at, Some(earlier), "历史消息的时刻不被改动");
        assert_eq!(msgs[1].sent_at, Some(now));

        // 历史里没有本轮 prompt：追加并标上 now。
        let mut msgs = vec![old.clone()];
        apply_sent_at(&mut msgs, Some("新问题".into()), ToolAudience::Main, now);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1].sent_at, Some(now));

        // 没有 prompt（带回答续派）：不凭空造消息。
        let mut msgs = vec![old.clone()];
        apply_sent_at(&mut msgs, None, ToolAudience::Main, now);
        assert_eq!(msgs.len(), 1);

        // 子 agent：一律不带时间。
        for audience in [ToolAudience::Sub, ToolAudience::LocalSub] {
            let mut msgs = vec![old.clone()];
            apply_sent_at(&mut msgs, Some("任务".into()), audience, now);
            assert!(msgs.iter().all(|m| m.sent_at.is_none()));
        }
    }
    use crate::config::settings::ExperimentalSettings;

    fn exp() -> ExperimentalSettings {
        ExperimentalSettings::default()
    }

    fn make_task(id: &str) -> AgentTask {
        AgentTask {
            id: id.to_string(),
            session_id: "s1".to_string(),
            conversation_id: "c1".to_string(),
            prompt: "p".to_string(),
            mode: AgentMode::Agent,
            status: AgentStatus::Planning,
            has_plan: false,
            created_at: chrono::Utc::now(),
            parent_task_id: None,
            model_id: None,
            turn_anchor_id: None,
            parent_history_upto: None,
            failure: None,
            handed_back: false,
            interjection: Default::default(),
            extensions: None,
        }
    }

    /// 墓碑表是进程级的，测试各用唯一 id 互不干扰。
    fn unique_id(tag: &str) -> String {
        format!("test-{tag}-{}", uuid::Uuid::new_v4())
    }

    /// 指定会话 / 状态 / 父任务的测试任务（`make_task` 的完整版）。
    fn task_with(id: &str, session: &str, status: AgentStatus, parent: Option<&str>) -> AgentTask {
        let mut t = make_task(id);
        t.session_id = session.to_string();
        t.status = status;
        t.parent_task_id = parent.map(String::from);
        t
    }

    /// 会话 → 在跑任务：只认**这个会话**上**还没到终态**的任务。
    /// 终态任务（Completed / Failed / Cancelled）不能收停止 —— `transition_to`
    /// 只把 `Cancelled` 当吸收态，对刚完成的任务写 `Cancelled` 是改写状态。
    #[test]
    fn session_lookup_keeps_only_running_tasks_of_that_session() {
        let tasks = HashMap::from([
            (
                "main".to_string(),
                task_with("main", "sess-a", AgentStatus::Executing, None),
            ),
            (
                "approval".to_string(),
                task_with("approval", "sess-a", AgentStatus::WaitingApproval, None),
            ),
            (
                "planning".to_string(),
                task_with("planning", "sess-a", AgentStatus::Planning, None),
            ),
            (
                "done".to_string(),
                task_with("done", "sess-a", AgentStatus::Completed, None),
            ),
            (
                "failed".to_string(),
                task_with("failed", "sess-a", AgentStatus::Failed, None),
            ),
            (
                "cancelled".to_string(),
                task_with("cancelled", "sess-a", AgentStatus::Cancelled, None),
            ),
            (
                "other".to_string(),
                task_with("other", "sess-b", AgentStatus::Executing, None),
            ),
            (
                "local-sub".to_string(),
                task_with("local-sub", "local", AgentStatus::Executing, Some("main")),
            ),
        ]);

        let mut got = running_task_ids_in(&tasks, "sess-a");
        got.sort();
        assert_eq!(got, vec!["approval", "main", "planning"]);

        // 别的会话照旧在跑，本机子 agent 的哨兵会话不会被当成 SSH 会话。
        assert_eq!(running_task_ids_in(&tasks, "sess-b"), vec!["other"]);
        assert!(running_task_ids_in(&tasks, "nobody").is_empty());
    }

    /// 不传 host 的子 agent 继承父会话 —— 同一个会话上可能挂着同一棵树里的
    /// 多个任务，逐个调 `stop_task_cascade` 必须都是幂等的（这里只锁筛选取全，
    /// 幂等性由 `transition_to` 的吸收态保证）。
    #[test]
    fn session_lookup_covers_sub_agents_inheriting_the_parent_session() {
        let tasks = HashMap::from([
            (
                "main".to_string(),
                task_with("main", "sess-a", AgentStatus::Executing, None),
            ),
            (
                "sub".to_string(),
                task_with("sub", "sess-a", AgentStatus::Executing, Some("main")),
            ),
        ]);
        let mut got = running_task_ids_in(&tasks, "sess-a");
        got.sort();
        assert_eq!(got, vec!["main", "sub"]);
    }

    #[test]
    fn collect_descendant_tasks_includes_self_and_direct_subtasks() {
        let tasks = HashMap::from([
            (
                "main".to_string(),
                task_with("main", "s1", AgentStatus::Executing, None),
            ),
            (
                "sub1".to_string(),
                task_with("sub1", "s1", AgentStatus::Executing, Some("main")),
            ),
            (
                "sub2".to_string(),
                task_with("sub2", "s1", AgentStatus::Executing, Some("main")),
            ),
            (
                "other".to_string(),
                task_with("other", "s1", AgentStatus::Executing, None),
            ),
        ]);
        let got = collect_descendant_tasks(&tasks, "main");
        assert_eq!(got.len(), 3);
        assert!(got.contains(&"main".to_string()));
        assert!(got.contains(&"sub1".to_string()));
        assert!(got.contains(&"sub2".to_string()));
        assert!(!got.contains(&"other".to_string()));
    }

    #[test]
    fn collect_descendant_tasks_bfs_covers_nested_layers() {
        // 防御性 BFS：即使未来出现多层嵌套（当前嵌套被工具集与工具内检查双重拦截），
        // 级联取消也能一次覆盖全部后代。
        let tasks = HashMap::from([
            (
                "main".to_string(),
                task_with("main", "s1", AgentStatus::Executing, None),
            ),
            (
                "sub1".to_string(),
                task_with("sub1", "s1", AgentStatus::Executing, Some("main")),
            ),
            (
                "sub2".to_string(),
                task_with("sub2", "s1", AgentStatus::Executing, Some("sub1")),
            ),
            (
                "sub3".to_string(),
                task_with("sub3", "s1", AgentStatus::Executing, Some("sub2")),
            ),
        ]);
        let got = collect_descendant_tasks(&tasks, "main");
        assert_eq!(got.len(), 4);
        assert!(got.contains(&"sub3".to_string()));
    }

    /// 停止永远从树的根开始：用户可能从任何一层点停止（子 agent 的审批弹窗里就有
    /// 「拒绝并停止任务」），只停下层会让父任务拿到「已取消」后继续这一轮。
    #[test]
    fn root_task_id_walks_up_and_stops_at_unknown_or_cyclic_parents() {
        let tasks = HashMap::from([
            (
                "main".to_string(),
                task_with("main", "s1", AgentStatus::Executing, None),
            ),
            (
                "sub".to_string(),
                task_with("sub", "s1", AgentStatus::Executing, Some("main")),
            ),
            (
                "nested".to_string(),
                task_with("nested", "s1", AgentStatus::Executing, Some("sub")),
            ),
            // 父记录不在表里（被剪枝 / 测试夹具）：停在自身，不往不存在的层猜。
            (
                "orphan".to_string(),
                task_with("orphan", "s1", AgentStatus::Executing, Some("gone")),
            ),
            // 环：不能无限往上走。
            (
                "a".to_string(),
                task_with("a", "s1", AgentStatus::Executing, Some("b")),
            ),
            (
                "b".to_string(),
                task_with("b", "s1", AgentStatus::Executing, Some("a")),
            ),
        ]);

        assert_eq!(root_task_id(&tasks, "nested"), "main", "多层要一路走到顶");
        assert_eq!(root_task_id(&tasks, "sub"), "main");
        assert_eq!(root_task_id(&tasks, "main"), "main");
        assert_eq!(root_task_id(&tasks, "orphan"), "orphan");
        assert_eq!(root_task_id(&tasks, "ghost"), "ghost");
        let cyclic = root_task_id(&tasks, "a");
        assert!(
            cyclic == "a" || cyclic == "b",
            "环上停在某个已访问节点，实际 {cyclic}"
        );
    }

    #[test]
    fn collect_descendant_tasks_missing_task_returns_only_self() {
        let tasks = HashMap::from([(
            "other".to_string(),
            task_with("other", "s1", AgentStatus::Executing, None),
        )]);
        let got = collect_descendant_tasks(&tasks, "ghost");
        assert_eq!(got, vec!["ghost".to_string()]);
    }

    #[test]
    fn collect_descendant_tasks_child_of_other_task_not_collected() {
        let tasks = HashMap::from([
            (
                "main".to_string(),
                task_with("main", "s1", AgentStatus::Executing, None),
            ),
            (
                "sub".to_string(),
                task_with("sub", "s1", AgentStatus::Executing, Some("main")),
            ),
        ]);
        let got = collect_descendant_tasks(&tasks, "sub");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0], "sub");
    }

    #[test]
    fn stop_wins_against_late_completion_without_changing_a_finished_handoff() {
        let mut task = make_task("late");
        task.transition_to(AgentStatus::Cancelled);
        let mut late = LoopOutcome::HandedBack {
            tool_call_id: "hb".into(),
            report: "待主任务答复".into(),
        };
        late.record(&mut task);
        assert!(matches!(late, LoopOutcome::Cancelled));
        assert!(!task.handed_back);
        assert!(task.failure.is_none());

        let mut finished = make_task("finished");
        LoopOutcome::HandedBack {
            tool_call_id: "hb".into(),
            report: "等续派".into(),
        }
        .record(&mut finished);
        let tasks = std::sync::Arc::new(PlRwLock::new(HashMap::from([(
            "finished".into(),
            finished,
        )])));
        apply_pending_cancel(&tasks, &Default::default(), "finished");
        let tasks = tasks.read();
        assert!(tasks["finished"].handed_back);
        assert_eq!(tasks["finished"].status, AgentStatus::Completed);
    }

    /// 「组装期间收到的停止」不能丢：记下之后必须能被 `spawn` 侧取走，且取走是
    /// **一次性**的（同一个 id 被重复认领会把后来的任务莫名其妙地取消掉）。
    #[test]
    fn pending_cancel_is_recorded_and_claimed_once() {
        let id = unique_id("tomb");
        assert!(!take_pending_cancel(&id), "没请求过就不该命中");
        record_pending_cancel(&id);
        assert!(take_pending_cancel(&id), "组装期间收到的停止必须能被认领");
        assert!(!take_pending_cancel(&id), "认领是一次性的");
    }

    #[test]
    fn pending_cancel_dedupes_same_task_and_isolates_others() {
        let (a, b) = (unique_id("a"), unique_id("b"));
        record_pending_cancel(&a);
        record_pending_cancel(&a); // 重复请求只是重复置位
        record_pending_cancel(&b);
        assert!(take_pending_cancel(&b));
        assert!(take_pending_cancel(&a), "重复请求不应把墓碑自己顶掉");
        assert!(!take_pending_cancel(&b), "不同 task 的请求互不干扰");
    }

    /// 过期墓碑（对应的启动再也没来）必须被清理，否则 task_id 一旦被复用，
    /// 新任务会带着一枚旧墓碑起来，开场即被取消。
    #[test]
    fn expired_pending_cancel_is_dropped() {
        let id = unique_id("expired");
        // `Instant` 的起点是开机时刻（Windows 上尤其如此）：刚启动的机器（例如 CI 的
        // 全新 runner）上 `Instant::now() - TTL` 会直接溢出 panic，所以只能 `checked_sub`。
        // 减不动就说明此刻没法伪造出「已过期」的时间点，跳过并明说，不假装通过。
        let Some(expired_at) =
            Instant::now().checked_sub(PENDING_CANCEL_TTL + std::time::Duration::from_secs(1))
        else {
            eprintln!("skip: 本机 Instant 起点距今不足一个墓碑 TTL（刚开机），造不出过期时间点");
            return;
        };
        {
            let mut table = pending_cancels().lock().unwrap_or_else(|e| e.into_inner());
            table.push_back((id.clone(), expired_at));
        }
        assert!(!take_pending_cancel(&id), "过期墓碑不该再被认领");
        assert!(
            !pending_cancels()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|(i, _)| i == &id),
            "清理应把过期条目摘掉（不能无限堆积）"
        );
    }

    /// 认领时该做两件事：把任务收成 `Cancelled`（最终显示「已停止」而不是
    /// 完成/失败），并把取消信号发给**在册**的那条通道（agent loop 只在信号上
    /// 中断进行中的 LLM 调用）。少做任何一件，用户点下的停止都会退化成
    /// 「任务照常在后台跑完」。
    #[test]
    fn applying_pending_cancel_marks_cancelled_and_signals() {
        let id = unique_id("apply");
        let tasks =
            std::sync::Arc::new(PlRwLock::new(HashMap::from([(id.clone(), make_task(&id))])));
        let cancel = crate::cancel::CancellationRegistry::new();
        // spawn 在认领之前已经注册：接收端必须拿得到这次信号
        let registration = cancel.register(&id);
        let rx = registration.receiver();
        assert!(!*rx.borrow(), "认领之前不该有取消信号");

        apply_pending_cancel(&tasks, &cancel, &id);
        assert!(
            tasks.read().get(&id).unwrap().status.is_cancelled(),
            "任务必须收成 Cancelled（收尾据此把回合标成 cancelled、不再走 Completed）"
        );
        assert!(*rx.borrow(), "取消信号必须发给在册通道");
    }

    /// 任务记录已被剪掉（只可能发生在清理竞态里）时不炸：没有状态可写，
    /// 但已有注册的取消信号仍要发出去。
    #[test]
    fn applying_pending_cancel_tolerates_missing_task_record() {
        let id = unique_id("ghost");
        let tasks = std::sync::Arc::new(PlRwLock::new(HashMap::new()));
        let cancel = crate::cancel::CancellationRegistry::new();
        let registration = cancel.register(&id);
        let rx = registration.receiver();

        apply_pending_cancel(&tasks, &cancel, &id);
        assert!(tasks.read().get(&id).is_none());
        assert!(*rx.borrow(), "记录没了也要把取消信号发出去");
    }

    /// 状态门控只做一件事：判据为假时摘掉 [`STATE_GATED_TOOLS`] 里的工具，别的
    /// 一个都不动；判据为真时原样返回（这是"只增不减"能成立的一半）。
    #[test]
    fn state_gate_removes_only_gated_tools() {
        let def = |name: &str| ToolDefinition {
            name: name.to_string(),
            description: "d".to_string(),
            parameters: serde_json::json!({ "type": "object" }),
        };
        let all = vec![def("bash"), def("read_history"), def("read_file")];

        let gated: Vec<String> = apply_state_gate(all.clone(), false)
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(gated, vec!["bash", "read_file"], "只该摘掉被门控的那一个");

        let open = apply_state_gate(all.clone(), true);
        assert_eq!(open.len(), all.len(), "判据为真时不该动清单");
    }

    /// 循环每轮实际调用的那一步的组合行为：新会话不给、压缩过或派发过子对话才给、
    /// 子代理恒给。这三件事只有放在同一个函数里才能这样一次测完。
    #[test]
    fn tools_for_round_gates_read_history_by_conversation_state() {
        use crate::agent::conversation::ConversationDb;
        use crate::agent::conversation_persister::COMPACTION_CARD_PREFIX;

        let def = |name: &str| ToolDefinition {
            name: name.to_string(),
            description: "d".to_string(),
            parameters: serde_json::json!({ "type": "object" }),
        };
        let mut task = TaskTools::new(vec![def("bash"), def("read_history")]);
        let names = |v: &ToolSchema| -> Vec<String> {
            v.definitions().iter().map(|d| d.name.clone()).collect()
        };

        let db = ConversationDb::in_memory().expect("db");
        let fresh = db.create_conversation("conn_1", "fresh").expect("fresh");

        // 全新会话：没有任何读不到的东西 ⇒ 不给（这正是要治的那种会话）
        assert_eq!(
            names(task.tools_for_round(false, &db, &fresh.id)),
            vec!["bash"]
        );

        let filtered = task.tools_for_round(false, &db, &fresh.id);
        let tokens = filtered.tokens();
        let ptr = filtered.definitions().as_ptr();
        let next = task.tools_for_round(false, &db, &fresh.id);
        assert_eq!(next.definitions().as_ptr(), ptr);
        assert_eq!(next.tokens(), tokens);

        // 子代理恒给：它读主 agent 派发时刻的上下文，与父会话压不压缩无关
        assert_eq!(
            names(task.tools_for_round(true, &db, &fresh.id)),
            vec!["bash", "read_history"]
        );

        // 派发过子对话 ⇒ 给（主 agent 要能核对子代理的过程）
        let child = db
            .create_sub_conversation("conn_1", "查磁盘", &fresh.id)
            .expect("child");
        assert_eq!(
            names(task.tools_for_round(false, &db, &fresh.id)),
            vec!["bash", "read_history"]
        );
        assert!(task.tools_for_round(false, &db, &fresh.id).tokens() > tokens);
        db.delete_conversation(&child.id).expect("delete child");
        let after_delete = task.tools_for_round(false, &db, &fresh.id);
        assert_eq!(names(after_delete), vec!["bash"]);
        assert_eq!(after_delete.tokens(), tokens);

        // 删子会话后已缓存「无历史」，只有真实压缩提交才会把判据重新置真。
        let tail = db
            .save_message(
                &fresh.id,
                "user",
                "查磁盘",
                "2026-01-02T00:00:00Z",
                None,
                None,
            )
            .expect("history");
        db.commit_compaction(
            &fresh.id,
            &[],
            &format!("{COMPACTION_CARD_PREFIX}已整理 1 条历史消息（约 10 tokens）\n\n检查磁盘"),
            &tail.created_at.to_rfc3339(),
            &tail.timestamp,
        )
        .expect("card");
        assert_eq!(
            names(task.tools_for_round(false, &db, &fresh.id)),
            vec!["bash", "read_history"]
        );
    }

    #[test]
    fn plan_main_agent_gets_task_tool() {
        let registry = build_plan_registry(&AgentRole::Main, &[], &exp());
        assert!(
            registry.get("subagent").is_some(),
            "顶层 Plan agent 应注册 subagent 子agent 工具"
        );
    }

    #[test]
    fn plan_sub_agent_does_not_get_task_tool() {
        let registry = build_plan_registry(
            &AgentRole::Sub {
                parent_task_id: "parent-1".to_string(),
            },
            &[],
            &exp(),
        );
        assert!(
            registry.get("subagent").is_none(),
            "子agent（Plan 只读）不应注册 subagent 工具，保证子agent 不派发子agent"
        );
    }

    /// 角色 → 工具层可见性角色的映射（新增角色必须显式回答「面向谁」）。
    #[test]
    fn audience_maps_every_role() {
        use crate::agent::tools::ToolAudience;
        assert_eq!(audience_of(&AgentRole::Main), ToolAudience::Main);
        assert_eq!(
            audience_of(&AgentRole::Sub {
                parent_task_id: "p".into()
            }),
            ToolAudience::Sub
        );
        assert_eq!(
            audience_of(&AgentRole::LocalSub {
                parent_task_id: "p".into()
            }),
            ToolAudience::LocalSub
        );
    }

    /// 子 agent 语义（看护站：完成通知 / MCP / 多机一律按「子」处理）。
    #[test]
    fn local_sub_is_a_subtask_with_a_parent() {
        let role = AgentRole::LocalSub {
            parent_task_id: "parent-1".to_string(),
        };
        assert!(role.is_subtask(), "本机子 agent 同样是子 agent");
        assert_eq!(role.parent_task_id(), Some("parent-1"));
        assert!(role.is_local_side(), "本机子 agent 的 ctx 指向这台电脑");
        assert!(!AgentRole::Main.is_local_side());
        assert!(!AgentRole::Sub {
            parent_task_id: "p".into()
        }
        .is_local_side());
    }

    #[test]
    fn view_image_only_for_remote_visual_models_in_every_mode() {
        for role in [
            AgentRole::Main,
            AgentRole::Sub {
                parent_task_id: "p".into(),
            },
            AgentRole::LocalSub {
                parent_task_id: "p".into(),
            },
        ] {
            for mode in [AgentMode::Plan, AgentMode::Agent, AgentMode::Auto] {
                let mut registry = build_role_registry(&role, &mode, &[], &exp(), &[]);
                registry.apply_vision(true);
                assert_eq!(registry.get("view_image").is_some(), !role.is_local_side());
                registry.apply_vision(false);
                assert!(registry.get("view_image").is_none());
                assert_eq!(registry.get("read_file").is_some(), !role.is_local_side());
            }
        }
    }

    /// 本机子 agent 的 registry 收窄（Plan 与 Execute 两条模式都要收）：
    /// 远端语义工具与一切编排工具都不许出现；本机族、作业出口、回读历史、
    /// 提问必须留下。
    ///
    /// 这里验证桌面默认工具集，Android 还要根据任务绑定的 Linux 环境裁剪。
    #[cfg(desktop)]
    #[test]
    fn local_sub_registry_is_narrowed_to_local_semantics() {
        let parent = AgentRole::LocalSub {
            parent_task_id: "parent-1".to_string(),
        };
        let mut narrowed = vec![];
        for mode in [AgentMode::Plan, AgentMode::Agent, AgentMode::Auto] {
            narrowed.push(build_role_registry(&parent, &mode, &[], &exp(), &[]));
        }
        for registry in &narrowed {
            for absent in [
                // 远端命令 / 文件 / 系统信息
                "bash",
                "read_file",
                "write_file",
                "edit_file",
                "list_directory",
                "search_files",
                "system_info",
                "connection_info",
                // 本机 ↔ 远端搬运
                "upload_file",
                "download_file",
                // 编排（含本机派发入口自己：禁止嵌套）
                "subagent",
                "local_subagent",
                "create_plan",
                "update_plan_item",
                "edit_plan",
            ] {
                assert!(
                    registry.get(absent).is_none(),
                    "本机子 agent 不该拿到 {}",
                    absent
                );
            }
            for present in [
                // 本机能力本体（Plan 模式下写 / 编辑本来就不在，逐模式另测）
                "local_bash",
                "local_read_file",
                "local_list_directory",
                // 作业出口：读的就是 ctx.command_exec（本机 ctx 上即本机管理器），
                // `local_bash` 后台作业的唯一出口
                "job_output",
                "job_kill",
                "job_list",
                // 回读父会话派发它时的上下文 / 把情况交回主 agent
                "read_history",
                "hand_back",
            ] {
                assert!(
                    registry.get(present).is_some(),
                    "本机子 agent 应保留 {}",
                    present
                );
            }
        }
        // 写 / 编辑：只在 Execute 侧出现（声明为 EXECUTE），与远端口径一致。
        let exec = build_role_registry(&parent, &AgentMode::Agent, &[], &exp(), &[]);
        for name in ["local_write_file", "local_edit_file"] {
            assert!(exec.get(name).is_some(), "读写本机子 agent 应含 {}", name);
        }
        let plan = build_role_registry(&parent, &AgentMode::Plan, &[], &exp(), &[]);
        for name in ["local_write_file", "local_edit_file"] {
            assert!(plan.get(name).is_none(), "只读本机子 agent 不该有 {}", name);
        }
    }

    /// 收窄**只**发生在本机角色上：远端主 / 子 agent 的工具集一个都不能少
    /// （这条防的是「收窄顺手写成了对所有角色生效」）。
    #[test]
    fn narrowing_does_not_touch_remote_roles() {
        for (role, mode) in [
            (AgentRole::Main, AgentMode::Agent),
            (
                AgentRole::Sub {
                    parent_task_id: "p".into(),
                },
                AgentMode::Agent,
            ),
            (AgentRole::Main, AgentMode::Plan),
        ] {
            let registry = build_role_registry(&role, &mode, &[], &exp(), &[]);
            for name in ["bash", "read_file"] {
                assert!(
                    registry.get(name).is_some(),
                    "{:?}/{:?} 应保留 {}",
                    role,
                    mode,
                    name
                );
            }
        }
    }

    /// 子agent 候选模型注入边界：仅 Main 注入（Plan/Agent 模式都算），子任务
    /// 角色与空候选都不注入（后者 = 工具定义与未配置前一致）。
    #[test]
    fn subagent_model_choices_inject_only_for_main() {
        let choices = vec![SubagentModelCandidate {
            model_id: "m1".into(),
            label: "小杯".into(),
            description: "小模型".into(),
            reasoning_efforts: Vec::new(),
        }];

        for mode in [AgentMode::Plan, AgentMode::Agent] {
            let main = build_role_registry(&AgentRole::Main, &mode, &[], &exp(), &choices);
            let def = main
                .get("subagent")
                .expect("主任务应有 subagent")
                .definition();
            assert_eq!(
                def.parameters["properties"]["model"]["enum"][0], "小杯",
                "{mode:?} 模式的主任务都要拿到候选"
            );
            assert!(def.description.contains("MODEL SELECTION"));
        }
        // 桌面默认提供本机子 agent 派发入口，也要注入候选模型。
        #[cfg(desktop)]
        {
            let main =
                build_role_registry(&AgentRole::Main, &AgentMode::Agent, &[], &exp(), &choices);
            let local_def = main
                .get("local_subagent")
                .expect("主任务应有 local_subagent")
                .definition();
            assert_eq!(
                local_def.parameters["properties"]["model"]["enum"][0],
                "小杯"
            );
        }

        // 子任务（远端与本机）：工具集本来就没有派发入口，注入必须不发生。
        for role in [
            AgentRole::Sub {
                parent_task_id: "p".into(),
            },
            AgentRole::LocalSub {
                parent_task_id: "p".into(),
            },
        ] {
            let registry = build_role_registry(&role, &AgentMode::Agent, &[], &exp(), &choices);
            assert!(
                registry.get("subagent").is_none(),
                "{role:?} 不该有 subagent"
            );
            assert!(registry.get("local_subagent").is_none());
        }

        // 空候选：不注入，定义与未配置前一致。
        let plain = build_role_registry(&AgentRole::Main, &AgentMode::Agent, &[], &exp(), &[]);
        assert!(
            plain.get("subagent").unwrap().definition().parameters["properties"]
                .get("model")
                .is_none()
        );
    }

    #[test]
    fn plan_registry_keeps_read_only_tools() {
        let registry = build_plan_registry(&AgentRole::Main, &[], &exp());
        assert!(registry.get("read_file").is_some());
        assert!(registry.get("search_files").is_some());
        assert!(registry.get("bash").is_some());
        // Plan 模式仍不含写/改工具
        assert!(registry.get("write_file").is_none());
        assert!(registry.get("edit_file").is_none());
    }

    /// 读写执行子 agent（Agent/Auto + Sub）拿不到任何编排工具。
    ///
    /// 这条规则现在由工具声明表的 `ToolRoles::MainOnly` 表达（见
    /// `tools/mod.rs` 的 `BUILTIN_TOOLS_COMMON`），不再「先注册全套、再按名字删」，
    /// 所以这里直接断言「以 Sub 身份构建出来的 registry」。
    #[test]
    fn sub_agent_registry_lacks_orchestration_tools() {
        use crate::agent::tools::{ToolAudience, ToolRegistry};
        let registry = ToolRegistry::build_mut_for_mode(ToolAudience::Sub, &[], &exp());
        for name in ["subagent", "create_plan", "update_plan_item", "edit_plan"] {
            assert!(registry.get(name).is_none(), "读写子agent 不应有 {}", name);
        }
        // 读写核心工具保留
        for name in ["bash", "write_file", "edit_file", "read_file"] {
            assert!(registry.get(name).is_some(), "读写子agent 应保留 {}", name);
        }
        // 桌面的本机文件系统工具同样保留。
        #[cfg(desktop)]
        for name in ["upload_file", "download_file"] {
            assert!(registry.get(name).is_some(), "读写子agent 应保留 {}", name);
        }
    }

    #[test]
    fn main_agent_registry_keeps_orchestration_tools() {
        use crate::agent::tools::{ToolAudience, ToolRegistry};
        let r = ToolRegistry::build_mut_for_mode(ToolAudience::Main, &[], &exp());
        for name in ["subagent", "create_plan", "bash", "write_file"] {
            assert!(r.get(name).is_some(), "主任务应保留 {}", name);
        }
    }

    fn base_cfg() -> LlmConfig {
        let mut c = LlmConfig::default();
        c.extra_body = None;
        c
    }

    fn declared(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn apply_effort_injects_top_level_when_declared() {
        let cfg =
            apply_reasoning_effort(base_cfg(), "ds", &declared(&["low", "high", "max"]), "high");
        let extra = cfg.extra_body.expect("extra_body set");
        assert_eq!(
            extra.get("reasoning_effort").and_then(|v| v.as_str()),
            Some("high")
        );
    }

    #[test]
    fn apply_effort_merges_into_existing_extra_body() {
        let mut c = base_cfg();
        c.extra_body = Some(serde_json::json!({ "thinking": { "type": "enabled" } }));
        let cfg = apply_reasoning_effort(c, "ds", &declared(&["low", "high"]), "low");
        let extra = cfg.extra_body.expect("extra_body set");
        assert_eq!(
            extra.get("reasoning_effort").and_then(|v| v.as_str()),
            Some("low")
        );
        // 既有 thinking 键保留
        assert_eq!(
            extra
                .get("thinking")
                .and_then(|v| v.get("type"))
                .and_then(|v| v.as_str()),
            Some("enabled")
        );
    }

    #[test]
    fn apply_effort_ignores_undeclared_or_empty() {
        // 未声明档位：原样返回（不注入、不 panic）
        let cfg = apply_reasoning_effort(base_cfg(), "gpt", &declared(&[]), "high");
        assert!(cfg.extra_body.is_none());
        // 声明内不包含该档位
        let cfg = apply_reasoning_effort(base_cfg(), "ds", &declared(&["low"]), "max");
        assert!(cfg.extra_body.is_none());
        // 空档位
        let cfg = apply_reasoning_effort(base_cfg(), "ds", &declared(&["low"]), "  ");
        assert!(cfg.extra_body.is_none());
    }

    #[test]
    fn apply_effort_keeps_non_object_extra_body_untouched() {
        let mut c = base_cfg();
        c.extra_body = Some(serde_json::json!([1, 2, 3]));
        let cfg = apply_reasoning_effort(c, "odd", &declared(&["low"]), "low");
        // 异常数据不注入也不破坏
        assert_eq!(cfg.extra_body, Some(serde_json::json!([1, 2, 3])));
    }

    /// 生产作业结算钩子 + 任务收尾 + 历史剪枝，只替换命令传输，不碰真实 SSH。
    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn multi_host_targets_outlive_their_last_user_but_not_their_last_job() {
        use crate::command_exec::executor::{ExecOutcome, ExecTransport};
        use crate::command_exec::{
            CancelReason, CommandExecutionManager, CommandSource, CommandTicket,
        };
        use std::sync::Arc;
        use tokio::sync::{watch, Notify};

        struct Jobs(Notify);
        #[async_trait::async_trait]
        impl ExecTransport for Jobs {
            async fn exec(
                &self,
                ticket: &CommandTicket,
                _app: Option<&tauri::AppHandle>,
                _cancel: Option<&watch::Receiver<CancelReason>>,
            ) -> Result<ExecOutcome, AppError> {
                if ticket.session_id == "busy" {
                    self.0.notified().await;
                }
                Ok(ExecOutcome::Completed {
                    output: String::new(),
                    exit: Default::default(),
                })
            }
        }

        async fn wait_count(state: &AppState, task: &str, count: usize) {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while state.multi_host_targets.registered_count(task).await != count {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("应由生产回收钩子推进，不依赖定时重扫");
        }

        let dir = tempfile::tempdir().unwrap();
        let mut state = crate::agent::agent_loop::isolated_test_state(dir.path());
        let jobs = Arc::new(Jobs(Notify::new()));
        state.command_exec =
            CommandExecutionManager::with_transport_at(jobs.clone(), dir.path().join("held-jobs"));
        crate::multi_host::install_task_drain_hook(&state);
        let targets = &state.multi_host_targets;
        state
            .agent_tasks
            .write()
            .insert("main".into(), make_task("main"));
        assert!(targets.register("main", "idle").await);
        // 已剪枝的另一条记录作为探针，等它被回收即可确定钩子已经跑过。
        assert!(targets.register("old", "orphan").await);
        let ticket = |session: &str, task: &str| {
            CommandTicket::new(session, "test", CommandSource::Agent).cancellable(task, "取消")
        };
        state
            .command_exec
            .submit_background(None, ticket("idle", "main"), None)
            .await
            .unwrap();
        wait_count(&state, "old", 0).await;
        assert_eq!(
            targets.registered_count("main").await,
            1,
            "作业先完，任务仍能用原会话"
        );
        assert!(
            targets.register("main", "busy").await,
            "任务还能继续拉起新会话"
        );

        // 父任务拉起的会话上有子任务留下的后台作业。即使历史被立即剪掉也必须保留。
        state
            .command_exec
            .submit_background(None, ticket("busy", "sub"), None)
            .await
            .unwrap();
        finalize_task(&state, "main", &mut LoopOutcome::Completed("done".into()));
        prune_terminal_tasks(&state, 0);
        assert!(!state.agent_tasks.read().contains_key("main"));
        wait_count(&state, "main", 1).await;
        crate::multi_host::cleanup_task_targets(&state).await;
        assert_eq!(
            targets.registered_count("main").await,
            1,
            "重复回收不能断开在用会话"
        );
        jobs.0.notify_one();
        wait_count(&state, "main", 0).await;
    }
}
