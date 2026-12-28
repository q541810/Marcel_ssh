import type { LinuxEndpoint, PeerEndpoint } from "@/lib/transferStatus";
import { invoke } from "@tauri-apps/api/core";

export const sshRespondCredential = (interactionId: string, password: string | null) =>
  invoke<void>('ssh_respond_credential', { interactionId, password });
import { isDebugSession } from "@/lib/debugServer";
import {
  POSIX_INTERFACES_COMMAND,
  POSIX_LISTEN_COMMAND,
  POSIX_NETWORK_COMMAND,
  POSIX_PROCESS_COMMAND,
  POSIX_UNAME_COMMAND,
  WINDOWS_NETWORK_COMMAND,
  WINDOWS_PROBE_COMMAND,
  WINDOWS_PROBE_MARKER,
  WINDOWS_PROCESS_COMMAND,
  parsePosixInterfaces,
  parsePosixNetworkOutput,
  parsePosixProcessOutput,
  parseWindowsKillFailure,
  parseWindowsNetworkOutput,
  parseWindowsProcessOutput,
  classifyRemotePlatform,
  windowsKillCommand,
  type RemoteNetworkSnapshot,
  type RemoteProcessInfo,
  type RemoteSocketInfo,
} from "./remoteSystem";
import { getErrorMessage } from "./errors";
import type { HistorySnapshot } from "./historySnapshot";
import { MESSAGE_PAGE_SIZE } from "./messagePaging";
import type {
  ActiveMessagesResult,
  MessageWindowResult,
  AppBootstrapData,
  ConnectionConfig,
  SshTarget,
  SavedConnection,
  StoredKeyMeta,
  KeyOriginStatus,
  AppSettings,
  AgentModeSettings,
  ApprovalOverview,
  AgentConversation,
  OrphanConversationGroup,
  JoinStrategy,
  StoredMessage,
  UserInputMetadata,
  ConversationSearchResult,
  AgentTaskPlan,
  Skill,
  QuickCommand,
  QuickCommandInput,
  QuickCommandPatch,
  McpServer,
  McpServerInput,
  McpServerListResponse,
  McpTool,
  McpHttpRuntimeInfo,
  McpClientConfig,
  McpServerDefaults,
  UpdateCheckResult,
  UpdateState,
  UpdateCapabilities,
  ParsedSkill,
  SkillResource,
  SkillDiscovery,
  CommandCheckResult,
  CheckCommandDraft,
  RiskRuleCatalog,
  SftpFileEntry,
  ModelInfo,
  ChannelKeyStatus,
  PluginManifest,
  PluginHttpRequest,
  PluginHttpResponse,
  ReloadDiff,
  MarketIndex,
  MarketDetail,
  PluginInstallResult,
  TruncateConversationResult,
  JobInfo,
  RemotePlatform,
  SyncCreateResult,
  SyncDevice,
  SyncHistoryEntry,
  SyncStatus,
  SyncStorageConfig,
  TierEstimate,
} from "./types";

// SSH commands

export type LinuxShare = { name: string; path: string; writable: boolean };
export type LinuxShareMode = "off" | "read" | "write";
export type LinuxEnvironment = {
  id: string;
  name: string;
  phase: "stopped" | "running" | "creating" | "restoring" | "backingUp" | "deleting" | "stopping" | "failed" | "interrupted";
  message?: string;
  bytes?: number;
  sharing?: { enabled: boolean; folders: LinuxShare[] };
  phoneMounted?: boolean;
  mountPaths?: string[];
};

export type LinuxRuntime = {
  state: "missing" | "ready" | "untrusted" | "unsupported" | "runtimeUpdate" | "hostUpdate" | "unreachable";
  issue?: string;
  canActivate?: boolean;
  hasPhoneFolders?: boolean;
  version?: string;
  code?: number;
  protocol?: number;
  abi?: string;
  capabilities?: string[];
  busy?: boolean;
  defaultId?: string;
  changedId?: string;
  measuring?: string[];
  environments?: LinuxEnvironment[];
};

export type LinuxControl =
  | { action: "status" | "activate" | "uninstall" }
  | { action: "create"; name: string }
  | { action: "restore"; name: string; uri: string }
  | { action: "rename"; id: string; name: string }
  | { action: "viewFile"; id: string; path: string }
  | { action: "showDocuments" | "phoneMount"; id: string; enabled: boolean }
  | { action: "shareFolder"; id: string; path: string; name: string; mode: LinuxShareMode }
  | { action: "default" | "stop" | "delete" | "measure"; id: string }
  | { action: "backup"; id: string; uri: string };

export function linuxControl(request: LinuxControl) {
  return invoke<LinuxRuntime>("linux_control", { request });
}

export type PhoneFolder = { id: string; name: string; available: boolean; writable: boolean };
export type PhoneEntry = { id: string; name: string; directory: boolean; size?: number };
export type PhoneFile = { name: string; uri: string };
type PhoneLocation = { id: string; entry?: string };
type PhoneRequests = {
  list: { op: "list" };
  add: { op: "add"; writable: boolean };
  forget: { op: "forget"; id: string };
  children: { op: "children" } & PhoneLocation;
  view: { op: "view"; id: string; entry: string };
  select: { op: "select"; id: string; entry: string };
  create: { op: "create"; name: string } & PhoneLocation;
};
type PhoneReplies = {
  list: { folders: PhoneFolder[] };
  add: { cancelled: true } | { folder: PhoneFolder };
  forget: void;
  children: { entries: PhoneEntry[]; writable: boolean };
  view: void;
  select: PhoneFile;
  create: PhoneFile;
};
export function phoneFolders<Request extends PhoneRequests[keyof PhoneRequests]>(request: Request) {
  return invoke<PhoneReplies[Request["op"]]>("linux_phone_folders", { request });
}

export type LinuxPackage = {
  phase: "idle" | "checking" | "current" | "available" | "unpublished" | "downloading" | "paused" | "verifying" | "ready" | "failed";
  total?: number;
  downloaded?: number;
  version?: string;
  code?: number;
  message?: string;
};
export type LinuxPackageAction = "status" | "check" | "download" | "pause" | "install" | "import";
export function linuxPackage(action: LinuxPackageAction, uri?: string) {
  return invoke<LinuxPackage>("linux_package", { action, uri });
}

export function linuxConnect(id: string, sessionId?: string) {
  return invoke<string>("linux_connect", { id, sessionId });
}

export interface ConnectedSshSession {
  sessionId: string;
  target: SshTarget;
}

export async function sshConnect(config: ConnectionConfig): Promise<ConnectedSshSession> {
  return invoke<ConnectedSshSession>("ssh_connect", { config });
}

export async function sshDisconnect(sessionId: string): Promise<void> {
  return invoke("ssh_disconnect", { sessionId });
}

export async function sshSendInput(
  sessionId: string,
  data: string,
): Promise<void> {
  if (isDebugSession(sessionId)) return;
  return invoke("ssh_send_input", { sessionId, data });
}

export function sshTerminalReady(sessionId: string): Promise<void> {
  return invoke("ssh_terminal_ready", { sessionId });
}

export async function sshResize(
  sessionId: string,
  cols: number,
  rows: number,
): Promise<void> {
  if (isDebugSession(sessionId)) return;
  return invoke("ssh_resize", { sessionId, cols, rows });
}

export async function sshListSessions(): Promise<string[]> {
  return invoke<string[]>("ssh_list_sessions");
}

export async function sshExec(
  sessionId: string,
  command: string,
  interactiveSudo = false,
): Promise<string> {
  return invoke<string>("ssh_exec", { sessionId, command, interactiveSudo });
}

/**
 * Share the in-flight probe between setup and the process/network panels.
 * Reconnect can reuse an id; forgetRemoteOs invalidates the previous promise.
 */
const remoteOsCache = new Map<string, Promise<RemotePlatform | null>>();

/**
 * Detect the remote platform.
 *
 * `uname -s` goes first: most hosts are POSIX, so they cost one round trip and
 * leave no "powershell.exe: command not found" in the server's logs. Only when
 * it yields nothing recognisable (cmd.exe / PowerShell have no `uname`) is the
 * tiny PowerShell marker tried; Windows OpenSSH always has PowerShell 5.1.
 * Returning null is deliberate: a restricted shell or forced command must not
 * be mislabeled.
 */
export function detectRemoteOs(
  sessionId: string,
): Promise<RemotePlatform | null> {
  const cached = remoteOsCache.get(sessionId);
  if (cached) return cached;

  const pending: Promise<RemotePlatform | null> = invoke<string>("ssh_exec", {
    sessionId,
    command: POSIX_UNAME_COMMAND,
  })
    .then(async (uname) => {
      if (remoteOsCache.get(sessionId) !== pending) return null;
      const posix = classifyRemotePlatform(uname);
      if (posix) return posix;
      const output = await invoke<string>("ssh_exec", {
        sessionId,
        command: WINDOWS_PROBE_COMMAND,
      });
      return output.includes(WINDOWS_PROBE_MARKER) ? ("windows" as const) : null;
    })
    .then((platform) => {
      if (remoteOsCache.get(sessionId) !== pending) return null;
      if (platform === null) remoteOsCache.delete(sessionId);
      return platform;
    })
    .catch((error) => {
      if (remoteOsCache.get(sessionId) === pending) remoteOsCache.delete(sessionId);
      throw error;
    });

  remoteOsCache.set(sessionId, pending);
  return pending;
}

