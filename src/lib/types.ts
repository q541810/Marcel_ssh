import type { ComponentType, ReactNode } from 'react';
import type { SubagentCard, SubagentThread } from './subagentThread';

// View Registry types

export type MountPoint = 'sidebar' | 'center' | 'agent';
export type NavGroup = 'top' | 'bottom';

export interface ViewProvider {
  id: string;
  mount: MountPoint;
  title: string;
  icon: ReactNode;
  navGroup?: NavGroup;
  order: number;
  exclusive?: boolean;
  component: () => Promise<{ default: ComponentType }>;
}

// Connection types

/** 远端平台。由首次成功连接自动探测。 */
export type RemotePlatform = 'windows' | 'linux' | 'macos' | 'unix';

export interface JumpConfig {
  host: string;
  port: number;
  username: string;
  authMethod: AuthMethod;
}

export interface ConnectionConfig {
  host: string;
  port: number;
  username: string;
  authMethod: AuthMethod;
  /** Saved connection ID, used by Agent tools for password lookup (sudo auto-fill). */
  connectionId?: string;
  /**
   * User has explicitly opted to trust a new (mismatching) host key. Only set
   * after the user confirms the HostKeyMismatch modal. Drives the backend to
   * `KnownHostsStore::replace` instead of rejecting the handshake.
   */
  trustNewHostKey?: boolean;
  /** Optional ProxyJump hop. */
  jump?: JumpConfig;
}

export type AuthMethod =
  | { type: 'Password'; password: string }
  | {
      type: 'PrivateKey';
      /** 密钥库里的私钥 id（导入进来的私钥）。与 keyPath 二选一，优先它。 */
      keyId?: string;
      /** 私钥文件路径（老数据 / 直接指向本地活文件），支持开头的 ~ */
      keyPath?: string;
      passphrase?: string;
    };

/** Jump auth mode stored on SavedConnection (not runtime credentials). */
export type JumpAuthMethod = 'withTarget' | 'Password' | 'PrivateKey';

export interface SavedConnection {
  id: string;
  name: string;
  host: string;
  port: number;
  username: string;
  authMethod: string;
  keyPath?: string;
  /** 密钥库里那把私钥的 id；缺失（老数据）时按 keyPath 走 */
  keyId?: string;
  group?: string;
  lastConnected?: string;
  /** ProxyJump — missing on old data means disabled. */
  useJump?: boolean;
  jumpHost?: string;
  jumpPort?: number;
  jumpUsername?: string;
  jumpAuthMethod?: JumpAuthMethod;
  jumpKeyPath?: string;
  /** 跳板机私钥的密钥库 id，语义同 keyId */
  jumpKeyId?: string;
  /** 首次成功连接后自动探测到的远端平台；旧数据没有这个字段。 */
  remotePlatform?: RemotePlatform;
  /** 端口转发里被备注 / 置顶过的目标（跟连接一起同步）；没有记录 = 不记住。 */
  portForwards?: PortForwardNote[];
}

/**
 * 端口转发的一条「记住」记录：按目标地址挂在这台已保存的服务器上。
 * 备注 / 置顶跨会话、跨设备都在；转发本身仍然只活在会话内。
 */
export interface PortForwardNote {
  /** `<host>|<port>`，同步按 id 归并时使用，界面不必依赖它的格式。 */
  id: string;
  host: string;
  port: number;
  note: string;
  pinned: boolean;
}

/**
 * 已导入到密钥库的一把私钥的元数据。
 *
 * 只有能给人看的东西：**没有私钥内容、没有密码**。私钥正文全程留在 Rust 侧，
 * 连接时由后端自行取用（见 `ssh::key_store`）。
 */
export interface StoredKeyMeta {
  id: string;
  name: string;
  /** 例如 `ssh-ed25519` / `ssh-rsa` */
  algorithm: string;
  /** 例如 `SHA256:AbC…`，导入后展示给用户核对"是不是这把钥匙" */
  fingerprint: string;
  /** 私钥自身是否带密码——连接前据此决定要不要问密码，不再靠"连一次试试" */
  encrypted: boolean;
  /** 导入来源（来自真实文件路径时才有） */
  originPath?: string;
  createdAt: string;
}

/**
 * 导入来源的现状：原文件还在不在、还是不是同一把钥匙。
 *
 * 存在的理由：用户重新生成密钥后，库里那份仍是旧的，连接会以"服务器拒绝"收场，
 * 而他明明刚把新公钥加到服务器上——这条提示让那种困惑有处可查。
 */
export interface KeyOriginStatus {
  originPath: string;
  /** 原文件已经不在（不影响使用，库里这份是独立的） */
  missing: boolean;
  /** 原文件还在、但已经是另一把钥匙了 */
  changed: boolean;
}

// Session types

/** 仅包含已连接的 SSH 目标及当时匹配的保存名称，不含认证或跳板信息。 */
export type SshTarget = Pick<ConnectionConfig, 'username' | 'host' | 'port'> & { name?: string };

export interface Session {
  id: string;
  /** 同一标签可复用 id 重连；每次真正连上线都会分配新的本地代次。 */
  connectionEpoch?: number;
  /** Stable during the transition from a pending connection to its real id. */
  openingId?: string;
  /** Only assigned by the signed local transport. Never inferred from a saved host. */
  linuxId?: string;
  /** 保存项可以随时被编辑，终端只在连接或重连成功时更新目标。 */
  sshTarget?: SshTarget;
  connectionId: string;
  status: SessionStatus;
  createdAt: string;
  errorMessage?: string;
  /** The saved connection config ID (persistent across restarts) */
  configId?: string;
  /** 当前会话探测到的远端平台（连接成功后异步补齐）。 */
  remotePlatform?: RemotePlatform;
}

export type SessionStatus = 'connecting' | 'connected' | 'disconnected' | 'error';

/**
 * Data carried by an AppError whose `kind === "HostKeyMismatch"` (see error.rs
 * Serialize impl). Frontend branches on this to show the trust-new-key modal
 * instead of a plain error string.
 */
export interface HostKeyMismatchData {
  host: string;
  port: number;
  storedAlgorithm: string;
  storedFingerprint: string;
  presentedAlgorithm: string;
  presentedFingerprint: string;
}

// Quick command types

export type QuickCommandScope = 'global' | 'session';

export interface QuickCommand {
  id: string;
  scope: QuickCommandScope;
  sessionKey?: string | null;
  name: string;
  commands: string[];
  intervalMs: number;
  /** 点击后仅插入内容（最后一行不回车），不自动执行，便于手动改参数 */
  insertOnly: boolean;
  createdAt: string;
  updatedAt: string;
}

export interface QuickCommandInput {
  scope: QuickCommandScope;
  sessionKey?: string | null;
  name: string;
  commands: string[];
  intervalMs: number;
  insertOnly: boolean;
}

export interface QuickCommandPatch {
  scope?: QuickCommandScope;
  sessionKey?: string | null;
  name?: string;
  commands?: string[];
  intervalMs?: number;
  insertOnly?: boolean;
}

// MCP types

export interface McpServer {
  id: string;
  name: string;
  url: string;
  headers: Record<string, string>;
  enabled: boolean;
  trusted: boolean;
  createdAt: string;
  updatedAt: string;
}

export interface McpServerInput {
  name: string;
  url: string;
  headers: Record<string, string>;
  enabled: boolean;
  trusted: boolean;
}

export interface McpTool {
  name: string;
  description: string;
  inputSchema: unknown;
}

export interface McpServerRuntimeStatus {
  serverId: string;
  tools: McpTool[];
  error?: string | null;
  /** True when tools have been probed at least once (cache entry exists). */
  discovered: boolean;
}

/**
 * MCP **server**（对外服务）的运行状态。
 *
 * 与上面的 `McpServer` / `McpServerRuntimeStatus` 区分开：那些是 **client**
 * 侧——Marcel SSH 去连别人的 MCP server。这里是反方向：Marcel SSH 自己当
 * server 供外部 agent 接入。
 */
export interface McpHttpRuntimeInfo {
  bind: string;
  port: number;
  token: string;
  url: string;
}

/** 可直接粘进客户端配置的片段。 */
export interface McpClientConfig {
  /** Android 上为 null（没有「客户端启动本进程」的接法） */
  executablePath: string | null;
  /** stdio 接入的完整配置 JSON；Android 上为 null，只有 HTTP 接入 */
  stdio: string | null;
  /** HTTP 接入的配置 JSON；服务没跑时为 null */
  http: string | null;
}

export interface McpServerDefaults {
  bind: string;
  port: number;
}

export interface McpServerListResponse {
  servers: McpServer[];
  statuses: McpServerRuntimeStatus[];
}

// Agent types

export type AgentMode = 'plan' | 'agent' | 'auto';

/** 后端 `agent/task.rs` 的 `AgentStatus` 镜像：**变体名一一对应**。
 *
 *  但别误以为有强制约束 —— `AgentStatus` 没有 `#[serde(rename_all)]`（Rust 侧
 *  是 PascalCase），而且 `AgentTask` 从不跨边界交给前端（没有 `agent_list_tasks`
 *  这类命令，前端的状态来自流事件 + 本地乐观更新）。所以这里改了、Rust 那边没
 *  改，不会有任何自动检查发现；唯一的护栏是 `src/lib/agentStatus.ts` 的穷尽
 *  `switch`（往这份联合加成员 → tsc 会逼你回答新状态属于哪一类）。
 *
 *  也别和 `AgentVisualStatus` 的 `'idle'` 搞混：那个是前端派生出来的「当前没有
 *  活动任务」，后端枚举里从来没有这个状态位（`Idle` 已于 2026-09-19 删除）。 */
export type AgentStatus =
  | 'planning'
  | 'executing'
  | 'waiting_approval'
  /** 子 agent 用 `hand_back` 把情况交回主 agent：任务没做完，等主 agent 用 `continue_id`
   *  续派。**不占席位**（不是 busy / active），但仍是一个活着的任务：任务中心照常列出，
   *  标「已交回」。 */
  | 'awaiting_parent'
  | 'completed'
  | 'failed'
  | 'cancelled';