/** Drop the cached probe result when a session is closed or re-established. */
export function forgetRemoteOs(sessionId: string): void {
  remoteOsCache.delete(sessionId);
}

// 平台探测可能跨过切换/重连，真正提交命令前再核对一次面板快照。
function checkPanelSnapshot(isCurrent?: () => boolean) {
  if (isCurrent && !isCurrent()) throw new Error("会话或面板数据已更新");
}

/**
 * Read the process table for either a POSIX host or a Windows OpenSSH host.
 *
 * Windows OpenSSH runs remote commands through cmd.exe by default. PowerShell
 * is invoked explicitly and emits JSON, avoiding fragile parsing of localized
 * `tasklist` output. On POSIX hosts the existing `ps` command is retained.
 */
export async function sshListProcesses(
  sessionId: string,
  isCurrent?: () => boolean,
): Promise<RemoteProcessInfo[]> {
  const os = await detectRemoteOs(sessionId);
  checkPanelSnapshot(isCurrent);
  if (os === "windows") {
    const output = await sshExec(sessionId, WINDOWS_PROCESS_COMMAND);
    const parsed = parseWindowsProcessOutput(output);
    if (parsed === null) {
      throw new Error("Windows 进程数据读取失败，请确认服务器已安装 PowerShell 5.1 或更高版本");
    }
    return parsed;
  }

  const output = await sshExec(sessionId, POSIX_PROCESS_COMMAND);
  return parsePosixProcessOutput(output);
}

/**
 * Read listening sockets, active TCP connections, and network interfaces.
 *
 * Windows uses the built-in `netstat -ano` table (fast and available on older
 * Server editions) and enriches it with PowerShell process/adapter metadata.
 */
export async function sshListNetwork(
  sessionId: string,
  isCurrent?: () => boolean,
): Promise<RemoteNetworkSnapshot> {
  const os = await detectRemoteOs(sessionId);
  checkPanelSnapshot(isCurrent);
  if (os === "windows") {
    const output = await sshExec(sessionId, WINDOWS_NETWORK_COMMAND);
    const parsed = parseWindowsNetworkOutput(output);
    if (parsed === null) {
      throw new Error("Windows 网络数据读取失败，请确认服务器已启用 PowerShell 与网络适配器命令");
    }
    return parsed;
  }

  const [networkOutput, interfacesOutput] = await Promise.all([
    sshExec(sessionId, POSIX_NETWORK_COMMAND),
    sshExec(sessionId, POSIX_INTERFACES_COMMAND).catch(() => ""),
  ]);
  return {
    sockets: parsePosixNetworkOutput(networkOutput),
    interfaces: parsePosixInterfaces(interfacesOutput),
  };
}

/** 服务器上正在监听的 TCP 端口（端口转发的“发现服务”）。Windows 复用完整网络快照。 */
export async function sshListListeners(
  sessionId: string,
): Promise<RemoteSocketInfo[]> {
  if (isDebugSession(sessionId)) return [];
  const os = await detectRemoteOs(sessionId);
  if (os === "windows") return (await sshListNetwork(sessionId)).sockets;
  return parsePosixNetworkOutput(await sshExec(sessionId, POSIX_LISTEN_COMMAND));
}

// Port forward（本地端口转发，`ssh -L`）

export interface PortForwardInfo {
  id: string;
  sessionId: string;
  remoteHost: string;
  remotePort: number;
  localPort: number;
  sessionOnline: boolean;
  activeConnections: number;
  totalConnections: number;
  lastError: string | null;
}

export async function portForwardStart(
  sessionId: string,
  remoteHost: string,
  remotePort: number,
  localPort?: number,
): Promise<PortForwardInfo> {
  return invoke<PortForwardInfo>("port_forward_start", {
    sessionId,
    remoteHost,
    remotePort,
    localPort: localPort ?? null,
  });
}

export async function portForwardStop(forwardId: string): Promise<void> {
  return invoke("port_forward_stop", { forwardId });
}

export async function portForwardList(
  sessionId: string,
): Promise<PortForwardInfo[]> {
  if (isDebugSession(sessionId)) return [];
  return invoke<PortForwardInfo[]>("port_forward_list", { sessionId });
}

/** 记住一条转发的备注 / 置顶（跟着保存的连接走）；空备注且不置顶 = 删除这条记录。 */
export async function portForwardNoteSet(
  connectionId: string,
  remoteHost: string,
  remotePort: number,
  note: string,
  pinned: boolean,
): Promise<void> {
  return invoke("port_forward_note_set", {
    connectionId,
    remoteHost,
    remotePort,
    note,
    pinned,
  });
}

/**
 * Terminate a process inside a user-triggered panel action.
 *
 * Keep the command constructed here rather than interpolating from React:
 * a malformed PID is rejected before reaching the remote shell.
 */
export async function sshTerminateProcess(
  sessionId: string,
  pid: string | number,
  isCurrent?: () => boolean,
): Promise<void> {
  const os = await detectRemoteOs(sessionId);
  checkPanelSnapshot(isCurrent);
  if (os === "windows") {
    const command = windowsKillCommand(pid);
    if (!command) throw new Error("无效的进程 PID");
    const failure = parseWindowsKillFailure(await sshExec(sessionId, command));
    if (failure !== null) throw new Error(failure);
    return;
  }

  const rawPid = String(pid).trim();
  if (!/^\d+$/.test(rawPid)) throw new Error("无效的进程 PID");
  await sshExec(sessionId, `kill -TERM ${rawPid}`);
}

// Agent commands

export async function agentStartTask(
  sessionId: string,
  prompt: string,
  mode: string,
  conversationId: string,
  historySnapshot: HistorySnapshot,
  taskId?: string,
  modelId?: string | null,
  /**
   * 这一轮 prompt 的来源：省略 = 用户自己打的字；`"job_notice"` = 后台作业的
   * 结算告知（自动继续）。决定这条消息在会话里的身份与「算不算用户输入」。
   */
  origin?: 'job_notice',
  userInput?: UserInputMetadata,
): Promise<string> {
  // 已冻结的本轮输入包含附件全文。仅当快照尾部与当前输入完全一致时共用这一份。
  // 展示元数据仍原样传给落库入口，失败重试和旧调用方仍可使用独立 prompt。
  const entries = historySnapshot.entries;
  const current = entries[entries.length - 2];
  const pending = entries[entries.length - 1];
  const reusePrompt = !origin && prompt.length > 0
    && current?.kind === "transient" && current.message.role === "user"
    && !current.message.isLoading && current.message.dbId == null && current.message.content === prompt
    && pending?.kind === "transient" && pending.message.role === "assistant" && pending.message.isLoading;
  return invoke<string>("agent_start_task", {
    sessionId,
    prompt: reusePrompt ? null : prompt,
    mode,
    conversationId,
    historySnapshot,
    taskId,
    modelId: modelId ?? null,
    origin: origin ?? null,
    userInput: userInput ?? null,
  });
}

/** 设置会话级模型记忆（**仅内存**，后端 AppState.session_models）。
 *  llmRegistry 模型条目 id；null/空 = 清除本会话记忆，回落全局最近使用。 */
export async function agentSetSessionModel(
  conversationId: string,
  modelId: string | null,
): Promise<void> {
  return invoke("agent_set_session_model", {
    conversationId,
    modelId: modelId ?? null,
  });
}

/** 读取会话级模型记忆（内存）。null = 无记忆，跟随全局最近使用。 */
export async function agentGetSessionModel(
  conversationId: string,
): Promise<string | null> {
  return invoke<string | null>("agent_get_session_model", {
    conversationId,
  });
}

/** 设置会话级思考强度记忆（内存 + 落盘：后端 session_efforts +
 *  conversations.efforts_json，**重启后记住**）。
 *  `modelId` = 档位归属的模型 id（传当前生效模型）；档位按「会话 × 模型」
 *  双维记忆，切到别的模型互不污染。reasoningEffort 档位字符串
 *  （low/medium/high/max 等）；null/空 = 清除该 (会话, 模型) 的记忆。 */
export async function agentSetSessionEffort(
  conversationId: string,
  modelId: string,
  reasoningEffort: string | null,
): Promise<void> {
  return invoke("agent_set_session_effort", {
    conversationId,
    modelId,
    reasoningEffort: reasoningEffort ?? null,
  });
}

/** 读取会话级思考强度记忆（内存）。`modelId` 无记忆 → null = 跟随模型默认。 */
export async function agentGetSessionEffort(
  conversationId: string,
  modelId: string,
): Promise<string | null> {
  return invoke<string | null>("agent_get_session_effort", {
    conversationId,
    modelId,
  });
}