/**
 * 后端 `agent/task.rs` 的 `TurnState` 镜像：**变体名与落库字符串一一对应**
 * （Rust 侧 `#[serde(rename_all = "lowercase")]` + `as_str()`）。
 *
 * 它是「这一轮到底怎么停下来的」：写在回合首条 user 消息行上
 * （`messages.turn_state`），回合折叠据此决定要不要把过程收起来 ——
 * **只有 `completed` 收**（判定见 `agentTurnFold.ts` 的 `turnStopVetoed`）。
 *
 * 类型由下面这份**运行时清单**派生，清单与 Rust 源码的一致性由
 * `turnState.test.ts` 读源码比对盯着（改了 Rust 变体、这里没跟上就会红）。
 */
export const TURN_STATES = [
  'running',
  'completed',
  'cancelled',
  'failed',
  'interrupted',
  /** 子 agent 对话：这一轮以 `hand_back` 交回收尾，等主 agent 续派。不是正常结束，不折叠。 */
  'awaiting_parent',
] as const;

export type TurnState = (typeof TURN_STATES)[number];

export interface AgentTask {
  id: string;
  sessionId: string;
  conversationId: string;
  prompt: string;
  mode: AgentMode;
  status: AgentStatus;
  /** 监听与开轮请求尚未就绪，期间的插话需要等后端登记。 */
  starting?: boolean;
  /** 前端已请求停止；保留到任务结束，队列与自动继续先让路。 */
  stopRequested?: boolean;
  /** 正在等待取消终态；请求失败时复位，保留停止入口供重试。 */
  stopping?: boolean;
  /** 本地模拟任务没有后端事件，停止时由前端直接收尾。 */
  localOnly?: boolean;
  /** Whether this task produced a plan (`create_plan` / `edit_plan` were called). */
  hasPlan?: boolean;
  createdAt: string;
  /** Parent task id — set when this task is a subagent dispatched via the `subagent` tool. */
  parentTaskId?: string;
  /** 本任务实际使用的模型（llmRegistry 模型条目 id）。子 agent 默认继承父任务该值（候选清单配置后可被 model 参数覆盖）。 */
  modelId?: string;
}

/** 导入时的文本快照；发送、预览和撤回都不重新读取源文件。 */
export interface UserTextAttachment {
  /** 本机引用复用文本快照，content 仅保存路径。 */
  localKind?: 'file' | 'directory';
  id: string;
  name: string;
  content: string;
  size?: number;
}

/**
 * 用户在输入框里手动引用的 skill。`content` 是引用瞬间展开好的完整指令快照
 * （之后再改 skill 不会改写历史消息）；`skillId` 是来源 skill，用于草稿去重。
 */
export interface UserSkillRef {
  id: string;
  skillId: string;
  name: string;
  content: string;
}

/** 展示与撤回使用的显式结构；消息 content 始终保留完整模型输入。 */
export interface UserInputMetadata {
  version: 1;
  text: string;
  textAttachments: UserTextAttachment[];
  /** 本次实际发送的是经用户授权的插件改写的正文，不在历史保存原文。 */
  pluginRewritten?: true;
  /** 按图片快照顺序保留原件绝对路径；无路径处填 null，旧消息和纯截图不带该字段。 */
  imageOriginalPaths?: (string | null)[];
  /** 点击发送时承诺本轮只给模型路径。留存的图片仍可在以后使用视觉模型时作为历史。 */
  imagePathsOnlyThisTurn?: true;
  /** 手动引用的 skill；旧消息没有该字段。 */
  skills?: UserSkillRef[];
  /** 这条消息是对 agent 某张「小建议卡片」（`suggest_next`）的回信；普通消息没有该字段。 */
  replyTo?: UserReplyRef;
}

/** 回信指向的那次 `suggest_next` 调用与它当时的问题（给模型看，也给气泡上的灰色引用行）。 */
export interface UserReplyRef {
  toolCallId: string;
  question: string;
  /** 点这个选项时一并把运行模式切到了它（选项带 `mode` 才有）；模型要知道自己现在处在哪个模式。 */
  switchedTo?: AgentMode;
}

export interface AgentMessage {
  id: string;
  /**
   * `notice` = 系统替后台作业写的结算告知（自动继续那一轮的 prompt）。
   *
   * 它**不是用户打的字**：落库 role 也是 `notice`（后端 `ROLE_NOTICE`），
   * 渲染成独立的告知卡而不是用户气泡 —— 混进用户气泡里会让人以为自己发过
   * 这句话，而它也确实不该算「你说的话」（自动继续的额度只由真的用户输入
   * 重置）。回合切分上它与 `user` 同等：都是一轮的开头。
   */
  role: 'user' | 'assistant' | 'system' | 'tool' | 'notice';
  content: string;
  timestamp: string;
  toolCall?: ToolCallInfo;
  /** 本轮 assistant 的完整并行 tool_calls（reload / 重建 LLM history 用） */
  toolCalls?: ToolCallInfo[];
  /** Populated for role==='tool' messages created from ToolResultPayload */
  toolResult?: {
    toolName: string;
    summary: string;
    /** 流式输出封口后 result 只存尾段，取整串用 liveOutputSegments.fullOutput。最终结果整体替换。 */
    outputPages?: readonly import('./liveOutputSegments').OutputPage[];
    result: string;
    success: boolean;
    blocked: boolean;
    wasTimeout?: boolean;
    wasAborted?: boolean;
    /** Tool call arguments, for display in the tool card */
    arguments?: Record<string, unknown>;
    /** Tool call ID from the LLM, used to reconstruct LLM context history */
    toolCallId?: string;
    /** Backend metadata (e.g. line_position, file_content for edit_file) */
    metadata?: Record<string, unknown>;
  };
  /** True when waiting for LLM response */
  isLoading?: boolean;
  /** True when the LLM is outputting thinking/reasoning content */
  isThinking?: boolean;
  /** Tool call is currently executing, show loading spinner */
  isExecuting?: boolean;
  /**
   * 模型还在撰写这次工具调用的参数（流式中）：卡片先不显示，由「任务运行中」
   * 状态条分裂出的「正在撰写」气泡代表；参数写完置 false（卡片此时才登场并播
   * 变形动画）。undefined = 非流式来源（历史/重载），一律按已写完处理。
   */
  isComposing?: boolean;
  /** Whether this system message is a retrying indicator (auto-removed on success) */
  isRetrying?: boolean;
  /** Reasoning/thinking content from the model (DeepSeek thinking mode). Passed back to API. */
  reasoningContent?: string;
  /**
   * 推理正文的**展示副本**：只给界面看，绝不参与任何请求构造。
   *
   * live 流里 `reasoningContent` 会在工具调用开始 / 工具结果落定时被清空 —— 那是协议
   * 需要（历史快照把它作为显式 `null` 发给后端，后端据此不把这段思维链塞进请求）。
   * 界面要继续显示推理卡，就得留一份；重载时库里读回来的 `reasoningContent` 直接当
   * 展示内容用，所以读取一律是 `reasoningDisplay ?? reasoningContent`。
   */
  reasoningDisplay?: string;
  /** Relative paths under config images/ for user attachments and tool snapshots */
  imagePaths?: string[];
  /** 仅 user 消息使用；读取时须校验它能无损重组为 content。 */
  userInput?: UserInputMetadata;
  /** 仅展示原文，不可把包含未知附加内容的历史输入当作纯正文交给插件。 */
  userInputUnverified?: true;
  /** 仅本轮显示，不进入历史快照。 */
  pluginMemoryUnavailable?: true;
  /** Current retry attempt number (1-based) for isRetrying messages */
  retryAttempt?: number;
  /** Max retry attempts for isRetrying messages */
  retryMaxAttempts?: number;
  /** Total delay seconds before next retry; UI counts down from timestamp + this */
  retryTotalDelaySecs?: number;
  /** Last error message that triggered the retry */
  retryLastError?: string;
  /**
   * 流中途断线重试时，被丢弃的那半截正文（只有可见的文字；从不入库、不进模型历史）。
   * 重试指示条把它淡淡地留在原处，等重试后的新输出开始上屏、指示条随之撤掉时被替换。
   * 连续多次重试、中间没有新输出时沿用上一次的。
   */
  retryPartialText?: string;
  /** 这次重试是流中途断线（已有半截输出被丢弃）：文案说「网络中断」而不是泛泛的「请求失败」。 */
  retryMidStream?: boolean;
  /** Model approval phase — shown as a distinct progress step on the tool card. */
  modelApproval?: {
    status: 'checking' | 'done';
    decision?: 'approve' | 'route_to_human' | 'block';
    reasons?: string[];
    /** 产出这次判定的引擎。缺省 = 判定失败，没有引擎信息。 */
    engine?: CommandApprovalEngine;
    /** 模型对这次判定的「分布集中度」（0–1）。只有 Jev 会给，不构成执行许可。 */
    confidence?: number;
  };
  /** Context compaction indicator — a system message tracking compaction visibility. */
  compaction?: {
    status: 'running' | 'done';
    trigger?: string;
    /** 摘要文本：running 时是实时生成的进度片段，done 时是最终摘要。 */
    summary?: string;
    shadowedMessages?: number;
    shadowedTokens?: number;
    reason?: string;
  };
  /**
   * **仅渲染期派生**（`lib/subagentThread`，从不落库、不进 store）：这条 subagent / local_subagent
   * 工具消息是同一个子对话的「时间线卡」锚点，汇总后续每一次续派。
   */
  subagentThread?: SubagentThread;
  /**
   * **仅渲染期派生**：原位展示本次续派的指令和结果，状态只跟这次调用走。
   */
  subagentContinuation?: SubagentCard;
  /** 持久化消息的 DB row id（`messages.id`，统一 id 域）：load 时填充，
   *  压缩事件据此按 id 定位卡片插入点（取代位置数数与指纹验证）。 */
  dbId?: string;
  /**
   * 回合收尾状态 —— 只出现在**回合首条 user 消息**上（其余消息恒为 undefined）。
   *
   * 「这一轮到底怎么停下来的」：`completed` 才算正常结束，回合折叠只在这一种
   * 情况下把过程收起来；`cancelled` / `failed` / `interrupted` / `running`
   * （含上次进程崩溃留下的痕迹）一律保持展开。缺失 = 没有记录（旧数据、本回合
   * 没锚定到 user 行）→ 不否决，维持按消息形态判定的既有行为。
   */
  turnState?: TurnState;
  /**
   * 回合结束的时刻（ISO）—— 与 `turnState` 同落点（回合首条 user 消息），**只在
   * live 阶段由前端记下**，不落库：重载后缺失，任务用时回落成「回合里最后一条
   * 消息的落库时间戳」（见 `turnTranscript.turnElapsedMs`）。
   *
   * 为什么 live 阶段必须单独记：assistant 消息的 `timestamp` 是**开始流式输出**
   * 的时刻，拿它当终点会漏掉最后一段话的输出时间。
   */
  turnFinishedAt?: string;
}