/** Save compressed images for a user message; returns relative paths under images/. */
export async function agentSaveMessageImages(
  conversationId: string,
  messageId: string,
  imagesBase64: string[],
): Promise<string[]> {
  return invoke<string[]>("agent_save_message_images", {
    conversationId,
    messageId,
    imagesBase64,
  });
}

/** Persist a user message when start_task failed after images were saved. */
export async function agentSaveUserMessage(
  conversationId: string,
  content: string,
  timestamp: string,
  imagePaths?: string[],
  userInput?: UserInputMetadata,
): Promise<void> {
  return invoke("agent_save_user_message", {
    conversationId,
    content,
    timestamp,
    imagePaths: imagePaths ?? null,
    userInput: userInput ?? null,
  });
}

/** Resolve absolute path for asset protocol display. */
export async function agentResolveImagePath(
  relativePath: string,
): Promise<string> {
  return invoke<string>("agent_resolve_image_path", { relativePath });
}

/** Read a persisted message image as data URL (rollback restore). */
export async function agentReadMessageImage(
  relativePath: string,
): Promise<string> {
  return invoke<string>("agent_read_message_image", { relativePath });
}

/** Delete a single persisted message image (idempotent). */
export async function agentDeleteMessageImage(
  relativePath: string,
): Promise<void> {
  return invoke("agent_delete_message_image", { relativePath });
}

/** 读取本地文件用于附件导入（普通路径 / Android SAF content:// URI）。 */
export interface LocalFilePayload {
  name: string;
  base64: string;
  size: number;
}

export async function agentReadLocalFile(
  path: string,
): Promise<LocalFilePayload> {
  return invoke<LocalFilePayload>("agent_read_local_file", { path });
}

/**
 * 仅查询本地文件展示名（不读内容）。
 *
 * 用途：前端在「按扩展名/文件名分拣图片/文本附件」之前调用，拿到真实文件名。
 * Android SAF content:// URI 必须经 ContentResolver 查 DISPLAY_NAME，
 * 简单按 `/` 切最后一段只能拿到 document id（无扩展名），会把 .jpg 当成文本塞进输入框 → 乱码。
 * 桌面普通路径走 Path::file_name 兜底，行为不变。
 */
export async function agentGetLocalFileName(path: string): Promise<string> {
  return invoke<string>("agent_get_local_file_name", { path });
}

export interface ClipboardPath {
  name: string;
  path: string;
  isDirectory: boolean;
}

export async function agentClipboardPaths(): Promise<ClipboardPath[]> {
  return invoke<ClipboardPath[]>("agent_clipboard_paths");
}

export function agentRequestInterjection(input: {
  taskId: string;
  conversationId: string;
  requestId: string;
  prompt: string;
  userInput?: UserInputMetadata;
  imagesBase64: string[];
}): Promise<boolean> {
  return invoke<boolean>("agent_request_interjection", input);
}

export function agentChangeInterjection(taskId: string, requestId: string, force: boolean): Promise<boolean> {
  return invoke<boolean>("agent_change_interjection", { taskId, requestId, force });
}

export async function agentStopTask(taskId: string): Promise<void> {
  return invoke("agent_stop_task", { taskId });
}

/** 手动压缩上下文的结果。 */
export interface AgentCompactResult {
  compacted: boolean;
  summary: string | null;
  shadowedMessages: number;
  shadowedTokens: number;
  /** 被压区间末条消息的 DB row id（统一 id 指针，前端按 dbId 定位插卡）。 */
  tailDbId: string | null;
  reason: string | null;
  /** 是否已进入摘要阶段（false=未开始就跳过，前端不留痕；true=摘要已跑但失败） */
  attempted: boolean;
}

/** 手动压缩指定会话的上下文（命令面板「压缩上下文」）。
 *  historySnapshot 只携带当前消息事实，由后端按与 agent_start_task 相同规则投影；
 *  taskId 由前端生成，作为 `agent://stream/{taskId}` 事件通道（压缩事件
 *  实时转发，前端复用 attachStreamListener 显示卡片）。 */
export async function agentCompactConversation(
  conversationId: string,
  historySnapshot: HistorySnapshot,
  taskId: string,
): Promise<AgentCompactResult> {
  return invoke<AgentCompactResult>("agent_compact_conversation", {
    conversationId,
    taskId,
    historySnapshot,
  });
}

/** 取消该会话正在跑的手动压缩（压缩中的「取消压缩」按钮）。
 *
 *  返回「确实取消了一次在册压缩」：false 只说明这次点晚了（事件已到、命令已
 *  返回），不是错误。取消后后端会发 `Skipped{attempted:true}`，进行中的卡片转成
 *  「上下文压缩未完成：已取消」，原文与库都不动。 */
export async function agentCancelCompaction(conversationId: string): Promise<boolean> {
  return invoke<boolean>("agent_cancel_compaction", { conversationId });
}

export async function agentApproveOperation(
  taskId: string,
  operationId: string,
): Promise<void> {
  return invoke("agent_approve_operation", { taskId, operationId });
}

/// 拒绝一次待审批的操作。`reason` 可选，会原样转达给模型 —— 不说理由时模型
/// 只知道"被拒了"，于是换个写法再试，用户被迫反复拒绝。
export async function agentRejectOperation(
  taskId: string,
  operationId: string,
  reason?: string,
): Promise<void> {
  return invoke("agent_reject_operation", { taskId, operationId, reason: reason ?? null });
}

export async function agentAnswerQuestion(
  taskId: string,
  questionId: string,
  answers: { selected: string[]; custom: string }[],
): Promise<void> {
  return invoke("agent_answer_question", { taskId, questionId, answers });
}

// Conversation management commands

export async function agentCreateConversation(
  sessionId: string,
  title?: string,
  modelId?: string | null,
): Promise<string> {
  return invoke<string>("agent_create_conversation", { sessionId, title, modelId });
}

export async function agentRenameConversation(
  conversationId: string,
  title: string,
): Promise<void> {
  return invoke("agent_rename_conversation", { conversationId, title });
}

/** 置顶/取消置顶会话（只改列表视图元数据，后端不动 updatedAt）。 */
export async function agentSetConversationPinned(
  conversationId: string,
  pinned: boolean,
): Promise<void> {
  return invoke("agent_set_conversation_pinned", { conversationId, pinned });
}

/**
 * 分叉会话：把 `anchorMessageId` 所在回合（缺省 = 整个会话）之前的历史复制成一条独立的新会话。
 * 来源不受影响；返回新会话的元数据（`forkedFromId` 指向来源）。
 */
export async function agentForkConversation(
  conversationId: string,
  anchorMessageId?: string | null,
  anchorTurnStartedAt?: string | null,
  title?: string,
): Promise<AgentConversation> {
  return invoke<AgentConversation>("agent_fork_conversation", {
    conversationId,
    anchorMessageId: anchorMessageId ?? null,
    anchorTurnStartedAt: anchorTurnStartedAt ?? null,
    title: title ?? null,
  });
}

export async function agentListConversations(
  sessionId: string,
): Promise<AgentConversation[]> {
  return invoke<AgentConversation[]>("agent_list_conversations", { sessionId });
}

export async function agentGetConversation(
  conversationId: string,
): Promise<AgentConversation> {
  return invoke<AgentConversation>("agent_get_conversation", {
    conversationId,
  });
}

export async function agentListConversationsByConnection(
  connectionId: string,
  withPreview = false,
): Promise<AgentConversation[]> {
  return invoke<AgentConversation[]>("agent_list_conversations_by_connection", {
    connectionId,
    withPreview,
  });
}

export async function agentSearchConversations(
  keyword: string,
  connectionId?: string,
  includeArchived?: boolean,
  options?: { conversationId?: string; from?: string; until?: string; offset?: number; limit?: number },
): Promise<ConversationSearchResult[]> {
  return invoke<ConversationSearchResult[]>("agent_search_conversations", {
    keyword,
    connectionId: connectionId ?? null,
    includeArchived: includeArchived ?? false,
    options,
  });
}

export async function agentLoadConversation(
  conversationId: string,
): Promise<StoredMessage[]> {
  return invoke<StoredMessage[]>("agent_load_conversation", { conversationId });
}

/** 界面首次展示：只读取活跃段末尾一页。 */
export async function agentLoadActiveMessages(
  conversationId: string,
): Promise<ActiveMessagesResult> {
  return invoke<ActiveMessagesResult>("agent_load_active_messages", {
    conversationId,
    tailLimit: MESSAGE_PAGE_SIZE,
  });
}

/** 发任务 / 压缩前补齐：读取完整活跃段，不经过显示分页。 */
export async function agentLoadFullActiveMessages(
  conversationId: string,
): Promise<ActiveMessagesResult> {
  return invoke<ActiveMessagesResult>("agent_load_active_messages", {
    conversationId,
    tailLimit: null,
  });
}

export async function agentLoadEarlierMessages(
  conversationId: string,
  beforeMessageId: string,
  limit: number,
): Promise<{ messages: StoredMessage[]; hasMore: boolean }> {
  return invoke<{ messages: StoredMessage[]; hasMore: boolean }>(
    "agent_load_earlier_messages",
    { conversationId, beforeMessageId, limit },
  );
}