export interface ToolCallInfo {
  id: string;
  name: string;
  arguments: Record<string, unknown>;
  result?: string;
  disposition: Disposition;
  approved?: boolean;
  /** 要人点头的原因：模型审批给的理由与静态规则命中的理由合并后的列表（弹窗标「原因」）。 */
  reasons?: string[];
  /** 这次调用命中的风险规则 id（审批弹窗据此展示规则名并给出调整入口）。 */
  ruleIds?: string[];
  /** Preview metadata for approval (e.g. edit_file file_content). */
  metadata?: Record<string, unknown>;
}

/**
 * 一次工具调用的处置结果 —— 风险评估的唯一输出，也是后端 `Disposition` 的镜像。
 * 顺序即严重程度（`Allow` 最轻、`Deny` 最重）。
 */
export type Disposition = 'Allow' | 'Approval' | 'ForceApproval' | 'Deny';

/**
 * 旧的五档严重度，已弃用。
 *
 * 后端仍接受这些值并自动映射到 {@link Disposition}（`ReadOnly`/`LowRisk`→`Allow`、
 * `Moderate`→`Approval`、`HighRisk`/`Destructive`→`ForceApproval`），所以
 * 数据库里的历史工具调用记录不用改。
 */
export type LegacyDisposition = 'ReadOnly' | 'LowRisk' | 'Moderate' | 'HighRisk' | 'Destructive';

// Settings

export type CommandListMode = 'allowlist' | 'denylist';

/**
 * 命令审批引擎。`model` = 跟随会话模型（chat 路径），`jev` = TypeSafe 的 Jev
 * （System One 决策模型）。两者判定语义等价，只差速度、成本与理由形态。
 */
export type CommandApprovalEngine = 'model' | 'jev';

export interface AgentModeSettings {
  /** 「按规则」（denylist）/ 白名单（allowlist）二选一；「每条都确认」是下面的 confirmEachCommand。 */
  listMode: CommandListMode;
  /** 白名单模式下「不问」的命令（基础命令名）；按规则模式不读它。 */
  allowCommands: string[];
  confirmEachCommand: boolean;
  /**
   * Plan 模式也走命令确认方式（每条都确认 / 白名单）与规则的人审（旧行为）。
   *
   * 默认 false：Plan 的命令审批语义与 AUTO 一致 —— 不弹人工审批，只有
   * `ForceApproval`（系统级命令 / 受保护路径 / sudo…）与 `Deny` 两档照旧拦。
   * 后端权威实现在 `tool_dispatcher::effective_approval_mode`。
   */
  planModeRequiresApproval: boolean;
  enableModelCommandApproval: boolean;
  /** 审批引擎。仅在 `enableModelCommandApproval` 为 true 时生效。 */
  commandApprovalEngine: CommandApprovalEngine;
  /** Jev 引擎使用的模型 ID。空 = 用后端内置默认（钉版本号，不用 latest 别名）。 */
  jevModelId: string;
  /**
   * Jev 的 API 根地址（企业代理 / 私有网关 / 本地 mock）。
   * **空 = 用官方地址**——空是「不动」而不是「清空」，不得把请求打到一个空主机上。
   */
  jevBaseUrl: string;
  /**
   * Jev 引擎的判据（Choice 的 instructions）。空 = 用内置模板。
   *
   * 与 `modelApprovalPrompt` 分开存放是刻意的：chat 的自定义提示词通常带「输出严格
   * 的 JSON」这类格式要求，而 Jev 不生成文本，喂过去只会变成噪音指令。
   */
  jevApprovalPrompt: string;
  /**
   * 被判「需要人审 / 应当阻止」之后再打一轮 Jev，专门追问**原因**。
   *
   * Jev 不生成文本，理由只能来自预设的 Noul 标签，而第一轮的探针有时全部落在阈值
   * 以下——用户会看到「需要确认」却没有任何解释。打开后会对这类命令多打一次请求
   * （延迟与成本都翻倍），追问失败**不影响判定**。
   */
  jevReasonFollowup: boolean;
  /** Custom system prompt for the approval step. Empty = use built-in prompt. */
  modelApprovalPrompt: string;
  systemPrompt: string;
  maxToolRounds: number;
  /** Model context window in tokens. 0 = unset (overflow-triggered compaction only). */
  contextWindow: number;
  /** Auto 模式下强制审批档（系统级命令、受保护路径等）是否仍要人工确认。 */
  autoModeForceApproval: boolean;
  /**
   * 用户点名要审批的工具 → 审批档位（键 = 工具名，`local_` 本机工具与远端同名工具共用一条）。
   * 不在表里的工具不额外审批。默认是编辑、写入文件各「请求审批」。
   */
  toolApprovalLevels: Record<string, Disposition>;
}

export type LlmProviderType = 'openai';

/** 全局共享的网络与重试策略（所有渠道与模型统一生效）。 */
export interface NetPolicy {
  /** 最大自动重试次数，0-10，默认 1。 */
  maxRetries: number;
  /** 重试间隔秒数，1-60，默认 5。 */
  retryDelaySecs: number;
  /** 触发重试的 HTTP 状态码/范围，逗号分隔，如 "408, 429, 500-599"。 */
  retryHttpStatuses: string;
  /** 首字超时秒数，20-250，默认 60。 */
  firstByteTimeoutSecs: number;
  /** 超时后是否自动重试，默认 true。 */
  retryOnTimeout: boolean;
}

/**
 * 渠道的接口协议（与后端 `llm::registry::ApiProtocol` 同值）。
 * `chat-completions` = OpenAI 兼容接口（默认）；`responses` = OpenAI 的新接口；
 * `plugin` 由用户在本机启用的插件提供，不能按普通接口发送。
 */
export type ApiProtocol = 'chat-completions' | 'responses' | 'plugin';

export interface ResponsesWsOptions {
  liteTools?: boolean;
  prewarm?: boolean;
}

/** 一个模型服务的接入点（渠道）：OpenRouter / DeepSeek / 硅基流动 / Ollama / OpenAI 官方等。 */
export interface ChannelConfig {
  /** 稳定唯一 ID（uuid）。 */
  id: string;
  /** 展示名称，如「DeepSeek 官方」「硅基流动」。 */
  name: string;
  /** 普通渠道的 API 地址。插件渠道只存插件标识对应的保留地址。 */
  baseUrl: string;
  /** API Key。仅内存持有，不落盘（keychain 按渠道独立存储）。 */
  apiKey?: string;
  /** 是否启用。禁用的渠道不可被解析使用。 */
  enabled: boolean;
  /**
   * 接口协议（`ApiProtocol` 的取值）。缺失或不认识的值 = 默认的 Chat Completions
   * ——读取一律经 `lib/llmRegistry` 的 `channelApiProtocol`，别在别处比较字面量。
   * 类型写成 string 是刻意的：别的设备可能用更新的版本写来新的取值。
   */
  apiProtocol?: string;
  responsesWs?: ResponsesWsOptions;
}

/** 仅随一次设置提交，缺字段表示保留原值，空 headers 表示显式清空。 */
export interface ChannelCredentialChange {
  channelId: string;
  clearApiKey?: boolean;
  headers?: Record<string, string>;
}

/** 渠道下的一个具体模型条目。 */
export interface ModelEntry {
  /** 稳定唯一 ID（uuid）。 */
  id: string;
  /** 所属渠道 ID（外键 → ChannelConfig.id）。 */
  channelId: string;
  /** 实际请求 API 时使用的模型名，如 `deepseek-ai/DeepSeek-V3`。 */
  modelName: string;
  /** 展示别名（可选）。空时 UI 用 modelName 展示。 */
  displayName?: string;
  /** 是否支持图片输入（多模态）。 */
  vision?: boolean;
  /** 模型上下文窗口（tokens）。0 = 未设置，回落全局 agentModeSettings.contextWindow。 */
  contextWindow?: number;
  /** 该模型特有的请求体参数覆写（如 thinking、top_p、temperature）。
   *  采样参数默认不发送，要固定温度就写在这里。 */
  extraBody?: Record<string, unknown> | null;
  /**
   * 该模型支持的「思考强度」档位（自填字符串列表，如 `['low','medium','high']`）。
   * 空 = 模型未启用思考强度选择（会话输入条不显示强度选择器，请求体不注入
   * `reasoning_effort`）。值原样透传为请求体顶层 `reasoning_effort`。
   */
  reasoningEfforts?: string[];
  /**
   * 「非首位系统消息转为普通消息」：开启后，请求体里不在第一位的 system
   * 消息以 user 角色发送并在内容前声明「【系统消息，非用户发言】」，供
   * 「系统消息必须位于开头」的严格模板后端使用。默认关。
   */
  demoteNonLeadingSystem?: boolean;
}