export async function agentLoadLaterMessages(
  conversationId: string,
  afterMessageId: string,
  limit: number,
): Promise<MessageWindowResult> {
  return invoke<MessageWindowResult>("agent_load_later_messages", {
    conversationId,
    afterMessageId,
    limit,
  });
}

export async function agentLoadMessageWindow(
  conversationId: string,
  anchorMessageId: string,
  beforeLimit = MESSAGE_PAGE_SIZE,
  afterLimit = MESSAGE_PAGE_SIZE,
): Promise<MessageWindowResult> {
  return invoke<MessageWindowResult>("agent_load_message_window", {
    conversationId,
    anchorMessageId,
    beforeLimit,
    afterLimit,
  });
}

export async function agentLoadPlansByConversation(
  conversationId: string,
): Promise<{ taskId: string; plan: AgentTaskPlan; updatedAt: string }[]> {
  return invoke<{ taskId: string; plan: AgentTaskPlan; updatedAt: string }[]>(
    "agent_load_plans_by_conversation",
    { conversationId },
  );
}

/** 归档会话：从默认列表/搜索/回忆里收起，消息与 plan 保留，可恢复。 */
export async function agentArchiveConversation(
  conversationId: string,
): Promise<void> {
  return invoke("agent_archive_conversation", { conversationId });
}

/** 恢复归档会话：回到默认列表的原日期分组。 */
export async function agentUnarchiveConversation(
  conversationId: string,
): Promise<void> {
  return invoke("agent_unarchive_conversation", { conversationId });
}

/** 某连接的归档会话列表（按归档时间倒序）。 */
export async function agentListArchivedConversations(
  connectionId: string,
): Promise<AgentConversation[]> {
  return invoke<AgentConversation[]>("agent_list_archived_conversations", {
    connectionId,
  });
}

/**
 * 清理归档超过 `retentionDays` 天的会话（0 = 永不清理）。
 * 返回实际清理的条数，供启动日志/调试使用。
 */
export async function agentPurgeExpiredArchived(
  retentionDays: number,
): Promise<number> {
  return invoke<number>("agent_purge_expired_archived", { retentionDays });
}

export async function agentDeleteConversation(
  conversationId: string,
): Promise<void> {
  return invoke("agent_delete_conversation", { conversationId });
}

export async function agentTruncateConversation(
  conversationId: string,
  fromTimestamp: string,
): Promise<TruncateConversationResult> {
  return invoke<TruncateConversationResult>("agent_truncate_conversation", {
    conversationId,
    fromTimestamp,
  });
}

export async function agentDeleteConversationsBySession(
  sessionId: string,
): Promise<void> {
  return invoke("agent_delete_conversations_by_session", { sessionId });
}

/** 所有「已删除的服务器」及其名下对话的概况。 */
export async function agentListOrphanConversationGroups(): Promise<
  OrphanConversationGroup[]
> {
  return invoke<OrphanConversationGroup[]>("agent_list_orphan_conversation_groups");
}

/** 一台已删除服务器名下的全部主对话（含归档）。服务器仍存在时后端会拒绝。 */
export async function agentListOrphanConversations(
  connectionId: string,
): Promise<AgentConversation[]> {
  return invoke<AgentConversation[]>("agent_list_orphan_conversations", {
    connectionId,
  });
}

/** 把已删除服务器的对话整体转移到另一台现有服务器，返回转移的条数。 */
export async function agentReassignOrphanConversations(
  fromConnectionId: string,
  toConnectionId: string,
): Promise<number> {
  return invoke<number>("agent_reassign_orphan_conversations", {
    fromConnectionId,
    toConnectionId,
  });
}

/** 彻底删除一台已删除服务器名下的全部对话（不可恢复），返回删掉的条数。 */
export async function agentDeleteOrphanConversations(
  connectionId: string,
): Promise<number> {
  return invoke<number>("agent_delete_orphan_conversations", { connectionId });
}

/**
 * 预演一条命令会被怎么处置。`draft` 带上设置页里还没保存的规则/名单，
 * 缺省则用已保存的设置。
 */
export async function agentCheckCommand(
  command: string,
  mode: "plan" | "agent" | "auto",
  draft?: CheckCommandDraft,
): Promise<CommandCheckResult> {
  return invoke<CommandCheckResult>("agent_check_command", {
    command,
    mode,
    draft: draft ?? null,
  });
}

/**
 * 「什么时候问你」总览表：命令类工具在当前审批设置下，每一档 × 每个模式会怎样。
 * `draft` 是设置页里还没保存的审批设置，缺省用已保存的。
 */
export async function agentApprovalOverview(
  draft?: AgentModeSettings,
): Promise<ApprovalOverview> {
  return invoke<ApprovalOverview>("agent_approval_overview", {
    draft: draft ?? null,
  });
}

/** 全部内置命令风险规则的目录（说明、默认档位、名单默认值）。用户的改动在 settings 里。 */
export async function agentListRiskRules(): Promise<RiskRuleCatalog> {
  return invoke<RiskRuleCatalog>("agent_list_risk_rules");
}

/** 「需要审批的工具」里可以点名的内置工具名（取自后端工具声明表，新增工具自动出现）。 */
export async function agentListApprovableTools(): Promise<string[]> {
  return invoke<string[]>("agent_list_approvable_tools");
}

/** 内置的命令审批系统提示词（设置页默认值展示 / 「恢复默认」用，不在前端自带副本）。 */
export async function agentDefaultApprovalPrompt(): Promise<string> {
  return invoke<string>("agent_default_approval_prompt");
}

/** 内置的 Jev 判据（设置页预填 / 「恢复默认」用，不在前端自带副本）。 */
export async function agentDefaultJevPrompt(): Promise<string> {
  return invoke<string>("agent_default_jev_prompt");
}

// Config commands

export async function getConnections(): Promise<SavedConnection[]> {
  return invoke<SavedConnection[]>("config_get_connections");
}

export async function saveConnection(
  connection: SavedConnection,
): Promise<string> {
  return invoke<string>("config_save_connection", { connection });
}

/** Persist the auto-detected remote platform without rewriting the whole connection. */
export async function setConnectionRemotePlatform(
  id: string,
  platform: RemotePlatform,
): Promise<void> {
  return invoke("config_set_connection_remote_platform", { id, platform });
}

/**
 * 删除连接。`deleteMemories` = 同时删掉这台机器的长期记忆（确认框里的复选框）；
 * 不删的话它们会出现在记忆管理页的「已删除的连接」里。
 * `deleteConversations` = 同时彻底删掉这台机器的对话；不删的话对话被归档保留，
 * 出现在历史页的「已删除的服务器」里，过了归档保留天数随归档清理一起清掉。
 */
export async function deleteConnection(
  id: string,
  deleteMemories = false,
  deleteConversations = false,
): Promise<void> {
  return invoke("config_delete_connection", {
    id,
    deleteMemories,
    deleteConversations,
  });
}

/** 一条连接的落位（拖拽排序用）：id + 目标分组；group 为 null = 未分组。 */
export interface ConnectionOrderEntry {
  id: string;
  group: string | null;
}

/**
 * 应用拖拽后的连接顺序（组内重排 / 跨组移入 / 拖动整个分组都表达为一次全量顺序）。
 * 数组顺序即展示顺序；后端会补齐请求里缺失的连接、忽略不存在的 id。
 */
export async function applyConnectionOrder(
  order: ConnectionOrderEntry[],
): Promise<void> {
  return invoke("config_apply_connection_order", { order });
}

export async function getSettings(): Promise<{
  settings: AppSettings;
  hasApiKey: boolean;
  hasWebSearchApiKey?: boolean;
  /** Tavily 搜索 Key 是否存在。留空 = 走官方 keyless。原始 Key 永不回传前端。 */
  hasTavilySearchApiKey?: boolean;
  /** Keenable 搜索 Key 是否存在。原始 Key 永不回传前端。 */
  hasKeenableSearchApiKey?: boolean;
  /** DeepSeek 工具类（搜索 + 网页获取）API Key 是否存在。原始 Key 永不回传前端。 */
  hasDeepseekToolsApiKey?: boolean;
  /** 自定义搜索 API 的 Key 是否存在（Key 可选）。原始 Key 永不回传前端。 */
  hasCustomSearchApiKey?: boolean;
  /** 自定义网页获取服务的 Key 是否存在（Key 可选）。原始 Key 永不回传前端。 */
  hasCustomFetchApiKey?: boolean;
  /** Tavily 网页获取的 Key 是否存在。原始 Key 永不回传前端。 */
  hasTavilyFetchApiKey?: boolean;
  /** TypeSafe（Jev）API Key 是否存在。原始 Key 永不回传前端。 */
  hasJevApiKey?: boolean;
  /** 各渠道密钥是否存在（多渠道模型服务）。 */
  channelKeyStatus?: ChannelKeyStatus[];
  warning?: string;
}> {
  return invoke("config_get_settings");
}

export async function saveSettings(settings: AppSettings): Promise<void> {
  return invoke("config_save_settings", { settings });
}