/** 场景槽位：把「辅助用途」绑定到具体模型。空 = 跟随会话主模型。 */
export interface ModelSlots {
  /** 命令审核模型（enableModelCommandApproval 开启时使用）。空 = 跟随会话模型。 */
  modelApprovalModelId: string;
  /** 上下文压缩摘要模型。空 = 跟随会话模型。 */
  summarizerModelId: string;
  /**
   * 长期记忆模型（后台复盘与记忆整理助手）。空 = 跟随会话主模型，
   * **不**回落压缩模型。旧配置里没有这个键，读进来按空处理。
   */
  memoryModelId?: string;
}

/** 子agent 可选模型候选：主 agent 派发子agent 时可从中按任务难度选一个。 */
export interface SubagentModelChoice {
  /** 指向 LlmRegistry.models 的模型条目 id。 */
  modelId: string;
  /** 给主 agent 看的选型提示（如「小模型，适合搜索等简单任务」），可空。 */
  description: string;
}

/** 多渠道多模型注册表（AppSettings 内嵌，随设置持久化）。 */
export interface LlmRegistry {
  channels: ChannelConfig[];
  models: ModelEntry[];
  slots: ModelSlots;
  /** 子agent 可选模型候选（主 agent 派发 subagent / local_subagent 时的可选项）。
   *  空 = 不向 LLM 暴露 model 参数，子agent 恒继承会话模型。 */
  subagentModels?: SubagentModelChoice[];
  /** 主对话模型路由在本机按勾选顺序编号的额外候选。不同步，空或旧设置缺省时只有当前模型。 */
  routingModelIds?: string[];
  /** 全局主模型：最近一次在任意会话选择的模型（「最后使用」）。
   *  空/失效 → 解析时回落第一个模型。取代旧版 slots.defaultModelId。 */
  lastUsedModelId?: string;
  /** 全局共享的网络与重试策略（所有渠道/模型统一生效）。 */
  netPolicy: NetPolicy;
}

/** 渠道凭据状态。保存中断或同步改址后可能需要再次确认，后端不回传密钥。 */
export interface ChannelKeyStatus {
  channelId: string;
  hasKey: boolean;
  credentialVersion?: number;
  needConfirmKey?: boolean;
  needConfirmHeaders?: boolean;
}

export interface LlmConfig {
  providerType: LlmProviderType;
  apiKey?: string;  // Optional - loaded from keychain, not persisted to JSON
  model: string;
  baseUrl?: string | null;
  maxRetries: number;
  retryDelaySecs: number;
  retryHttpStatuses: string;
  /** 首字超时秒数，20-250，默认 60 */
  firstByteTimeoutSecs: number;
  /** 超时后是否自动重试，默认 true，复用 maxRetries 预算 */
  retryOnTimeout: boolean;
  /** Whether the model accepts image inputs (multimodal / vision). Default false. */
  vision?: boolean;
  /**
   * Free-form JSON object merged into the outgoing chat completion request.
   * Use for provider-specific or otherwise-unexposed parameters
   * (e.g. `thinking`, `top_p`, `max_tokens`, `seed`).
   * Not sent for model-approval calls.
   */
  extraBody?: Record<string, unknown> | null;
}

/** A model entry returned by the provider's /models endpoint. */
export interface ModelInfo {
  id: string;
  ownedBy?: string | null;
  created?: number | null;
}

export interface TerminalColors {
  background: string;
  foreground: string;
  cursor: string;
  cursorAccent: string;
  selectionBackground: string;
  /** Optional; xterm uses this for selected text. Mobile defaults to white for contrast. */
  selectionForeground?: string;
  black: string;
  red: string;
  green: string;
  yellow: string;
  blue: string;
  magenta: string;
  cyan: string;
  white: string;
  brightBlack: string;
  brightRed: string;
  brightGreen: string;
  brightYellow: string;
  brightBlue: string;
  brightMagenta: string;
  brightCyan: string;
  brightWhite: string;
}

export type WebSearchMode = 'browser' | 'api' | 'html';
export type HttpFetchMode = 'browser' | 'html' | 'deepseek' | 'tavily' | 'custom';
export type WebSearchApiProvider = 'brave' | 'tavily' | 'deepseek' | 'keenable' | 'custom';
/** 「自定义」搜索提供商按哪家的请求/响应格式收发（后端 `SearchApiProtocol`，线上取值须一致）。 */
export type SearchApiProtocol = 'brave' | 'tavily' | 'deepseek';
/** 用户自备的搜索服务：地址 + 兼容的协议。Key 不在这里，走独立密钥链槽位。 */
export interface CustomSearchApi {
  url: string;
  protocol: SearchApiProtocol;
}
/** 「自定义」网页获取服务按哪家的请求/响应格式收发（后端 `FetchApiProtocol`，线上取值须一致）。 */
export type FetchApiProtocol = 'deepseek' | 'tavily';
/** 用户自备的网页获取服务：地址 + 兼容的协议。Key 不在这里，走独立密钥链槽位。 */
export interface CustomFetchApi {
  url: string;
  protocol: FetchApiProtocol;
  /** 是否也把内网 / 本机地址交给它抓；默认 false（这些地址只在本机读取）。 */
  sendPrivate: boolean;
}
/** Bing host used by web_search browser/html modes; default cn */
export type WebSearchEndpoint = 'cn' | 'www';

/**
 * 新版搜索设置（后端 `webSearchV2`）。老版本客户端不认识这个字段、会整段忽略，
 * 所以新取值（Keenable）放这里不会让老客户端的配置解析失败。
 */
export interface WebSearchV2 {
  mode: WebSearchMode;
  provider: WebSearchApiProvider;
}

export interface ExperimentalSettings {
  enableWebSearch: boolean;
  enableHttpFetch: boolean;
  enableCloudPage: boolean;
  /** web_search backend; default browser */
  webSearchMode?: WebSearchMode;
  /** used when webSearchMode === 'api' */
  webSearchApiProvider?: WebSearchApiProvider;
  /**
   * 新版搜索设置（模式 + 提供商）。**新代码只读写这个**。
   *
   * 上面两个 V1 字段只为老客户端保留：新版本加载时把 V1 搬进 V2，之后不再写回 V1，
   * 这样 Keenable（老客户端不认识）永远不会出现在老字段里。
   */
  webSearchV2?: WebSearchV2;
  /** used when webSearchApiProvider === 'custom' */
  webSearchCustom?: CustomSearchApi;
  /** Bing host for browser/html modes; default cn */
  webSearchEndpoint?: WebSearchEndpoint;
  /** http_get backend; independent of webSearchMode; default browser */
  httpFetchMode?: HttpFetchMode;
  /** used when httpFetchMode === 'custom' */
  httpFetchCustom?: CustomFetchApi;
  /** Allow Agent to render interactive HTML visualizations directly in chat */
  enableHtmlRender?: boolean;
  /** 多机操控的「可跨机目标机器」集合（SavedConnection id 列表，空 = 仅
   *  当前机器可执行）。双端多机操控恒开启（无开关）：bash / upload_file /
   *  download_file / subagent 可携带 host；目标机器须在此集合内或为当前会话
   *  所在机器。Agent 面板（桌面顶栏 / 移动 Sheet）勾选维护；后端解析读取
   *  同一份做白名单。Android 的上传和下载工具仅在任务绑定本机 Linux 后启用。 */
  multiHostConnectionIds?: string[];
}



export interface NotificationSettings {
  agentApproval: boolean;
  agentQuestion: boolean;
  agentTaskDone: boolean;
  agentTaskFailed: boolean;
  notificationVolume: number;
}

/**
 * 移动端独立通知开关（与桌面端 NotificationSettings 隔离）。
 * 无 notificationVolume：移动端走系统通知通道，不发提示音。
 */
export interface MobileNotificationSettings {
  agentApproval: boolean;
  agentQuestion: boolean;
  agentTaskDone: boolean;
  agentTaskFailed: boolean;
  /** 实时活动（状态栏胶囊 / 灵动岛 / 超级岛）。系统不支持时开关无效果。 */
  liveActivityEnabled: boolean;
}

/**
 * 移动端后台保活设置（设备本地）。
 * 开启后 App 启动即启动 Android 前台服务，切后台维持 SSH/Agent 运行。
 */
export interface MobileBackgroundSettings {
  keepAliveEnabled: boolean;
}

export interface WorkspaceLayoutSettings {
  sidebarBaseWidth: number;
  agentBaseWidth: number;
  /** 右侧固定栏停终端时的基准宽度（开启「Agent 占主区域」后才用得上）。 */
  terminalBaseWidth: number;
  sidebarRatio?: number;
  agentRatio?: number;
  sidebarOpen: boolean;
  agentOpen: boolean;
  /**
   * 主区域（中间 flex-1 那一栏）放谁：false = 终端（默认），true = Agent 面板。
   * 开启后 Agent 与终端互换位置——Agent 占主区域，终端收进右侧可拖宽的窄栏。
   * 缺字段（旧配置）按 false，即保持原布局。
   */
  agentPrimary: boolean;
  /** 在桌面终端上方显示主机信息及其收起按钮。 */
  showHostInfo: boolean;
}

/** MCP 记忆访问档位（后端 `McpMemoryAccess`）。 */
export type McpMemoryAccess = 'off' | 'readOnly' | 'readWrite';

/** 长期记忆设置（后端 `MemorySettings`）。 */
export interface MemorySettings {
  /** 总开关：关掉后不注入、不注册记忆工具、不复盘；已有记忆保留。 */
  enabled: boolean;
  /** 后台复盘：一段对话告一段落后用记忆模型整理值得记住的。默认关。 */
  autoReflect: boolean;
  /** 外部 MCP 客户端权限，默认只读；本机设置，不随同步覆盖其它设备。 */
  mcpAccess: McpMemoryAccess;
  /** Marcel 的 remote_subagent 权限，默认可读写并自动带相关记忆。 */
  mcpSubagentAccess: McpMemoryAccess;
}

/** 更新方式三态（与后端 `UpdateMode` 的线上取值一一对应）。 */
export type UpdateMode = 'auto' | 'notify' | 'off';

/** 应用主题的分区 id：中性 16 个（填充/状态/边框/文字，按用途拆）+ 语义色 5 档（定义见 lib/uiTheme.ts）。 */
export type UiThemeZoneId =
  | 'bg'
  | 'surface'
  | 'card'
  | 'control'
  | 'controlStrong'
  | 'hoverSoft'
  | 'hoverMid'
  | 'hoverStrong'
  | 'selected'
  | 'edgeSubtle'
  | 'edge'
  | 'edgeStrong'
  | 'textMuted'
  | 'textSecondary'
  | 'textBright'
  | 'textBody'
  | 'textHeading'
  | 'accent'
  | 'danger'
  | 'warning'
  | 'success'
  | 'info';

/** 分区 → 颜色（hex）。语义色存的是基准色（对应色阶 500 档），整条色阶由它推导。 */
export type UiThemeZones = Record<UiThemeZoneId, string>;

/** 应用主题（后端 `UiThemeSettings`）：预设 id + 当前分区颜色。 */
export interface UiThemeSettings {
  presetId: string;
  zones: UiThemeZones;
}

export interface AppSettings {
  terminalColors: TerminalColors;
  fontSize: number;
  fontFamily: string;
  /**
   * 界面字体（CSS 字体栈）。空串 = 跟随系统默认栈（`styles/globals.css` 的 `--font-sans`）。
   *
   * **不跨设备同步**（后端 `sync/scopes.rs` 标 `Local`）：字体装没装是本机事实，同步到别的
   * 设备只会静默回退。语义定义与应用的唯一来源在 `lib/uiFont.ts`。
   */
  uiFontFamily: string;
  defaultAgentMode: string;
  /** 多渠道多模型注册表（渠道 / 模型 / 场景槽位）。取代旧 llmConfig。 */
  llmRegistry: LlmRegistry;
  agentModeSettings: AgentModeSettings;
  experimentalSettings?: ExperimentalSettings;
  /** 长期记忆：总开关 + 后台复盘开关（记忆模型在 `llmRegistry.slots.memoryModelId`）。 */
  memorySettings: MemorySettings;
  /**
   * 旧版本的目录记忆（最近一次 / 按连接）。**只读兜底**：新的目录记忆在 localStorage，
   * 见 `lib/fileManagerPathMemory.ts`——切目录不再整份保存设置。
   */
  fileManagerPath: string;
  fileManagerPaths: Record<string, string>;
  fileManagerShowHidden: boolean;
  /** Desktop file-manager directory tree width (px). */
  fileManagerTreeWidth: number;
  /** User forced the directory tree closed (still auto-hides when panel is narrow). */
  fileManagerTreeUserHidden: boolean;
  folderUploadCompressionLevel: number;
  panelHeight: number;
  /** Whether to hide thinking/reasoning content in the UI */
  hideThinkingDisplay: boolean;
  /**
   * Whether to fold completed long turns into a single process-control row
   * ("已执行 n 步 · 共 m 条消息"). Off = always render full process. */
  foldCompletedTurns: boolean;
  /** Privacy mode: mask IP addresses and ports in all UI surfaces (connection
   *  list, quick connect, host-key mismatch modal, chat history, session
   *  descriptions, etc.). The actual SSH connection still uses the real
   *  values — only their on-screen display is masked. */
  privacyMode: boolean;
  /** 显示吉祥物玛瑟尔：Agent 面板空白页的大图，以及消息区右下角跟着任务状态动的小人。默认开。 */
  showMascot: boolean;
  /**
   * 归档会话保留天数（**0 = 永不清理**），默认 30。
   * 归档项超过这个天数后，启动时由前端调用 `agent_purge_expired_archived` 永久删除。
   */
  archiveRetentionDays: number;
  notificationSettings: NotificationSettings;
  /** 移动端独立通知开关（设备本地）。桌面端读写无副作用，UI 不暴露。 */
  mobileNotificationSettings: MobileNotificationSettings;
  /** 移动端后台保活设置（设备本地）。 */
  mobileBackgroundSettings: MobileBackgroundSettings;
  /** 手机端新建 SSH 连接成功后打开的页签，仅本机生效。 */
  mobileTabAfterConnect: 'terminal' | 'agent';
  /**
   * 对话图片的同步取用方式：`onDemand`（默认，随用随取）/ `prefetchAll`（全部预先下载）。
   * 跨设备一致：用户在任意一台设备上选了「预先下载」，其它设备也照办（它们各自的磁盘/网络
   * 条件不同，但这是有意的——否则用户每换一台设备都要重设一次）。
   */
  conversationImagesMode: 'onDemand' | 'prefetchAll';
  workspaceLayout: WorkspaceLayoutSettings;
  /** 应用主题（分区颜色映射，双端共用；定义与应用见 lib/uiTheme.ts）。 */
  uiTheme: UiThemeSettings;
  /** User-defined protected paths. Writes to anything under these paths
   * require explicit user approval, same as built-in `/etc`, `/boot`, etc. */
  customProtectedPaths: string[];
  /** 用户对内置命令风险规则的改动（只存与默认不同的项）。规则目录见 `agentListRiskRules`。 */
  riskRuleOverrides: Record<string, RiskRuleOverride>;
  /** 用户自己加的命令风险规则。 */
  customRiskRules: CustomRiskRule[];
  /** Foreground wait limit (seconds) for Agent commands; on expiry the command is converted into a background job, not killed. */
  commandTimeoutSecs: number;
  /** Whether the user has completed the onboarding wizard. */
  hasCompletedOnboarding: boolean;
  /** 更新方式（三态）：
   *  - `auto` 自动更新：检查 + 自动后台下载 + 就绪后自动安装；
   *  - `notify` 仅提醒：只检查并提示，下载/安装手动发起；
   *  - `off` 关闭：不检查新版本，也不自动下载/安装（设置页的手动检查仍可用）。
   *  旧配置没有这个字段时按 `autoUpdate` 推导（见 `lib/updateMode.ts`）。 */
  updateMode: UpdateMode;
  /** **旧字段（只读镜像）**：由后端从 `updateMode` 派生，只为旧版本客户端
   *  读取兼容；前端一律读写 `updateMode`。 */
  autoUpdate: boolean;
}

// LLM stream events

/**
 * `contextUsage` 事件的载荷。
 *
 * 每轮 LLM 请求结束后发一次，带的是**写库之后**的会话累计（含子 agent）与
 * 这一轮请求的上下文快照。前端对它**只覆盖不累加** —— 事件里的数字与重启后
 * 从会话数据读到的落库值是同一个，累加会把每一轮算两遍。
 */
export interface ContextUsageEvent {
  type: 'contextUsage';
  promptTokens: number;
  completionTokens: number;
  totalTokens: number;
  /** 缺失 = 该渠道从未报过（与 0 区分）。 */
  reasoningTokens?: number;
  cachedReadTokens?: number;
  /** 生效窗口（0 = 未配置：不画占用弧，只显示已用值）。 */
  contextWindow: number;
  /** 这一轮请求的 prompt 总量。 */
  usedTokens: number;
  /** true = provider 没报用量，走本地估算（界面加 `~`）。 */
  estimated: boolean;
  systemTokens: number;
  toolsTokens: number;
  messageTokens: number;
}

export type LlmStreamEvent =
  | { type: 'pluginUserMessage'; conversationId: string; requestId: string | null; text: string | null }
  | { type: 'pluginMemoryUnavailable'; conversationId: string }
  | { type: 'pluginEngineContinued'; conversationId: string }
  | { type: 'conversationTitle'; conversationId: string; dbId: string; title: string }
  | { type: 'interjectionApplied'; requestId: string; dbId: string; timestamp: string; imagePaths: string[] }
  | { type: 'interjectionForced'; requestId: string }
  | { type: 'textDelta'; text: string }
  | { type: 'thinkingDelta'; text: string }
  | { type: 'toolCallStart'; id: string; name: string }
  | { type: 'toolCallDelta'; id: string; argumentsDelta: string }
  | { type: 'done' }
  // 取消终止：agent loop 因取消（手动停止 / 拒绝并停止 / 会话级联取消）退出。
  // 与 'done' 分开是语义要求——'done' = 模型自然结束，前端据此删掉在飞的工具
  // 卡片、把回合收尾状态写成 completed（进而折叠）；取消时这两件事都是错的。
  | { type: 'cancelled' }
  /** 子 agent 用 `hand_back` 把情况交回主 agent：这一轮以交回收尾（与 done / cancelled 并列的
   *  第三种停法）。`report` 就是这一轮的最终回复（流式阶段没有正文 delta，要由事件带过来）；
   *  `toolCallId` 是那次 `hand_back` 调用的 id，前端据此撤掉流式阶段画出的那张调用卡。 */
  | { type: 'awaitingParent'; toolCallId: string; report: string }
  | { type: 'error'; message: string }
  | { type: 'retrying'; attempt: number; maxAttempts: number; delaySecs: number; lastError: string; discardPartial?: boolean }
  // Context compaction visibility — LLM summarization of old history is in
  // progress (can take tens of seconds), completed, or skipped.
  | { type: 'compactionStart'; trigger: string }
  // 压缩进行中的实时进度：summary 文本已生成的累计内容（随流增量推送）。
  | { type: 'compactionProgress'; text: string }
  | { type: 'compactionDone'; summary: string; shadowedMessages: number; shadowedTokens: number; tailDbId: string | null }
  // attempted=false：未开始就跳过（无区间/结构异常），前端不留痕；
  // attempted=true：摘要已跑但失败（截断/未遵循指令/校验不过），前端低调交代。
  | { type: 'compactionSkipped'; reason: string; attempted: boolean }
  // 本会话的 token 用量快照：每轮 LLM 请求结束后一次，带的是**写库之后**的
  // 数字（会话累计 + 这一轮请求的上下文快照），前端只覆盖不累加。
  | ContextUsageEvent
  // Tool result — emitted as a separate event on the same channel
  | { type: 'toolResult' } & ToolResultPayload
  // Model approval progress — shows a distinct step on the tool card
  | ModelApprovalStartPayload
  | ModelApprovalDonePayload;