export async function validateCustomProtectedPaths(
  paths: string[],
): Promise<string | null> {
  try {
    await invoke("config_validate_custom_protected_paths", { paths });
    return null;
  } catch (e) {
    // 返回值直接被设置页当错误文案显示（AgentPolicySection / MobileAgentPolicySection），
    // 所以必须走统一的取文案入口：结构化 AppError 是 `{kind, message}` 对象，
    // `String(e)` 会渲染成字面量 "[object Object]"。
    return getErrorMessage(e);
  }
}

// Password / keychain commands

export async function savePassword(
  connectionId: string,
  password: string,
): Promise<void> {
  return invoke("config_save_password", { connectionId, password });
}

export async function hasPassword(connectionId: string): Promise<boolean> {
  return invoke<boolean>("config_has_password", { connectionId });
}

export async function connectWithSavedPassword(
  connectionId: string,
  trustNewHostKey = false,
): Promise<ConnectedSshSession> {
  return invoke<ConnectedSshSession>("ssh_connect_with_saved_password", {
    connectionId,
    trustNewHostKey,
  });
}

export async function connectWithSavedPassphrase(
  connectionId: string,
  trustNewHostKey = false,
): Promise<ConnectedSshSession> {
  return invoke<ConnectedSshSession>("ssh_connect_with_saved_passphrase", {
    connectionId,
    trustNewHostKey,
  });
}

export async function deletePassword(connectionId: string): Promise<void> {
  return invoke("config_delete_password", { connectionId });
}

/** sudo 密码是否已保存。只回布尔，目标三元组与密码都不出后端。 */
export async function hasSudoPassword(connectionId: string): Promise<boolean> {
  return invoke<boolean>("config_has_sudo_password", { connectionId });
}

/** 清除这条连接已保存的 sudo 密码。 */
export async function deleteSudoPassword(connectionId: string): Promise<void> {
  return invoke("config_delete_sudo_password", { connectionId });
}

export async function sshReconnect(
  sessionId: string,
  connectionId: string,
  trustNewHostKey = false,
): Promise<SshTarget> {
  return invoke<SshTarget>("ssh_reconnect", { sessionId, connectionId, trustNewHostKey });
}

export async function savePassphrase(
  connectionId: string,
  passphrase: string,
): Promise<void> {
  return invoke("config_save_passphrase", { connectionId, passphrase });
}

export async function hasPassphrase(connectionId: string): Promise<boolean> {
  return invoke<boolean>("config_has_passphrase", { connectionId });
}

export async function deletePassphrase(connectionId: string): Promise<void> {
  return invoke("config_delete_passphrase", { connectionId });
}

// 私钥库（已导入的私钥）
//
// 安全：这些命令只进出元数据（名字 / 算法 / 指纹 / 是否带密码），私钥正文只在
// Rust 侧存在——导入时进去一次，连接时由后端自行取用，从不回读给前端。

/**
 * 导入一把私钥文件。`path` 是系统文件对话框给的结果：桌面上是真实路径，
 * Android 上是 `content://` 取件凭据（由 Rust 侧经 ContentResolver 读）。
 */
export async function importKeyFile(
  path: string,
  name?: string,
  passphrase?: string,
): Promise<StoredKeyMeta> {
  return invoke<StoredKeyMeta>("ssh_key_import_file", {
    path,
    name,
    passphrase,
  });
}

/** 导入用户粘贴的私钥文本。 */
export async function importKeyText(
  content: string,
  name?: string,
  passphrase?: string,
): Promise<StoredKeyMeta> {
  return invoke<StoredKeyMeta>("ssh_key_import_text", {
    content,
    name,
    passphrase,
  });
}

export async function listKeys(): Promise<StoredKeyMeta[]> {
  return invoke<StoredKeyMeta[]>("ssh_key_list");
}

export async function renameKey(id: string, name: string): Promise<StoredKeyMeta> {
  return invoke<StoredKeyMeta>("ssh_key_rename", { id, name });
}

export async function deleteKey(id: string): Promise<void> {
  return invoke("ssh_key_delete", { id });
}

/** 这把私钥的导入来源现在什么样（`null` = 没有来源可比，例如粘贴导入的）。 */
export async function keyOriginStatus(
  id: string,
): Promise<KeyOriginStatus | null> {
  return invoke<KeyOriginStatus | null>("ssh_key_origin_status", { id });
}

/**
 * 用来源文件的当前内容刷新库里那一份（同一个条目原地换掉，连接不用改）。
 * 新内容带密码时要把密码一起给。
 */
export async function refreshKeyFromOrigin(
  id: string,
  passphrase?: string,
): Promise<StoredKeyMeta | null> {
  return invoke<StoredKeyMeta | null>("ssh_key_refresh_from_origin", {
    id,
    passphrase,
  });
}

// Jump host keychain

export async function saveJumpPassword(
  connectionId: string,
  password: string,
): Promise<void> {
  return invoke("config_save_jump_password", { connectionId, password });
}

export async function hasJumpPassword(connectionId: string): Promise<boolean> {
  return invoke<boolean>("config_has_jump_password", { connectionId });
}

export async function deleteJumpPassword(connectionId: string): Promise<void> {
  return invoke("config_delete_jump_password", { connectionId });
}

export async function saveJumpPassphrase(
  connectionId: string,
  passphrase: string,
): Promise<void> {
  return invoke("config_save_jump_passphrase", { connectionId, passphrase });
}

export async function hasJumpPassphrase(
  connectionId: string,
): Promise<boolean> {
  return invoke<boolean>("config_has_jump_passphrase", { connectionId });
}

export async function deleteJumpPassphrase(
  connectionId: string,
): Promise<void> {
  return invoke("config_delete_jump_passphrase", { connectionId });
}

// Quick command commands

export async function quickCommandList(
  sessionKey?: string | null,
): Promise<QuickCommand[]> {
  return invoke<QuickCommand[]>("quick_command_list", {
    sessionKey: sessionKey ?? null,
  });
}

export async function quickCommandAdd(
  command: QuickCommandInput,
): Promise<QuickCommand> {
  return invoke<QuickCommand>("quick_command_add", { command });
}

export async function quickCommandUpdate(
  id: string,
  patch: QuickCommandPatch,
): Promise<void> {
  return invoke("quick_command_update", { id, patch });
}

export async function quickCommandDelete(id: string): Promise<void> {
  return invoke("quick_command_delete", { id });
}

// MCP commands

// MCP server（对外服务，与上面的 mcp* client 函数方向相反）

export async function mcpServerStatus(): Promise<McpHttpRuntimeInfo | null> {
  return invoke<McpHttpRuntimeInfo | null>("mcp_server_status");
}

export async function mcpServerStartHttp(
  bind: string,
  port: number,
  token?: string,
): Promise<McpHttpRuntimeInfo> {
  return invoke<McpHttpRuntimeInfo>("mcp_server_start_http", {
    bind,
    port,
    token: token ?? null,
  });
}

/** 停止服务。返回「之前是否在跑」。 */
export async function mcpServerStopHttp(): Promise<boolean> {
  return invoke<boolean>("mcp_server_stop_http");
}

export async function mcpServerRegenerateToken(): Promise<string> {
  return invoke<string>("mcp_server_regenerate_token");
}

export async function mcpServerClientConfig(): Promise<McpClientConfig> {
  return invoke<McpClientConfig>("mcp_server_client_config");
}

export async function mcpServerDefaults(): Promise<McpServerDefaults> {
  return invoke<McpServerDefaults>("mcp_server_defaults");
}

export async function mcpListServers(): Promise<McpServerListResponse> {
  return invoke<McpServerListResponse>("mcp_list_servers");
}

export async function mcpAddServer(input: McpServerInput): Promise<McpServer> {
  return invoke<McpServer>("mcp_add_server", { input });
}

export async function mcpUpdateServer(
  id: string,
  input: McpServerInput,
): Promise<void> {
  return invoke("mcp_update_server", { id, input });
}

export async function mcpDeleteServer(id: string): Promise<void> {
  return invoke("mcp_delete_server", { id });
}

export async function mcpToggleServer(id: string): Promise<void> {
  return invoke("mcp_toggle_server", { id });
}

export async function mcpRefreshTools(id: string): Promise<McpTool[]> {
  return invoke<McpTool[]>("mcp_refresh_tools", { id });
}

// LLM API Key management（多渠道：每个渠道独立密钥）

export async function saveLlmChannelApiKey(
  channelId: string,
  apiKey: string,
): Promise<void> {
  return invoke("config_save_llm_channel_api_key", { channelId, apiKey });
}

export async function deleteLlmChannelApiKey(channelId: string): Promise<void> {
  return invoke("config_delete_llm_channel_api_key", { channelId });
}

/** 读某渠道的自定义请求头（键 → 值）。没有任何自定义头时返回空对象。 */
export async function getLlmChannelHeaders(
  channelId: string,
): Promise<Record<string, string>> {
  return invoke("config_get_llm_channel_headers", { channelId });
}

/** 保存某渠道的自定义请求头。传空对象等于清空。 */
export async function saveLlmChannelHeaders(
  channelId: string,
  headers: Record<string, string>,
): Promise<void> {
  return invoke("config_save_llm_channel_headers", { channelId, headers });
}