export interface ToolResultPayload {
  type: 'toolResult';
  imagePaths?: string[];
  toolCallId: string;
  toolName: string;
  summary: string;
  result: string;
  success: boolean;
  blocked: boolean;
  wasTimeout?: boolean;
  wasAborted?: boolean;
  arguments: Record<string, unknown>;
  metadata?: Record<string, unknown>;
}

/**
 * Subagent (task tool) launch notification — emitted on the PARENT task's
 * stream channel right after the backend spawned the sub-task. The frontend
 * uses it to register the sub-conversation (hidden from the chat list, live
 * streaming attached) and attach the sub-task's own stream listener.
 */
export interface SubTaskStartPayload {
  type: 'subTaskStart';
  toolCallId: string;
  subTaskId: string;
  subConversationId: string;
  description: string;
  prompt: string;
  /** Parent (main) conversation id — used for hiding, back button, cascade delete. */
  parentConversationId: string;
  /** 子 agent 实际运行机器的 SavedConnection id（多机时 ≠ 父任务机器）。
   *  前端以其注册子对话归属，避免 DB/store 归属漂移。旧事件缺省 = 空。 */
  connectionId?: string;
  /** 子 agent 实际运行所在的 SSH session id（多机时 ≠ 父任务 session）。 */
  sessionId?: string;
  /** 子 agent 运行模式："plan"（只读调研）| "agent"（读写执行）。缺省 plan。 */
  mode?: 'plan' | 'agent';
  /**
   * 子 agent 在哪台机器上干活：`'local'` = 运行 Marcel SSH 的**这台电脑**
   * （`local_subagent`，没有 SSH 会话）。缺省 / 缺失 = 远端（既有行为）。
   *
   * ⚠️ 前端消费方目前**不读**这个字段：`AgentTask` 上没有承载它的位置（本轮
   * 只扩本事件类型），判定一律走 `sessionId` 的哨兵值（`LOCAL_SESSION_SENTINEL`
   * / `isLocalSessionId`，见 `toolCatalog.ts`）。后端两个字段都要发：`side` 是
   * 权威标记，哨兵值保证「真任务 / 重启恢复的占位 task」的既有判定（`sessionId`
   * 是否为空串）不会把正在跑的本机子任务误判成占位。
   */
  side?: 'local';
  /**
   * `true` = 对**已有**子对话的续派（`continue_id`）：`subConversationId` 是之前那个
   * 子对话，`prompt` 是主 agent 的追问。前端不需要据此分支 —— 对话条目已登记时
   * `conversationStore.registerSubConversation` 会把追问与新骨架追加进原对话。
   */
  resumed?: boolean;
}

/**
 * Structured sub-task result metadata attached to the parent's toolResult
 * (subagent tool output metadata): { subTaskId, subConversationId, status }.
 */
export interface SubTaskResultMetadata {
  subTaskId: string;
  subConversationId: string;
  status: 'completed' | 'failed' | 'cancelled';
}

export interface ModelApprovalStartPayload {
  type: 'modelApprovalStart';
  toolCallId: string;
}

export interface ModelApprovalDonePayload {
  type: 'modelApprovalDone';
  toolCallId: string;
  decision: 'approve' | 'route_to_human' | 'block' | 'error';
  reasons: string[];
  /**
   * 产出这次判定的引擎。Rust 侧是 `Option<String>` 且带 `skip_serializing_if`，
   * 判定失败时不发这个键——所以这里必须可选，别抄成必填。
   */
  engine?: CommandApprovalEngine;
  /** 模型对这次判定的「分布集中度」（0–1）。只有 Jev 会给。 */
  confidence?: number;
}

// Question tool types

export interface QuestionOption {
  label: string;
  description: string;
}

export interface QuestionItem {
  question: string;
  header: string;
  options?: QuestionOption[];
  multiple: boolean;
}

export type InteractionKind = 'approval' | 'question' | 'credential';

export interface ActiveInteractionPayload {
  type: 'interactionActive';
  interactionId: string;
  kind: InteractionKind;
  taskId: string;
  sessionId: string;
  conversationId: string;
  /** 交互所在 SSH 会话的目标机器；本机交互 / 会话已断开时缺省。显示一律经 `formatInteractionSessionLabel`（隐私模式）。 */
  sessionTarget?: { username: string; host: string; port: number };
  conversationTitle: string;
  queueLength: number;
  credential?: { username: string; command: string; rejected: boolean; persist?: boolean };
  approval?: {
    toolCallId: string;
    toolName: string;
    arguments: Record<string, unknown>;
    disposition: Disposition;
    reasons?: string[];
    metadata?: Record<string, unknown>;
    /** 命中的风险规则 id（规则表或自定义规则）。 */
    ruleIds?: string[];
  };
  question?: {
    questionId: string;
    questions: QuestionItem[];
  };
}

export interface QuestionAnswer {
  selected: string[];
  custom: string;
}

// -- stream event --

/**
 * 加入同步 / 首次打开某一档时，本机已有内容怎么和云端对账（与后端 `JoinStrategy` 一一对应）。
 * - `merge`：两边都留着，同一项不一样时云端赢；
 * - `cloud`：以云端为准，配置档里本机独有的会丢弃（对话与机密档不删本机内容，只是不上传）；
 * - `local`：同一项不一样时本机赢，云端独有的仍保留。
 */
export type JoinStrategy = 'merge' | 'cloud' | 'local';

// Conversation types

/**
 * 一台「已删除的服务器」名下的对话概况（历史页「已删除的服务器」分组的一行）。
 * 删服务器时它的对话被归档并留在库里，这里是它们的入口；过了归档保留天数会随归档清理一起清掉。
 */
export interface OrphanConversationGroup {
  connectionId: string;
  /** 删除时记下的名字；更早以前就删掉的服务器没有记录，为 null。 */
  name: string | null;
  host: string | null;
  /** 删除时间（ISO）；更早删掉的是「第一次被发现」的时间，也是归档清理开始计时的时刻。 */
  deletedAt: string | null;
  conversationCount: number;
  lastUpdatedAt: string;
  /** 最近一条对话的标题，认不出服务器时靠它认人。 */
  lastTitle: string;
}

export interface AgentConversation {
  preview?: string;
  id: string;
  connectionId: string;
  title: string;
  createdAt: string;
  updatedAt: string;
  /** 子agent对话（subagent 工具创建）的父对话 id；主对话无此字段。 */
  parentConversationId?: string;
  /**
   * 分叉来源：从哪个会话分出来的。分叉是**独立的主会话**（照常出现在列表里、
   * 不随来源删除），这个字段只用来给出「分叉自 X / 返回原会话」。来源被删后
   * 后端置空；来源不在当前列表里（还没加载）时界面同样不给入口。
   */
  forkedFromId?: string;
  /**
   * 会话模型只记在内存。旧对话继承启动时的最近选择，新对话继承创建时的
   * 最近选择，手动切换只替换本对话。缺省或模型已删除时才回落全局。
   */
  modelId?: string | null;
  /**
   * 会话级思考强度（`reasoning_effort` 档位字符串）：overlay 表达当前
   * 生效模型的档位，后端按「会话 × 模型」双维持久化
   * （`conversations.efforts_json`，重启后记住，启动时装载回内存再 overlay
   * 到这里）：`undefined`/null = 未设置，跟随模型自身默认。
   */
  reasoningEffort?: string | null;
  /**
   * 用户置顶：置顶的会话在列表里浮到最上方（日期分组之前），不受 `updatedAt`
   * 影响。切换置顶**不改 `updatedAt`**，所以取消置顶不会打乱时间序。
   */
  pinned?: boolean;
  /**
   * 归档时间（ISO 字符串）。有值 = 已归档：默认列表 / 搜索 / 长期回忆都不再
   * 出现，但消息仍在、可恢复。与 `pinned` 一样是列表视图元数据，
   * 归档 / 恢复都**不改 `updatedAt`**。
   */
  archivedAt?: string | null;
  /**
   * **生效的上下文窗口**（tokens；`undefined`/0 = 未配置）。
   *
   * 读时 overlay 派生值、不落库：模型级 `contextWindow` 优先，否则全局
   * `agentModeSettings.contextWindow`。前端**不要**自己解析窗口 —— 与后端的
   * 压缩阈值（窗口 × 0.8）必须基于同一个数字，两套算法迟早会漂。
   */
  contextWindow?: number;
  /**
   * token 用量（落库在 `conversations.usage_json`）。
   *
   * 字段整块缺失 = 从未记过用量（老会话 / 还没跑过）→ 界面显示 `—`，
   * 不要当成 0。累计口径是「本会话 + 各子对话」（含子 agent），由后端求和
   * 后给出，前端不要再自己加一遍。
   */
  usage?: ConversationUsage;
}

/** 最近一次 LLM 请求的上下文快照（占用环用的就是它）。 */
export interface LastContextUsage {
  usedTokens: number;
  /** true = provider 没报用量，这几个数是本地估算（界面加 `~`）。 */
  estimated: boolean;
  systemTokens: number;
  toolsTokens: number;
  messageTokens: number;
}

/** 会话级 token 用量（后端 `ConversationUsage` 的线形状）。 */
export interface ConversationUsage {
  promptTokens: number;
  completionTokens: number;
  totalTokens: number;
  /** 缺失 = 该渠道从未报过这个字段（与 0 区分）。 */
  reasoningTokens?: number;
  /** 同上（OpenAI 兼容协议的缓存读取）。 */
  cachedReadTokens?: number;
  lastContext?: LastContextUsage;
}