export async function saveWebSearchApiKey(apiKey: string): Promise<void> {
  return invoke("config_save_web_search_api_key", { apiKey });
}

export async function deleteWebSearchApiKey(): Promise<void> {
  return invoke("config_delete_web_search_api_key");
}

/** 保存 Tavily 搜索 API Key（独立槽位；留空 = 走官方 keyless）。 */
export async function saveTavilySearchApiKey(apiKey: string): Promise<void> {
  return invoke("config_save_tavily_search_api_key", { apiKey });
}

export async function deleteTavilySearchApiKey(): Promise<void> {
  return invoke("config_delete_tavily_search_api_key");
}

/** 保存 Keenable 搜索 API Key（独立槽位）。 */
export async function saveKeenableSearchApiKey(apiKey: string): Promise<void> {
  return invoke("config_save_keenable_search_api_key", { apiKey });
}

export async function deleteKeenableSearchApiKey(): Promise<void> {
  return invoke("config_delete_keenable_search_api_key");
}

/** 保存 DeepSeek 工具类 API Key（网页搜索 + 网页获取共用，独立于搜索 Key 槽位）。 */
export async function saveDeepseekToolsApiKey(apiKey: string): Promise<void> {
  return invoke("config_save_deepseek_tools_api_key", { apiKey });
}

export async function deleteDeepseekToolsApiKey(): Promise<void> {
  return invoke("config_delete_deepseek_tools_api_key");
}

/** 保存「自定义搜索 API」的 Key（独立槽位，绝不会被发给 Brave/Tavily/DeepSeek 官方）。 */
export async function saveCustomSearchApiKey(apiKey: string): Promise<void> {
  return invoke("config_save_custom_search_api_key", { apiKey });
}

export async function deleteCustomSearchApiKey(): Promise<void> {
  return invoke("config_delete_custom_search_api_key");
}

/** 保存「自定义网页获取」服务的 Key（独立槽位，只会发给用户填的那个地址）。 */
export async function saveCustomFetchApiKey(apiKey: string): Promise<void> {
  return invoke("config_save_custom_fetch_api_key", { apiKey });
}

export async function deleteCustomFetchApiKey(): Promise<void> {
  return invoke("config_delete_custom_fetch_api_key");
}

/** 保存「Tavily 网页获取」的 Key（独立槽位；留空时后端沿用 Tavily 搜索的 Key）。 */
export async function saveTavilyFetchApiKey(apiKey: string): Promise<void> {
  return invoke("config_save_tavily_fetch_api_key", { apiKey });
}

export async function deleteTavilyFetchApiKey(): Promise<void> {
  return invoke("config_delete_tavily_fetch_api_key");
}

/** 保存 TypeSafe（Jev）API Key 到系统密钥链。原始 Key 不回传前端。 */
export async function saveJevApiKey(apiKey: string): Promise<void> {
  return invoke("config_save_jev_api_key", { apiKey });
}

export async function deleteJevApiKey(): Promise<void> {
  return invoke("config_delete_jev_api_key");
}

// Background Jobs（统一命令执行体系：job_list / job_kill）

/**
 * 列出后台作业。
 * @param sessionId 会话 ID；空 / null = 拉取全部会话的作业（启动恢复用）。
 * @param status 可选状态过滤（running / completed / killed / failed）。
 */
export async function jobList(
  sessionId?: string | null,
  status?: string | null,
): Promise<JobInfo[]> {
  return invoke<JobInfo[]>("job_list", {
    sessionId: sessionId ?? null,
    status: status ?? null,
  });
}

/** 一条待交给模型的作业结算告知：文本 + 它覆盖的作业 id（确认时要回传）。 */
export interface JobNotice {
  text: string;
  jobIds: string[];
}

/**
 * 取某会话「作业跑完了、但还没告诉过模型」的结局；没有则 null。
 *
 * **只读**：调它不会消费结局 —— 真的把告知交给模型之后要调
 * `jobAckNotice` 确认（会话已关、应用正要退出时不能把结局吞掉）。
 */
export async function jobPendingNotice(
  conversationId: string,
): Promise<JobNotice | null> {
  return invoke<JobNotice | null>("job_pending_notice", { conversationId });
}

/** 确认这些作业的结局已经交给模型（此后不再播报）。返回真的被确认的条数。 */
export async function jobAckNotice(jobIds: string[]): Promise<number> {
  return invoke<number>("job_ack_notice", { jobIds });
}

// LLM model discovery

/**
 * Fetch the list of models available on the configured provider.
 * Pass the current draft channelId/baseUrl/apiKey so the request reflects
 * the UI state; the backend falls back to that channel's keychain entry
 * when apiKey is empty or masked.
 */
export async function llmListModels(
  channelId?: string | null,
  baseUrl?: string | null,
  apiKey?: string | null,
): Promise<ModelInfo[]> {
  return invoke<ModelInfo[]>("llm_list_models", {
    channelId: channelId ?? null,
    baseUrl: baseUrl ?? null,
    apiKey: apiKey ?? null,
  });
}

// Skill commands

export async function skillList(): Promise<Skill[]> {
  return invoke<Skill[]>("skill_list");
}

export async function skillAdd(
  name: string,
  description: string,
  prompt: string,
  resources?: SkillResource[],
): Promise<Skill> {
  return invoke<Skill>("skill_add", { name, description, prompt, resources });
}

export async function skillUpdate(
  id: string,
  name?: string,
  description?: string,
  prompt?: string,
  resources?: SkillResource[],
): Promise<void> {
  return invoke("skill_update", { id, name, description, prompt, resources });
}

export async function skillToggle(id: string): Promise<void> {
  return invoke("skill_toggle", { id });
}

export async function skillDelete(id: string): Promise<void> {
  return invoke("skill_delete", { id });
}

/** 用户 skill 手动排序：ids 为完整的用户 skill id 顺序 */
export async function skillReorder(ids: string[]): Promise<void> {
  return invoke("skill_reorder", { ids });
}

export async function importSkillFile(
  fileData: string,
  fileName: string,
): Promise<ParsedSkill> {
  return invoke<ParsedSkill>("import_skill_file", { fileData, fileName });
}

/** 列出 GitHub 仓库（或其中某个子目录）里的所有 skill，供多选导入。
 *  `mirror` 为空时后端使用内置镜像。 */
export async function skillDiscoverFromUrl(
  url: string,
  mirror?: string,
  importId?: string,
): Promise<SkillDiscovery> {
  return invoke<SkillDiscovery>("skill_discover_from_url", {
    url,
    mirror: mirror ?? null,
    importId: importId ?? null,
  });
}

/** 从 GitHub 地址拉取指定 skill 并解析（不入库，前端预览确认后再保存）。
 *  `subpath` 省略时用地址里的子路径。 */
export async function skillImportFromUrl(
  url: string,
  subpath?: string,
  mirror?: string,
  importId?: string,
): Promise<ParsedSkill> {
  return invoke<ParsedSkill>("skill_import_from_url", {
    url,
    subpath: subpath ?? null,
    mirror: mirror ?? null,
    importId: importId ?? null,
  });
}

/** 中断 `importId` 对应的 GitHub 下载（进度经 `skill-import-progress` 事件推送）。 */
export async function skillImportCancel(importId: string): Promise<void> {
  return invoke("skill_import_cancel", { importId });
}

// App lifecycle

/** 移动端同步前后台；桌面端 no-op。前台时不发 Agent 系统通知。 */
export async function mobileSetAppForeground(
  inForeground: boolean,
): Promise<void> {
  return invoke("mobile_set_app_foreground", { inForeground });
}

/** 获取聚合启动快照数据包 */
export async function getBootstrapData(): Promise<AppBootstrapData> {
  return invoke<AppBootstrapData>("app_get_bootstrap");
}

export async function appReady(): Promise<void> {
  return invoke("app_ready");
}

// Update check

export async function checkUpdate(): Promise<UpdateCheckResult> {
  return invoke<UpdateCheckResult>("check_update");
}

// Silent updater（桌面 Windows + Android 共用同一套状态机与 command）

/** 本机平台支持的更新能力（Windows exe / Android apk / 其他桌面平台 none）。 */
export async function updateCapabilities(): Promise<UpdateCapabilities> {
  return invoke<UpdateCapabilities>("update_capabilities");
}

export async function getUpdateState(): Promise<UpdateState> {
  return invoke<UpdateState>("get_update_state");
}

/**
 * 立即安装已就绪的更新。
 * Windows：退出应用并静默安装（装完自动重启）；Android：拉起系统安装器（系统界面确认）。
 */
export async function installUpdateNow(): Promise<void> {
  return invoke("install_update_now");
}

/** 手动触发后台下载（设置页/药丸「后台下载」；手机端绕过「仅非计量网络」限制）。 */
export async function startUpdateDownload(): Promise<void> {
  return invoke("start_update_download");
}

// SFTP commands

export async function sftpListDir(
  sessionId: string,
  path: string,
  linuxId?: string,
): Promise<SftpFileEntry[]> {
  return invoke<SftpFileEntry[]>("sftp_list_dir", { sessionId, path, ...(linuxId && {linuxId}) });
}