export interface StoredMessage {
  id: string;
  conversationId: string;
  role: string;
  content: string;
  timestamp: string;
  createdAt: string;
  toolCallsJson?: string | null;
  reasoningContent?: string | null;
  /** JSON array of relative image paths */
  imagePathsJson?: string | null;
  /** JSON-encoded UserInputMetadata. Missing/corrupt data keeps content unchanged. */
  userInputJson?: string | null;
  /** 回合收尾状态（`TurnState`）：只写在回合首条 user 消息行上，
   *  `null`/缺失 = 没有记录。后端已把不认识的字符串折成 `null`。 */
  turnState?: TurnState | null;
}

/** 活跃消息段加载结果契约 */
export interface ActiveMessagesResult {
  messages: StoredMessage[];
  hasEarlier: boolean;
  checkpointId?: string | null;
  /** 活跃段自身是否因显示分页被截尾；压缩卡之前的归档不计入。 */
  activeTruncated?: boolean;
}

/** 只读历史的前后双向消息窗口。 */
export interface MessageWindowResult {
  messages: StoredMessage[];
  hasEarlier: boolean;
  hasLater: boolean;
}

/** 聊天历史全文搜索的单条会话聚合结果 */
export interface ConversationSearchResult {
  conversationId: string;
  title: string;
  connectionId: string;
  matchedSnippet: string;
  matchCount: number;
  titleMatched?: boolean;
  archivedAt?: string | null;
  matchedAt?: string | null;
  snippetIndex?: number;
  /** 匹配消息 id，按时间升序 */
  matchedMessageIds: string[];
  updatedAt: string;
}

// Update check types

export interface UpdateCheckResult {
  hasUpdate: boolean;
  latestVersion: string;
  releaseUrl: string;
  /** 本平台安装包直链（Windows = NSIS exe，Android = APK）；缺失时降级为跳浏览器手动下载 */
  installerUrl?: string;
  /** minisign 签名（tauri signer sign 输出）。仅 Windows 有值 */
  signature?: string;
  /** 安装包 sha256（hex） */
  sha256?: string;
  /** 安装包字节数 */
  size?: number;
  /** 最新一版的更新说明（Markdown 原文）；旧版更新清单没有这个字段时为空 */
  notes?: string | null;
}

// 后端 updater 的 UpdateState（update://state 事件载荷）。
// 字段名与 Rust 侧 rename_all_fields = "camelCase" 一一对应。
// `notes` 只用于显示：后端在更新清单里读到什么就原样带来，界面按纯文字排版。
export type UpdateState =
  | { status: 'idle' }
  | {
      status: 'available';
      version: string;
      releaseUrl: string;
      /** 最新一版的更新说明；旧版更新清单没有这个字段时为空 */
      notes?: string | null;
    }
  | { status: 'downloading'; version: string; downloaded: number; total: number }
  | {
      status: 'ready';
      version: string;
      /** 已下载这一版的更新说明；旧版写出的安装包记录没有这个字段时为空 */
      notes?: string | null;
    }
  | { status: 'failed'; message: string };

/** 本机平台的安装包类型：Windows = NSIS exe，Android = APK，其他桌面平台无。 */
export type InstallKind = 'exe' | 'apk' | 'none';

/** 本机平台支持的更新能力（后端 update_capabilities）。 */
export interface UpdateCapabilities {
  installKind: InstallKind;
  /** 是否支持「后台下载 + 就绪安装」；false 时 UI 不展示自动更新开关与后台下载入口 */
  silentDownload: boolean;
}

/** 命令命中的一条风险规则（设置页「命令测试」展示）。 */
export interface CommandRuleHit {
  ruleId: string;
  title: string;
  level: Disposition;
}

export interface CommandCheckResult {
  allowed: boolean;
  requiresConfirmation: boolean;
  disposition: Disposition;
  reason: string;
  /** 决定档位的那条规则；档位来自白名单、或没有规则命中时为 null。 */
  ruleId: string | null;
  /** 命中的全部风险规则。 */
  hits: CommandRuleHit[];
}

/** 总览表一个格子的结论：问你 / 直接执行 / 拒绝（后端真实判定算出，前端不自己推）。 */
export type OverviewVerdict = 'ask' | 'run' | 'deny';

export interface OverviewCell {
  verdict: OverviewVerdict;
  /** 白名单下，名单内的命令在这一格的结论；缺省 = 与 verdict 一样。 */
  listed?: OverviewVerdict | null;
}

/** 总览表的一行；`level` 为 `Allow` 表示「没命中任何规则」。 */
export interface OverviewRow {
  level: Disposition;
  agent: OverviewCell;
  plan: OverviewCell;
  auto: OverviewCell;
}

export interface ApprovalOverview {
  rows: OverviewRow[];
}

/** 说明模板里的一个占位：`{name}` 在命中时换成实际值。 */
export interface ReasonVar {
  name: string;
  hint: string;
}

/** 用户对一条内置风险规则的改动，三项都可缺省（缺省 = 用默认）。 */
export interface RiskRuleOverride {
  /** false = 关闭这条规则（豁免则是不再豁免）。 */
  enabled?: boolean;
  level?: Disposition;
  /** 名单参数：key → 完整条目表（整体替换默认，不是增量）。 */
  lists?: Record<string, string[]>;
  /** 档位是「直接拒绝」时回给 Agent 的话（替换默认说明，可带 `{命令}` 这类占位）；留空 = 默认。 */
  message?: string;
}

/** 用户自定义的风险规则：命令名（可再限定参数关键字）→ 档位。 */
export interface CustomRiskRule {
  id: string;
  name: string;
  /** 基础命令名（不含路径）；`sudo` 同时匹配经 sudo 提权的命令。 */
  command: string;
  /** 可选：任一参数包含这段文字才算命中。 */
  argContains: string;
  level: Disposition;
  enabled: boolean;
  /** 档位是「直接拒绝」时回给 Agent 的话（可带占位）；留空 = 默认的「命中自定义规则…」。 */
  message: string;
}

export type RiskRuleKind = 'rule' | 'exemption';
export type RiskRuleScope = 'posix' | 'windows' | 'any';

export interface RiskListInfo {
  key: string;
  label: string;
  hint: string;
  defaults: string[];
}

export interface RiskRuleInfo {
  id: string;
  kind: RiskRuleKind;
  scope: RiskRuleScope;
  title: string;
  description: string;
  examples: string[];
  defaultLevel: Disposition;
  lists: RiskListInfo[];
  /** 命中时回给 Agent 的默认说明（模板，`{名}` 是占位）；「拒绝说明」框预填它。豁免为空。 */
  reason: string;
  reasonVars: ReasonVar[];
}

/** 自定义规则的默认说明（模板 + 占位）。 */
export interface CustomRuleReason {
  reason: string;
  reasonVars: ReasonVar[];
}

/** 后端规则目录：说明与默认值的唯一来源（前端不抄一份）。 */
export interface RiskRuleCatalog {
  rules: RiskRuleInfo[];
  customRule: CustomRuleReason;
}

/** 「测试命令」带上的设置草稿：还没保存的规则也要能测出结果。 */
export interface CheckCommandDraft {
  riskRuleOverrides?: Record<string, RiskRuleOverride>;
  customRiskRules?: CustomRiskRule[];
  customProtectedPaths?: string[];
  agentModeSettings?: AgentModeSettings;
}

// Plan / Todolist types

export type PlanItemStatus = 'pending' | 'in_progress' | 'completed' | 'failed' | 'skipped';

export interface PlanItem {
  id: string;
  title: string;
  status: PlanItemStatus;
  error?: string | null;
}

export interface AgentTaskPlan {
  taskId: string;
  items: PlanItem[];
  /** 整个任务的预期结果，不参与步骤进度统计。 */
  acceptanceCriteria?: string[];
  currentIndex: number;
  /** 下一个新增 item 的序号（后端持久化字段，前端可选） */
  nextItemSeq?: number;
  /** 反思提醒是否已触发（后端持久化字段，前端可选） */
  reflectionReminded?: boolean;
}

/** 撤回消息后后端返回：消息截断 + 可选 plan 调整 */
export interface TruncateConversationResult {
  deletedMessages: number;
  /** true：已按快照恢复或清空；false：旧数据无快照，plan 未动 */
  planAdjusted: boolean;
  plan: AgentTaskPlan | null;
  planTaskId: string | null;
}

export type PlanStreamEvent = Pick<AgentTaskPlan, 'items' | 'acceptanceCriteria'> & (
  | { type: 'plan-created'; currentIndex?: number }
  | { type: 'plan-item-started'; itemId: string; title: string; index: number; total: number; currentIndex: number }
  | { type: 'plan-item-completed'; itemId: string; title: string; index: number; total: number; currentIndex: number }
  | { type: 'plan-item-failed'; itemId: string; title: string; error: string; index: number; total: number; currentIndex: number }
  | { type: 'plan-item-skipped'; itemId: string; title: string; index: number; total: number; currentIndex: number }
  | { type: 'plan-completed'; completed: number; total: number; failed: number; currentIndex: number }
  | { type: 'plan-edited'; ops: unknown[]; currentIndex: number }
);

// File manager types

export type FileType = 'file' | 'directory' | 'symlink' | 'pipe' | 'socket' | 'block' | 'character' | 'unknown';

export interface FileEntry {
  name: string;
  path: string;
  type: FileType;
  size: number;
  permissions: string;
  owner: string;
  group: string;
  modifiedAt: string;
  isHidden: boolean;
  linkTarget?: string;
}

export interface SftpFileEntry {
  name: string;
  is_dir: boolean;
  is_file: boolean;
  is_symlink: boolean;
  size: number;
  mode: number;
  /** 服务端没有返回大小时，size 为兼容旧接口保留的占位数值。 */
  size_unknown?: boolean;
  /** SFTP 修改时间，单位为秒；服务端未提供时省略。 */
  mtime?: number;
}

// Skill types

/** 附属资源文件（目前只收 .md，相对 skill 根的路径）。 */
export interface SkillResource {
  path: string;
  content: string;
}

export interface ParsedSkill {
  name: string;
  description: string;
  prompt: string;
  /** 附属 .md 资源；无资源时后端不返回该字段 */
  resources?: SkillResource[];
}