export async function sftpMkdir(
  sessionId: string,
  path: string,
): Promise<void> {
  return invoke("sftp_mkdir", { sessionId, path });
}

export async function sftpRemove(
  sessionId: string,
  path: string,
  isDir: boolean,
): Promise<void> {
  return invoke("sftp_remove", { sessionId, path, isDir });
}

export async function sftpRemoveViaShell(
  sessionId: string,
  path: string,
  isDir: boolean,
): Promise<void> {
  return invoke("sftp_remove_via_shell", { sessionId, path, isDir });
}

export async function sftpRename(
  sessionId: string,
  oldPath: string,
  newPath: string,
): Promise<void> {
  return invoke("sftp_rename", { sessionId, oldPath, newPath });
}

/**
 * 远端复制 / 剪切粘贴一项到 `destDir`（同一台服务器内，数据不经本机）。
 * 返回落地名：目标已有同名项时后端自动加序号（不覆盖）。
 */
export async function sftpPasteEntry(
  sessionId: string,
  srcPath: string,
  destDir: string,
  cut: boolean,
): Promise<string> {
  return invoke("sftp_paste_entry", { sessionId, srcPath, destDir, cut });
}

/**
 * 读取文件内容（编辑器用）。`hasBom` 表示原文带 UTF-8 BOM（后端已剥掉 BOM 再给
 * content），保存时必须原样回传，否则会静默丢掉 BOM。旧后端没有该字段，按无 BOM 处理。
 */
export async function sftpReadFile(
  sessionId: string,
  path: string,
): Promise<{ content: string; mtime: number; hasBom: boolean }> {
  const result = await invoke<{
    content: string;
    mtime: number;
    hasBom?: boolean;
  }>("sftp_read_file", {
    sessionId,
    path,
  });
  return { ...result, hasBom: result.hasBom === true };
}

/** 登录用户的家目录（绝对路径）。 */
export async function sftpHomeDir(sessionId: string): Promise<string> {
  return invoke<string>("sftp_home_dir", { sessionId });
}

export async function sftpGetMtime(
  sessionId: string,
  path: string,
): Promise<number> {
  return invoke<number>("sftp_get_mtime", { sessionId, path });
}

/** 独占创建空文件。同名时报错，不能用写回文件代替。 */
export async function sftpCreateFile(sessionId: string, path: string): Promise<void> {
  return invoke("sftp_create_file", { sessionId, path });
}

/** 写回文件。`bom` 为 true 时后端会在内容前补回 UTF-8 BOM（缺省 false，向后兼容）。 */
export async function sftpWriteFile(
  sessionId: string,
  path: string,
  content: string,
  bom = false,
): Promise<void> {
  return invoke("sftp_write_file", { sessionId, path, content, bom });
}

function transferEndpoint(endpoint?: LinuxEndpoint | PeerEndpoint) {
  if (!endpoint) return {};
  if ("peerId" in endpoint) return { peer: endpoint.peerId };
  return { linux: { linuxId: endpoint.linuxId, fromAgent: !!endpoint.fromAgent } };
}

export async function sftpDownloadStream(
  sessionId: string,
  remotePath: string,
  localPath: string,
  downloadId: string,
  endpoint?: LinuxEndpoint | PeerEndpoint,
): Promise<void> {
  return invoke("sftp_download_stream", {
    ...transferEndpoint(endpoint),
    sessionId,
    remotePath,
    localPath,
    downloadId,
  });
}

export async function sftpUploadStream(
  sessionId: string,
  remotePath: string,
  localPath: string,
  uploadId: string,
  endpoint?: LinuxEndpoint | PeerEndpoint,
): Promise<void> {
  return invoke("sftp_upload_stream", {
    ...transferEndpoint(endpoint),
    sessionId,
    remotePath,
    localPath,
    uploadId,
  });
}

export async function sftpCancelUpload(uploadId: string): Promise<void> {
  return invoke("sftp_cancel_upload", { uploadId });
}

/**
 * 解析本地文件的展示名。
 * Android SAF content:// URI 无法从最后一段取文件名（是编码后的 document id），
 * 后端经 ContentResolver 查询 DISPLAY_NAME；普通路径取 basename。
 */
export async function sftpLocalFileName(path: string): Promise<string> {
  return invoke<string>("sftp_local_file_name", { path });
}

/** Android SAF 返回的 content:// URI（文件选择器/保存对话框产物）。 */
export function isContentUri(path: string): boolean {
  return path.startsWith("content://");
}

export async function sftpCancelDownload(downloadId: string): Promise<void> {
  return invoke("sftp_cancel_download", { downloadId });
}

// ──────────── 图片预览（下载到临时目录后由 WebView 通过 asset 协议加载） ────────────

export interface SftpPreviewImageResult {
  localPath: string;
  syncUploadId?: string;
}

/** 下载远程图片到 marcel-previews/{previewId}/ 临时目录，返回本地路径。 */
export async function sftpPreviewImage(
  sessionId: string,
  remotePath: string,
  previewId: string,
): Promise<SftpPreviewImageResult> {
  return invoke<SftpPreviewImageResult>("sftp_preview_image", {
    sessionId,
    remotePath,
    previewId,
  });
}

/** sysopen 任务阶段，与后端 SysopenPhase 对应（serde tag=kind, rename camelCase）。
 *  前端据此更新传输中心「下载」与「监视回传」两张卡片的状态与文案。 */
export type SysopenPhase =
  | { kind: "downloading"; written: number; total: number }
  | { kind: "opened" }
  | { kind: "monitoring" }
  | { kind: "syncing"; written: number; total: number }
  | { kind: "synced" }
  | { kind: "cancelled" }
  | { kind: "failed"; message: string };

export interface SysopenStateEvent {
  taskId: string;
  downloadId: string;
  uploadId: string;
  phase: SysopenPhase;
}

export interface SysopenResult {
  taskId: string;
  localPath: string;
  /** true = 复用了已存在任务（仅再次唤起系统应用打开本地副本）；前端不应新建监视卡片。 */
  reused: boolean;
}

/** 下载远程文件到 marcel-sysopen/ 临时目录，用系统默认应用打开；
 *  本地文件改动后自动回传到远程。状态经 `sftp-sysopen-state` 事件统一推送。 */
export async function sftpOpenWithSystem(
  sessionId: string,
  remotePath: string,
  taskId: string,
  downloadId: string,
  uploadId: string,
): Promise<SysopenResult> {
  return invoke<SysopenResult>("sftp_open_with_system", {
    sessionId,
    remotePath,
    taskId,
    downloadId,
    uploadId,
  });
}

/** 取消 sysopen 任务（下载阶段与监视阶段均可中止）。 */
export async function sftpCancelSysopen(taskId: string): Promise<void> {
  return invoke("sftp_cancel_sysopen", { taskId });
}

export interface StorageFolder {
  kind: "application" | "transfers" | "cache";
  path: string;
  bytes: number;
}

export interface StorageUsage {
  conversations: number;
  images: number;
  memory: number;
  plugins: number;
  sync: number;
  previews: number;
  updates: number;
  temporary: number;
  settings: number;
  linux: number;
  linuxStatus?: "cached" | "partial" | "updateRequired" | "unavailable";
  folders: StorageFolder[];
  partial: boolean;
}

export function deviceStorageUsage(): Promise<StorageUsage> {
  return invoke("device_storage_usage");
}

/**
 * 清理预览临时文件。
 * - 传入 localPath：仅清理该文件及其所在 {uuid} 目录
 * - 不传：扫描整个 marcel-previews 根（启动或手动清理时调用）
 */
export async function sftpPreviewCleanup(localPath?: string): Promise<void> {
  return invoke("sftp_preview_cleanup", { localPath: localPath ?? null });
}

export async function sftpUploadFolderStream(
  sessionId: string,
  localPath: string,
  remotePath: string,
  uploadId: string,
  flat: boolean,
): Promise<void> {
  return invoke("sftp_upload_folder_stream", {
    sessionId,
    localPath,
    remotePath,
    uploadId,
    flat,
  });
}

/**
 * 拖拽上传预备：后端把拖入的本地文件/目录复制进临时目录。
 *
 * 返回临时目录与**复制失败清单**（每条形如 `路径: 原因`）。部分失败不算命令失败——
 * 调用方要继续上传能复制的那部分，同时把 failures 显眼地告诉用户，不能显示成
 * 「上传完成」了事。兼容旧后端（直接返回 tempDir 字符串）：failures 视为空。
 */
export async function sftpPrepareDragUpload(
  filePaths: string[],
): Promise<{ tempDir: string; failures: string[] }> {
  const result = await invoke<
    string | { tempDir: string; failures?: string[] }
  >("sftp_prepare_drag_upload", { filePaths });
  if (typeof result === "string") return { tempDir: result, failures: [] };
  return { tempDir: result.tempDir, failures: result.failures ?? [] };
}

export async function sftpCleanupTempDir(tempDir: string): Promise<void> {
  return invoke("sftp_cleanup_temp_dir", { tempDir });
}

export async function sftpExtractArchive(
  sessionId: string,
  remotePath: string,
  targetDir: string,
): Promise<void> {
  return invoke("sftp_extract_archive", { sessionId, remotePath, targetDir });
}

/**
 * 压缩远程目录为 tar.gz 或 zip 归档。
 * 进度通过 `ssh-long-output` 事件实时透传，取消调 `sshExecLongCancel(taskId)`。
 */
export async function sftpCompressArchive(
  sessionId: string,
  remoteDir: string,
  format: "tar.gz" | "zip",
  targetPath: string,
  overwrite: boolean,
  taskId: string,
): Promise<void> {
  return invoke("sftp_compress_archive", {
    sessionId,
    remoteDir,
    format,
    targetPath,
    overwrite,
    taskId,
  });
}

/** 取消正在运行的 ssh_exec_long / sftp_compress_archive 任务。 */
export async function sshExecLongCancel(taskId: string): Promise<void> {
  return invoke("ssh_exec_long_cancel", { taskId });
}

// Plugin webview commands

export async function pluginWebviewCreate(
  label: string,
  pluginId: string,
  entry: string,
  x: number,
  y: number,
  width: number,
  height: number,
): Promise<void> {
  return invoke("plugin_webview_create", {
    params: { label, pluginId, entry, x, y, width, height },
  });
}

export async function pluginWebviewSetBounds(
  label: string,
  x: number,
  y: number,
  width: number,
  height: number,
): Promise<void> {
  return invoke("plugin_webview_set_bounds", { label, x, y, width, height });
}

export async function pluginWebviewClose(label: string): Promise<void> {
  return invoke("plugin_webview_close", { label });
}

export async function pluginList(): Promise<PluginManifest[]> {
  return invoke<PluginManifest[]>("plugin_list");
}

/** Fetch the command→capability map from the Rust single source of truth.
 *  Used by `pluginIpc.ts` to build `COMMAND_TO_CAPABILITY` at init time. */
export async function pluginCapabilityMap(): Promise<Record<string, string>> {
  return invoke<Record<string, string>>("plugin_capability_map");
}

/** Trigger a registry reload on the backend. Returns the diff so the caller
 *  can react to per-plugin changes (destroy/recreate only changed webviews +
 *  injections). The backend also emits `plugin-registry-changed` separately. */
export async function pluginReload(): Promise<ReloadDiff> {
  return invoke<ReloadDiff>("plugin_reload");
}

export async function getPluginDir(): Promise<string> {
  return invoke<string>("get_plugin_dir");
}

export async function openPluginDir(): Promise<void> {
  return invoke("open_plugin_dir");
}

export async function pluginFsRead(
  pluginId: string,
  path: string,
): Promise<string> {
  return invoke<string>("plugin_fs_read", { pluginId, path });
}

export async function pluginFsWrite(
  pluginId: string,
  path: string,
  content: string,
): Promise<void> {
  return invoke("plugin_fs_write", { pluginId, path, content });
}

export async function pluginHttpRequest(
  request: PluginHttpRequest,
): Promise<PluginHttpResponse> {
  return invoke<PluginHttpResponse>("plugin_http_request", { request });
}

export async function pluginSendNotification(
  pluginId: string,
  title: string,
  body: string,
): Promise<void> {
  return invoke("plugin_send_notification", { pluginId, title, body });
}

/** Fetch the plugin market index. `indexUrl` carries the user-configured
 *  GitHub mirror (empty = built-in defaults: jsDelivr index + raw fallback). */
export async function marketList(indexUrl?: string): Promise<MarketIndex> {
  return invoke<MarketIndex>("market_list", { indexUrl: indexUrl ?? null });
}

/** Fetch a plugin's plugin.json + README from its GitHub repo, routed
 *  through the configured mirror (empty = built-in defaults). */
export async function marketDetail(
  repoUrl: string,
  mirror?: string,
): Promise<MarketDetail> {
  return invoke<MarketDetail>("market_detail", {
    repoUrl,
    mirror: mirror ?? null,
  });
}

/** One-click install: download the plugin archive (mirror-first), extract it
 *  into the plugins directory. Takes effect after an app restart. Progress is
 *  pushed via `plugin-install-progress` events keyed by `installId`; the task
 *  can be aborted via `pluginInstallCancel(installId)`. */
export async function pluginInstall(
  repoUrl: string,
  installId: string,
  mirror?: string,
): Promise<PluginInstallResult> {
  return invoke<PluginInstallResult>("plugin_install", {
    repoUrl,
    installId,
    mirror: mirror ?? null,
  });
}

/** Abort a running plugin install (download or extraction). */
export async function pluginInstallCancel(installId: string): Promise<void> {
  return invoke("plugin_install_cancel", { installId });
}

/** Update an installed plugin (mirror-first, preserve user data). */
export async function pluginUpdate(
  repoUrl: string,
  installId: string,
  mirror?: string,
  pluginId?: string,
): Promise<PluginInstallResult> {
  return invoke<PluginInstallResult>("plugin_update", {
    repoUrl,
    pluginId: pluginId ?? null,
    installId,
    mirror: mirror ?? null,
  });
}

/** Remove an installed plugin (directory + settings residue). */
export async function pluginUninstall(pluginId: string): Promise<void> {
  return invoke("plugin_uninstall", { pluginId });
}

// ───── 跨设备同步（命令契约见 scratch/sync/phase1-spec.md 4.9）─────
//
// 恢复密钥 / 同步码 / 存储密码都是机密：这里只做透传，不缓存、不打日志；
// 调用方（syncStore / 向导）也只在局部状态里短暂持有。

export async function syncGetStatus(): Promise<SyncStatus> {
  return invoke<SyncStatus>("sync_get_status");
}

/** 连通性 + 权限自检（写 / 读 / 删一个探针文件）。`secret` = 存储密码（WebDAV 的应用密码），SFTP 传 null。 */
export async function syncTestStorage(
  storage: SyncStorageConfig,
  secret: string | null,
): Promise<void> {
  return invoke("sync_test_storage", { storage, secret });
}

export async function syncCreate(
  storage: SyncStorageConfig,
  secret: string | null,
): Promise<SyncCreateResult> {
  return invoke<SyncCreateResult>("sync_create", { storage, secret });
}

export async function syncJoin(
  syncCode: string,
  strategy: JoinStrategy = "merge",
): Promise<void> {
  return invoke("sync_join", { syncCode, strategy });
}

export async function syncJoinManual(
  storage: SyncStorageConfig,
  secret: string | null,
  recoveryKey: string,
  strategy: JoinStrategy = "merge",
): Promise<void> {
  return invoke("sync_join_manual", { storage, secret, recoveryKey, strategy });
}

export async function syncNow(): Promise<void> {
  return invoke("sync_now");
}

export async function syncGetSyncCode(): Promise<string> {
  return invoke<string>("sync_get_sync_code");
}

export async function syncGetRecoveryKey(): Promise<string> {
  return invoke<string>("sync_get_recovery_key");
}

export async function syncSetDeviceName(name: string): Promise<void> {
  return invoke("sync_set_device_name", { name });
}

export async function syncListDevices(): Promise<SyncDevice[]> {
  return invoke<SyncDevice[]>("sync_list_devices");
}

export async function syncListHistory(limit: number): Promise<SyncHistoryEntry[]> {
  return invoke<SyncHistoryEntry[]>("sync_list_history", { limit });
}

/** 把该条记录的路径改回旧值（后端走一次本机 mutate，自然被捕获成新的改动再同步出去）。 */
export async function syncUndo(entryId: string): Promise<void> {
  return invoke("sync_undo", { entryId });
}

/** `accept=true` 放行大量删除；`false` 撤销本机删除（从云端镜像写回）。 */
/** 打开 / 关闭某一档（`"conversation"` / `"secret"`）。配置档恒为开。 */
export async function syncSetTier(
  tier: string,
  enabled: boolean,
  strategy: JoinStrategy = "merge",
): Promise<void> {
  return invoke("sync_set_tier", { tier, enabled, strategy });
}

/** 某一档的规模估算（只有数量与名称）。 */
export async function syncTierEstimate(tier: string): Promise<TierEstimate> {
  return invoke("sync_tier_estimate", { tier });
}

export async function syncConfirmHeld(accept: boolean): Promise<void> {
  return invoke("sync_confirm_held", { accept });
}

/** 停止同步；`wipeRemote` 同时删掉云端本应用的同步文件。本机配置数据不动。 */
export async function syncDisable(wipeRemote: boolean): Promise<void> {
  return invoke("sync_disable", { wipeRemote });
}

/**
 * 在系统文件管理器里定位本机的一个文件 / 目录（选中它）。
 * 走 tauri-plugin-opener 的 reveal_item_in_dir（opener:default 已授权）。
 * 刻意不提供「用默认应用打开」：agent 给的路径可能是可执行文件，一次点击就运行它
 * 不是我们该替用户做的决定；定位到文件夹，要不要运行由用户自己决定。
 */
export async function revealLocalPath(path: string): Promise<void> {
  return invoke("plugin:opener|reveal_item_in_dir", { paths: [path] });
}