export interface Skill {
  id: string;
  name: string;
  description: string;
  prompt: string;
  /** 附属 .md 资源；旧数据/无资源时为 undefined */
  resources?: SkillResource[];
  enabled: boolean;
  /** 手动排序位置（仅用户 skill；内置 skill 置顶展示，不参与排序） */
  position: number;
  createdAt: string;
  updatedAt: string;
}

/** 从 GitHub 仓库里发现的一个 skill（多选列表项）。 */
export interface DiscoveredSkill {
  /** 相对仓库根的目录（如 `skills`） */
  subpath: string;
  name: string;
  description: string;
  resourceCount: number;
}

export interface SkillDiscovery {
  /** `owner/repo` */
  repo: string;
  skills: DiscoveredSkill[];
}

// ──────────── Background Jobs (Job 体系) ────────────
// 后端统一由 command_exec::CommandExecutionManager 管理（submit_background），
// 事件载荷 job://started / job://updated 与 job_list / job_kill 返回 JobInfo。

/**
 * 作业状态。`interrupted` = 上一次应用运行时派发、应用退出时还没结束的作业
 * （从台账恢复出来的记录）：这侧的通道随进程关闭了，之后的输出读不到，
 * 远端进程是否还在跑未知。与 `killed` 的区别是没有人终止过它。
 */
export type JobStatus = 'running' | 'completed' | 'killed' | 'failed' | 'interrupted';

export interface JobInfo {
  jobId: string;
  sessionId: string;
  taskId?: string | null;
  /** 归属对话（子 agent 派发的作业记在父对话名下）；老记录可能缺省。 */
  ownerConversationId?: string | null;
  description: string;
  command: string;
  status: JobStatus;
  /** 结算细节：退出事实（`exit code: 3` / `signal: KILL`）、失败原因等。 */
  detail?: string | null;
  startedAtMillis: number;
  /** 中断发生在应用退出那一刻，没人来得及记结束时间 → 可能缺省。 */
  finishedAtMillis?: number | null;
  totalOutputBytes: number;
}

export interface JobOutputResult {
  jobId: string;
  delta: string;
  offset: number;
  status: JobStatus;
  /**
   * 终止来源（仅 killed / interrupted / 断连结算时有值）：user=界面手动终止，
   * agent=Agent job_kill，task=任务停止级联，disconnected=会话断开，
   * runtime_restart=应用退出（不是谁终止的，没人发过信号）。
   * 旧数据/未知来源为 null/缺省，展示层保持中性文案。
   */
  cancelReason?: 'user' | 'agent' | 'task' | 'disconnected' | 'runtime_restart' | null;
  /** 结算细节（退出码 / 信号 / 失败原因）。 */
  detail?: string | null;
  /** 本次回读是否丢了内容（内存窗口滑出且溢出文件不可用）。 */
  lossy?: boolean;
  /**
   * 丢掉的字节数：本次回读里接不上的那段空洞（前缀与尾巴之间缺掉的字节数）。
   * 请求起点本身就落在空洞里时，它等于「请求起点到本次文本起点」的距离。
   * `lossy=false` 时恒为 0。
   */
  skippedBytes?: number;
  /** 完整输出的落点（本机应用私有目录），仅确实写下过内容时有值。 */
  spillPath?: string | null;
}

/** 启动快照数据包契约（与后端 app_get_bootstrap 对齐） */
export interface AppBootstrapData {
  settings: AppSettings;
  hasApiKey: boolean;
  hasWebSearchApiKey: boolean;
  /** 密钥链里是否已有 Tavily 搜索 Key（留空 = 走官方 keyless）。必填。 */
  hasTavilySearchApiKey: boolean;
  /** 密钥链里是否已有 Keenable 搜索 Key。必填。 */
  hasKeenableSearchApiKey: boolean;
  /**
   * 密钥链里是否已有 DeepSeek 工具类 API Key（网页搜索 + 网页获取共用）。
   * 与 `hasJevApiKey` 同理必填：启动快照是本会话读到真值的唯一路径。
   */
  hasDeepseekToolsApiKey: boolean;
  /** 密钥链里是否已有「自定义搜索 API」的 Key（可为空：自建服务常不鉴权）。同样必填。 */
  hasCustomSearchApiKey: boolean;
  /** 密钥链里是否已有「自定义网页获取」的 Key（可为空）。同样必填。 */
  hasCustomFetchApiKey: boolean;
  /** 密钥链里是否已有「Tavily 网页获取」的 Key（留空时沿用 Tavily 搜索的 Key）。同样必填。 */
  hasTavilyFetchApiKey: boolean;
  /**
   * 密钥链里是否已有 TypeSafe（Jev）API Key。
   *
   * 必须由后端在启动快照里发出：`hydrateFromBootstrap` 会把 `loaded` 置真、`load()`
   * 随即短路，所以本会话内没有别的路径能读到真值。声明成必填是刻意的——后端漏发
   * 会变成编译错误，而不是静默显示「还没配 Key」并藏起清除按钮。
   */
  hasJevApiKey: boolean;
  /** 各渠道密钥是否存在（多渠道模型服务）。 */
  channelKeyStatus?: ChannelKeyStatus[];
  settingsWarning?: string | null;
  connections: SavedConnection[];
  skills: Skill[];
}


// ───── 跨设备同步（后端契约见 scratch/sync/phase1-spec.md 4.9） ─────

/** 同步存储位置：WebDAV（坚果云等）或用户自己的某台已保存服务器（SFTP）。 */
export type SyncStorageConfig =
  | { kind: 'webDav'; url: string; username: string; root: string }
  | { kind: 'sftp'; connectionId: string; root: string };

/**
 * 同步状态机的对外形态。
 * - `needsUpgrade`：云端有本机版本读不懂的新格式数据，本机暂停推进，升级应用后自动恢复；
 * - `needsConfirm`：本机一次删除了很多条目，等用户确认要不要同步给其它设备。
 */
export type SyncState = 'off' | 'idle' | 'syncing' | 'error' | 'needsUpgrade' | 'needsConfirm';

/** 三档开关：每台设备自己的。配置档恒为开（一期行为）。 */
export interface TierSwitches {
  config: boolean;
  conversation: boolean;
  secret: boolean;
}

/** 一条同步流的进度（首次开启时「正在同步对话 N / M」）。 */
export interface StreamProgress {
  done: number;
  total: number;
  label: string;
  /** 可选：实际接收的密文字节数；旧版本 / 无总量时缺省。 */
  bytesDone?: number;
  bytesTotal?: number;
}

/** 一条同步流的状态（`sync_status` 的 `streams`）。 */
export interface StreamStatus {
  /** `"config"` / `"conv"` / `"sec"`。 */
  key: string;
  /** 它属于哪一档：`"config"` / `"conversation"` / `"secret"`。 */
  tier: string;
  /** 待上传的段数（配置流按 op 数）。 */
  pending: number;
  /** 这一轮这条流失败的原因（成功时清空）。 */
  lastError: string | null;
  progress: StreamProgress | null;
}

export interface SyncStatus {
  enabled: boolean;
  state: SyncState;
  /** 本轮当前阶段与开始时间。中途打开设置也能看到已等待多久。 */
  activity?: {
    phase: 'preparing' | 'uploading' | 'checking' | 'downloading' | 'applying';
    startedAtMs: number;
  };
  lastSyncAt: string | null;
  lastError: string | null;
  pendingCount: number;
  deviceId: string | null;
  deviceName: string | null;
  storage: SyncStorageConfig | null;
  /** 本机已收到 SSH 监听就绪确认。旧后端没有此字段时按定时检查展示。 */
  remoteListening?: boolean;
  /** 等待确认的大量删除：每个同步源删了多少条。 */
  held: { source: string; count: number }[] | null;
  /** 本机三档开关。 */
  tiers: TierSwitches;
  /** 每条流的状态（配置 / 对话 / 机密）。 */
  streams: StreamStatus[];
}

export interface SyncDevice {
  id: string;
  name: string;
  platform: 'desktop' | 'android';
  appVersion: string;
  lastSeenAt: string;
  isSelf: boolean;
  /** 对方开了哪几档（从它的文件头读；老版本写的文件头 = 只有配置档）。 */
  tiers: TierSwitches;
}

/** 一类机密的规模（只有名称与数量，绝无值）。 */
export interface SecretGroupEstimate {
  label: string;
  count: number;
  names: string[];
}

/** 某一档的规模估算（`sync_tier_estimate`）。 */
export interface TierEstimate {
  tier: string;
  /** 对话与记忆：会话数、图片数、大致字节数。 */
  conversations: number;
  images: number;
  totalBytes: number;
  /** 机密：按类别汇总。 */
  secretGroups: SecretGroupEstimate[];
}

export interface SyncHistoryEntry {
  id: string;
  at: string;
  deviceName: string;
  source: string;
  path: string;
  /** 值是对象 / 长文本时后端只给摘要。 */
  oldValue: string | null;
  newValue: string | null;
  kind: 'change' | 'warning';
  undone: boolean;
  /**
   * 后端生成的人话说明，例如「连接『生产服务器』的主机地址」「设置 · 终端字号」。
   * 警告条的正文也在这里。界面优先显示它，没有时才回落到前端按路径猜的中文。
   *
   * 可选：这个字段加进来之前写下的历史记录没有它。
   */
  label?: string;
}

/** `sync_create` 的返回：恢复密钥与同步码都是机密，只在向导里展示一次，不进任何全局状态。 */
export interface SyncCreateResult {
  recoveryKey: string;
  syncCode: string;
}

/**
 * `sync-data-applied` 事件：别的设备的改动落到了本机的哪个同步源。
 *
 * `source` 一期取值 `settings` / `connections` / `quickCommands` / `skills` / `mcpServers` /
 * `knownHosts`，二期新增 `conversations` / `memory`，三期新增 `secrets`。
 */
export interface SyncDataAppliedPayload {
  source: string;
  /** 对话流落地后变化了的会话 id（其它 source 为空）。 */
  conversationIds?: string[];
}
