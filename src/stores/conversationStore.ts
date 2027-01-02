import { create } from 'zustand';
import type {
  AgentMessage,
  AgentConversation,
  TurnState,
  UserInputMetadata,
} from '@/lib/types';
import * as tauri from '@/lib/tauri';
import type { AgentCompactResult } from '@/lib/tauri';
import { getErrorMessage } from '@/lib/errors';
import { isDebugConnection, isDebugSession } from '@/lib/debugServer';
import { validateUserInput } from '@/lib/userInput';
import { createHistorySnapshot, type HistorySnapshot } from '@/lib/historySnapshot';
import { messageMatchesId } from '@/lib/messageId';
import type { ForkAnchorRef } from '@/lib/forkConversation';
import {
  storedMessageToAgentMessage,
  clearIntermediateReasoning,
} from './messageConversion';
import { isPreparingTaskImages, useTaskStore } from './taskStore';
import { useTurnFoldStore } from './turnFoldStore';
import { draftConversationIdFor, draftKeyFor, useAgentDraftStore } from './agentDraftStore';
import { useSettingsStore } from './settingsStore';
import { effectiveModelId } from '@/lib/llmRegistry';
import { createMainConversation, keepExistingModels, selectConversationModel, supersedePendingBinding } from './conversationModels';
import { useSessionStore } from './sessionStore';
import { interruptNoticeKind, type InterruptNoticeKind } from '@/lib/toolCatalog';
import { isTaskBusy } from '@/lib/agentStatus';
import { withTailTurnState } from '@/lib/agentTurnFold';
import {
  coverageForDisplayResult,
  isHistoryCheckpoint,
  mergeCompleteActiveWithCurrent,
  prependStoredPage,
  MESSAGE_PAGE_SIZE,
  type HistoryCoverage,
} from '@/lib/messagePaging';
import { attachStreamListener, cleanupTaskListeners } from './agentStreamManager';
import { getStreamState, setStreamState } from './agentStreamHandlers';

/** 需要核对授权的历史选择：消息加载后再刷新元数据，所有等待结束后才同步提交。 */
export type ConversationSelectionGuard = (() => boolean) | {
  validate: () => Promise<AgentConversation>;
  beforeCommit: () => boolean;
};

export interface ConversationState {
  conversations: Record<string, AgentConversation>;
  messages: Record<string, AgentMessage[]>;
  /** 记录当前会话在已加载窗口之前是否还有更早的历史消息可供加载 */
  hasEarlierMessages: Record<string, boolean>;
  /** 消息桶对模型活跃历史的覆盖程度；显示分页与模型补齐的唯一状态来源。 */
  historyCoverage: Record<string, HistoryCoverage>;
  activeConversationId: string | null;
  /** 每个 connection 上次选中的对话，兼容跨机器恢复 */
  activeConversationByConnection: Record<string, string>;
  /** 每个 SSH session 独占绑定的活跃对话，切 SSH Tab 时精准恢复 */
  activeConversationBySession: Record<string, string>;
  /** 归档或删除后失去绑定的标签，切回来时才补位。首连等待中的标签不在这里。 */
  detachedSessions: ReadonlySet<string>;
  /** 每连接的归档会话缓存（按需加载；归档/恢复/永久删除时增量维护） */
  archivedConversations: Record<string, AgentConversation[]>;
  /** 归档列表的在飞标记（按连接） */
  archivedLoading: Record<string, boolean>;

  addMessage: (message: AgentMessage) => void;
  clearMessages: () => void;
  newConversation: (sessionId: string, connectionId: string, focused?: () => boolean) => Promise<string>;
  /** 成功时返回实际落点（未绑定标签时为 null）；过期未提交则无返回值。 */
  switchConversation: (
    conversationId: string,
    sessionId?: string,
    stillCurrent?: ConversationSelectionGuard,
  ) => Promise<{ targetSessionId: string | null } | void>;
  loadConversation: (conversationId: string, sessionId?: string) => Promise<void>;
  /** 加载当前会话更早的归档历史消息并向前拼接入当前消息流 */
  loadEarlierHistory: (conversationId: string) => Promise<void>;
  bindConversationToSession: (sessionId: string, conversationId: string, connectionId?: string) => void;
  unbindSessionConversation: (sessionId: string) => void;
  renameConversation: (conversationId: string, title: string) => Promise<void>;
  /** 置顶/取消置顶会话（列表里浮到最上方；不改 updatedAt）。 */
  setConversationPinned: (conversationId: string, pinned: boolean) => Promise<void>;
  /**
   * 设置会话级模型（**仅内存**：后端 session_models + 本地 conv.modelId）。
   * modelId 非空 = 固定本会话用该模型，默认更新全局「最近使用」并落盘。
   * conversationOnly = 仅写当前会话，不改最近选择和其他会话。
   * null = 清除本会话记忆，回落全局最近使用。
   */
  setConversationModel: (
    conversationId: string, modelId: string | null, onWarning?: (message: string) => void, scope?: 'conversationOnly',
  ) => Promise<void>;
  /**
   * 设置会话级思考强度（内存 + 落盘：后端 session_efforts +
   * conversations.efforts_json，**重启后记住**；本地 conv.reasoningEffort）。
   * 档位按「会话 × 模型」双维记忆——归属当前生效模型（会话记忆 → 全局
   * 最近使用 → 首个），切到别的模型各自记忆、互不污染。档位字符串须在该
   * 模型 reasoningEfforts 声明内（UI 只列声明档位）；null = 清除该
   * (会话, 模型) 记忆，回落模型自身默认。不更新全局设置。
   */
  setConversationEffort: (
    conversationId: string,
    reasoningEffort: string | null,
  ) => Promise<void>;
  deleteConversation: (conversationId: string) => Promise<void>;
  /** 加载某连接的归档会话（归档视图打开时调用）。 */
  loadArchivedConversations: (connectionId: string) => Promise<AgentConversation[]>;
  /** 归档当前会话：可恢复；正在运行/压缩的会话拒绝归档。 */
  archiveConversation: (conversationId: string) => Promise<void>;
  /** 恢复归档会话：回到默认列表（不改 updatedAt，回原日期分组）。 */
  unarchiveConversation: (conversationId: string) => Promise<void>;
  /** 永久删除（仅归档视图提供）：落库删除 + 清归档缓存。 */
  deleteArchivedConversation: (conversationId: string) => Promise<void>;
  /**
   * 分叉：后端把锚点所在回合（缺省 = 整个会话）之前的历史复制成独立的新会话，
   * 这里只负责把它登记进 `conversations`（不切换、不动当前 active）。
   * 锚点用 `ForkAnchorRef`（`lib/forkConversation.ts` 解析）——库内 id 优先、
   * live 回合靠回合起点时间戳兜底。切过去是调用方的事（会话绑定 manager，
   * 和点历史列表一样）。
   */
  forkConversation: (
    conversationId: string,
    anchor?: ForkAnchorRef | null,
  ) => Promise<AgentConversation>;
  rollbackToMessage: (
    conversationId: string,
    messageId: string,
  ) => Promise<{ prompt: string; removedCount: number; imagePaths: string[]; userInput?: UserInputMetadata }>;
  clearConnectionConversations: (connectionId: string) => void;
  loadConnectionConversations: (connectionId: string, focused?: () => boolean) => Promise<void>;
  /** 将 UI 上的 active 对话切换到指定 SSH session / connection */
  syncActiveToSession: (sessionId: string, connectionId: string) => Promise<void>;
  /** 将 UI 上的 active 对话切换到指定 connection（保留向后兼容） */
  syncActiveToConnection: (connectionId: string, sessionId?: string) => Promise<void>;
  getCurrentMessages: () => AgentMessage[];

  ensureConversation: (sessionId: string, connectionId: string, fallbackTitle: string) => Promise<string>;
  /** 返回撤销本次追加的函数。只有任务未被接受时调用，不覆盖后来的消息或修改。 */
  appendMessages: (conversationId: string, messages: AgentMessage[]) => () => void;
  updateConversationMessages: (conversationId: string, updater: (messages: AgentMessage[]) => AgentMessage[]) => void;
  /**
   * 手动压缩上下文（命令面板「压缩上下文」）：调用后端触发一次原有压缩
   * 管线，返回统计结果。压缩只在后端内存副本上发生、**不写 DB**（原始
   * 历史保留）。前端在消息列表插入"压缩中"占位，完成后原位更新为
   * 压缩完成卡片（复用 CompactionCard）/ 未完成文案 / 失败文案。
   */
  compactConversation: (conversationId: string) => Promise<AgentCompactResult>;
  /**
   * 取消该会话正在跑的手动压缩（压缩中的「取消压缩」按钮）。返回「确实取消了一次
   * 在册压缩」——`false` 只说明这次点晚了（事件已到、命令已返回），不是错误。
   *
   * **不在这里解锁**：占位要等 `compactConversation` 的 `finally` 才释放。摘要调用
   * 可能刚好在取消到达之前跑完，那种情况下它仍会落库（`select!` 只包住进行中的
   * 请求），这时放进一条新消息就又踩回原来的坑。
   */
  cancelCompaction: (conversationId: string) => Promise<boolean>;
  /**
   * 注册 subagent 工具派发的子agent对话：插入 conversation 条目 + 骨架消息
   * （user=prompt、assistant=loading 占位）。子agent流式 listener 挂上后
   * 会实时更新该对话；不改变当前 active 对话。
   * 返回骨架 loading 消息 id（供 attachStreamListener 使用）；已注册过时返回 null。
   */
  registerSubConversation: (
    conversationId: string,
    connectionId: string,
    title: string,
    subTaskId: string,
    prompt: string,
    parentConversationId: string,
  ) => string | null;
  clearAllAssistantFlags: (conversationId?: string) => void;
  clearRetryingFlags: (conversationId?: string) => void;
  clearExecutingToolFlags: () => void;
  markAbortedToolFlags: (conversationId?: string) => void;
  /** 把回合收尾状态写到该对话尾回合的锚点（最后一条 user 消息）上。
   *  与后端 `messages.turn_state` 同一落点；仅 completed 允许折叠回合。 */
  markTailTurnState: (conversationId: string, state: TurnState) => void;
  /** 冻结当前消息事实；仅当 historyCoverage=complete 时才可直接作为完整活跃历史。 */
  snapshotHistory: (conversationId: string) => HistorySnapshot;
  /** 发任务 / 压缩前调用：部分窗口先补齐完整活跃段，并合并未落盘的实时尾部。 */
  prepareHistorySnapshot: (conversationId: string) => Promise<HistorySnapshot>;
}

function rememberActiveForConnection(
  byConnection: Record<string, string>,
  connectionId: string,
  conversationId: string,
): Record<string, string> {
  if (byConnection[connectionId] === conversationId) return byConnection;
  return { ...byConnection, [connectionId]: conversationId };
}

function pickPreferredConversationId(
  conversations: Record<string, AgentConversation>,
  connectionId: string,
  rememberedId: string | undefined,
  occupied?: ReadonlySet<string>,
): string | null {
  // 排除子agent对话：切 SSH tab 时不自动恢复进子对话
  if (
    rememberedId &&
    !occupied?.has(rememberedId) &&
    conversations[rememberedId]?.connectionId === connectionId &&
    !conversations[rememberedId]?.parentConversationId
  ) {
    return rememberedId;
  }
  const sorted = Object.values(conversations)
    .filter((c) => c.connectionId === connectionId && !c.parentConversationId && !occupied?.has(c.id))
    .sort((a, b) => new Date(b.updatedAt).getTime() - new Date(a.updatedAt).getTime());
  return sorted[0]?.id ?? null;
}

/** 快速切换 SSH tab 时丢弃过期的 sync 结果 */
let syncActiveGeneration = 0;

/** 归档翻页每页条数。与 UI 的展示分页（AgentMessageList PAGE_SIZE）是两个
 *  恰好同值的概念：这里管一次 IPC 取多少条，那边管一次多展示多少条。 */
const EARLIER_PAGE_SIZE = MESSAGE_PAGE_SIZE;

/** 滚动和撤回查找历史共用同一个翻页请求，等待前一页真正并入消息后再找下一页。 */
const earlierLoadsInFlight = new Map<string, Promise<void>>();
type RetryAfterRollback = (conversationId: string) => void;
const truncationsInFlight = new Map<string, Set<RetryAfterRollback>>();

/** 撤回没有任务终态事件，出队和后台通知若撞上它，结束时要按最新状态重新判断。 */
export function retryAfterRollback(conversationId: string, retry: RetryAfterRollback): boolean {
  const retries = truncationsInFlight.get(conversationId);
  if (!retries) return false;
  retries.add(retry);
  return true;
}

function exclusiveRollback(rollback: ConversationState['rollbackToMessage']): ConversationState['rollbackToMessage'] {
  return async (conversationId, messageId) => {
    if (conversationIsBusy(conversationId)) throw new Error('会话正忙，请稍后再撤回');
    const retries = new Set<RetryAfterRollback>();
    truncationsInFlight.set(conversationId, retries);
    try {
      return await rollback(conversationId, messageId);
    } finally {
      truncationsInFlight.delete(conversationId);
      for (const retry of retries) queueMicrotask(() => retry(conversationId));
    }
  };
}

/** 重载后临时 id 可能已换成落库 id。 */
function sameMessage(current: AgentMessage, previous: AgentMessage): boolean {
  return messageMatchesId(current, previous.id)
    || (!!previous.dbId && messageMatchesId(current, previous.dbId));
}

/** 翻页游标和撤回目标提交前都不能被闲置回收裁掉。 */
export function conversationHistoryInFlight(id: string): boolean {
  return earlierLoadsInFlight.has(id) || truncationsInFlight.has(id);
}

/**
 * **显式**切换对话的代际令牌（历史列表点选 / 任务卡片跳转）。
 *
 * 与 `syncActiveGeneration` 分开：那一枚是「切 tab 触发的同步」，它读的是
 * `activeConversationBySession` 绑定关系 —— 而绑定关系要等显式切换真正落地
 * 才更新，共用一枚令牌会让切 tab 的同步把用户刚点的对话丢掉（同步选出来的
 * 是另一条）。所以：
 * - `switchConversation` 在确定切换时自增、`set` 前校验：慢的那次结果直接作废，
 *   否则先点消息多的 A、再点 B，A 的加载晚归就会把 active 盖回 A；
 *   自增顺带作废在飞的 sync（它算的是切换前的绑定，结论同样过期）；
 * - 可取消的历史预览在加载期间只替代旧预览，确认打开前不能让标签恢复或移除补位失效；
 * - `loadConversation` 只读不自增（它还是连接恢复流程内部用的加载器），
 *   在校验不过时放弃落地 —— 别盖掉期间发生的显式切换。
 */
let activeSelectionGeneration = 0;
let previewGeneration = 0;

function confirmSelection(sessionId?: string) {
  activeSelectionGeneration++;
  syncActiveGeneration++;
  supersedePendingBinding(sessionId ?? useSessionStore.getState().activeSessionId);
}

/** 切标签只改变显示归属；同标签另选对话才使尚未落地的绑定作废。 */
async function createAndBindConversation(
  sessionId: string, connectionId: string, title?: string, focused?: () => boolean,
): Promise<string> {
  const get = useConversationStore.getState;
  const previous = get().activeConversationBySession[sessionId];
  const selection = new AbortController();
  const supersede = () => selection.abort(new Error('对话已切换，请确认后重新发送'));
  const current = () => {
    if (get().activeConversationBySession[sessionId] !== previous) supersede();
    if (selection.signal.aborted) throw selection.signal.reason;
  };
  const tracked = !!useSessionStore.getState().sessions[sessionId];
  const inFocus = focused ?? (() => !tracked || useSessionStore.getState().activeSessionId === sessionId);
  // 手动新建也是一次显式选择，不能让先前发起的历史加载在它之后抢回来。
  if (!focused && title === undefined) {
    activeSelectionGeneration++;
    syncActiveGeneration++;
  }
  let conversation: AgentConversation;
  try {
    conversation = await createMainConversation(sessionId, connectionId, title, {
      signal: selection.signal, current, supersede, automatic: !!focused,
    });
    current();
  } catch (err) {
    if (!selection.signal.aborted) throw err;
    // 首发不能改投刚选中的另一条历史，由发送入口恢复草稿。
    if (title !== undefined) throw selection.signal.reason;
    return get().activeConversationBySession[sessionId] ?? '';
  }
  const { id } = conversation;
  const active = inFocus();
  useConversationStore.setState((state) => ({
    conversations: reorderByUpdatedAt({ ...state.conversations, [id]: conversation }),
    messages: { ...state.messages, [id]: [] },
    historyCoverage: { ...state.historyCoverage, [id]: 'complete' },
    activeConversationId: active ? id : state.activeConversationId,
    activeConversationBySession: { ...state.activeConversationBySession, [sessionId]: id },
    activeConversationByConnection: active && connectionId
      ? rememberActiveForConnection(state.activeConversationByConnection, connectionId, id)
      : state.activeConversationByConnection,
  }));
  if (title === undefined) {
    await get().loadConnectionConversations(connectionId, () => inFocus() && get().activeConversationBySession[sessionId] === id);
    useTaskStore.getState().clearConversationUnreadCompleted(id);
  }
  return id;
}

const conversationModelVersions = new Map<string, number>();

function markModelChanged(id: string) {
  conversationModelVersions.set(id, (conversationModelVersions.get(id) ?? 0) + 1);
}

/**
 * 用户中断时卡片追加的说明，按**工具声称的收尾语义**分三套
 * （`toolCatalog.interruptNoticeKind`）。选了哪一套由工具呈现表声明，这里只管
 * 文本 —— 文案是纪律，不允许推导（见下）。
 *
 * ⚠️ 三段与后端 `agent_loop.rs` 的 `interruption_notice` **逐字节一致**：同一件
 * 事，前后端任何路径触发都不能让用户看到两套说辞。改任何一段之前先改后端那
 * 份，再回来同步这里（两边都有断言钉着）。
 *
 * 本机那段必须守住两条（与 `local_bash.rs` 的超时文案同一纪律）：只说「停止
 * 等待、关闭我们这侧的读端」，**绝不能说「已终止进程」**；并指路本机自己的收尾
 * 手段（本机没有 sshd 替用户回收进程）。
 */
const INTERRUPT_NOTICE_SUFFIX: Record<InterruptNoticeKind, string> = {
  'remote-stream':
    '\n\n[用户中断：已停止等待输出并关闭 SSH 通道，但远端进程不保证已终止——只有它之后还往 stdout/stderr 写东西时，才可能因管道断开（SIGPIPE）退出；静默运行、重定向了输出、被 nohup/setsid/& 脱离的命令会继续在服务器上运行。必要时用 ps/pgrep 确认并按需 kill 清理。]',
  local:
    '\n\n[用户中断：已停止等待输出并关闭我们这侧的读端，但本机进程不保证已结束——只有它之后还往 stdout/stderr 写东西时，才可能因管道断开而退出；静默运行、重定向了输出、被 Start-Process / nohup / & 脱离的命令会继续在这台电脑上运行。要收尾就自己查了再结束：Windows 用 `Get-Process` / `tasklist` 找到它、`Stop-Process -Id <pid>` 结束；macOS/Linux 用 `ps` / `pgrep` 找到它、`kill <pid>` 结束。]',
  generic: '\n\n[用户手动中断，已停止等待结果；工具可能已执行完成]',
};

/**
 * 该对话下是否存在正在运行的任务（主 agent 或子 agent）。
 * sessionId 非空排除重启恢复的占位 task。
 *
 * 本机子任务（`local_subagent`）的 sessionId 是哨兵值：**这里要它算真任务** ——
 * 它正在跑，它那条子对话就不该被写入（哨兵值恰恰为此非空）。只有空串（重启
 * 恢复的占位 task）才不算。
 */
export function conversationHasRunningTask(conversationId: string): boolean {
  return Object.values(useTaskStore.getState().tasks).some(
    (t) =>
      t.conversationId === conversationId && !!t.sessionId && isTaskBusy(t.status),
  );
}

/**
 * 该对话是否正在手动压缩上下文（见 `taskStore.compacting`）。
 *
 * 与 `conversationHasRunningTask` 并列存在，只为「提示文案要说清是哪一种忙」；
 * 判断「能不能往这个对话写东西」一律用下面的 `conversationIsBusy`。
 */
export function conversationIsCompacting(conversationId: string): boolean {
  return !!useTaskStore.getState().compacting[conversationId];
}

export function conversationIsRollingBack(conversationId: string): boolean {
  return truncationsInFlight.has(conversationId);
}

/**
 * 该对话此刻**能不能被写入** —— 发送前保存图片、运行任务、手动压缩、撤回期间均独占。
 *
 * 这是唯一入口：任何「往这个对话写消息 / 改写它的历史」的动作（发送、`/` 命令
 * 菜单、撤回回滚、后台作业自动继续、再压一次）都必须问它，而不是自己挑一个
 * 子条件。手动压缩此前正是漏在这张表之外 —— 它不是任务，于是前端所有 busy
 * 判定都看不见它，压缩期间发出去的消息会被随后落下的压缩卡盖到后面、被归档
 * 边界（最新一张卡之前的行）从后续请求里抹掉。
 *
 * 后端 ConversationActivity 从读历史前到回合写完独占会话，覆盖启动与停止的过渡期。
 * 前端还要照顾附件准备、队列和草稿，冲突时保留尚未提交的输入。
 */
export function conversationIsBusy(conversationId: string): boolean {
  return conversationIsRollingBack(conversationId) || conversationHasActiveWork(conversationId);
}

/** 撤回自己已占用对话，翻页后仍要独立核对任务和压缩。 */
function conversationHasActiveWork(conversationId: string): boolean {
  return (
    isPreparingTaskImages(conversationId) ||
    conversationIsCompacting(conversationId) ||
    conversationHasRunningTask(conversationId)
  );
}

/**
 * 切换对话后恢复"当前活动任务"：
 * 该对话有 running task（主 agent / 子 agent）→ 设为 activeTaskId（停止按钮、
 * isRunning 随之恢复）；否则清空。
 *
 * `!!t.sessionId` 排除的是重启恢复的占位 task（空串）；本机子任务的哨兵值算
 * 真任务 —— 切回它的子对话时「停止」按钮要跟着恢复（与
 * `conversationHasRunningTask` 同一口径）。
 */
function restoreRunningTaskForConversation(conversationId: string) {
  const taskStore = useTaskStore.getState();
  taskStore.clearActiveTask();
  const running = Object.values(taskStore.tasks).find(
    (t) =>
      t.conversationId === conversationId && !!t.sessionId && isTaskBusy(t.status),
  );
  if (running) {
    useTaskStore.setState({ activeTaskId: running.id });
  }
}

function reorderByUpdatedAt(convs: Record<string, AgentConversation>): Record<string, AgentConversation> {
  const sorted = Object.values(convs).sort((a, b) => {
    // 置顶优先（与 lib/dateGrouping 的置顶分组同一口径），组内仍按更新时间倒序。
    const pinnedDiff = Number(!!b.pinned) - Number(!!a.pinned);
    if (pinnedDiff !== 0) return pinnedDiff;
    return new Date(b.updatedAt).getTime() - new Date(a.updatedAt).getTime();
  });
  const reordered: Record<string, AgentConversation> = {};
  for (const c of sorted) reordered[c.id] = c;
  return reordered;
}

/** 只有被确认移除的对话才释放绑定。尚未加载的元数据、首连中的标签保持原状。 */
function detachRemovedBindings(state: ConversationState, ids: ReadonlySet<string>) {
  if (!ids.size) return {};
  const affected = Object.entries(state.activeConversationBySession).filter(([, id]) => ids.has(id));
  if (!affected.length) return {};
  const bySession = { ...state.activeConversationBySession };
  const detached = new Set(state.detachedSessions);
  for (const [sessionId] of affected) {
    delete bySession[sessionId];
    detached.add(sessionId);
  }
  return { activeConversationBySession: bySession, detachedSessions: detached };
}

/** 只恢复真正失去绑定的当前在线标签。后台标签切回时再补位。 */
async function currentSessionForRecovery() {
  const { sessionConversationBindingManager: manager } = await import('./sessionConversationBindingManager');
  const { activeSessionId: sessionId, sessions } = useSessionStore.getState();
  const session = sessionId ? sessions[sessionId] : undefined;
  return sessionId && session?.status === 'connected' && session.configId
    ? { sessionId, connectionId: session.configId, sessionStore: useSessionStore, manager }
    : null;
}

/** 归档与删除都可能让一个标签失去对话。共用补位逻辑，加载后再核对归属。 */
async function removeConversation(conversationId: string, operation: 'archive' | 'delete') {
  const archive = operation === 'archive';
  const get = useConversationStore.getState;
  const set = useConversationStore.setState;
  const before = get();
  const selectionGeneration = activeSelectionGeneration;
  const syncGeneration = syncActiveGeneration;
  const belongsToRemoval = (id: string | null | undefined) => !!id && (
    id === conversationId || before.conversations[id]?.parentConversationId === conversationId
  );
  // 只恢复真正失去当前绑定的在线标签；后台标签切回时才分配。
  // manager 依赖 SSH/终端模块，按需加载以维持会话数据层本身的独立读取能力。
  const current = belongsToRemoval(before.activeConversationId)
    && Object.values(before.activeConversationBySession).some(belongsToRemoval)
    ? await currentSessionForRecovery()
    : null;
  const recovery = current && activeSelectionGeneration === selectionGeneration
    && syncActiveGeneration === syncGeneration && get().activeConversationId === before.activeConversationId
    && belongsToRemoval(before.activeConversationBySession[current.sessionId])
    && get().activeConversationBySession[current.sessionId] === before.activeConversationBySession[current.sessionId]
    ? current : null;
  // 先落库，失败不动当前对话和绑定。归档保留模型、计划和草稿。
  if (archive) await tauri.agentArchiveConversation(conversationId);
  else await tauri.agentDeleteConversation(conversationId);
  const archivedAt = new Date().toISOString();
  const archived = archive ? before.conversations[conversationId] : undefined;
  // 主对话与子对话一并移出默认列表。
  // 在 set 之前从当前 map 快照收集（set 后子对话条目已不存在）。
  const ids = [
    conversationId,
    ...Object.values(get().conversations)
      .filter((c) => c.parentConversationId === conversationId)
      .map((c) => c.id),
  ];
  set((state) => {
    const conversations = { ...state.conversations };
    const messages = { ...state.messages };
    const historyCoverage = { ...state.historyCoverage };
    const byConnection = { ...state.activeConversationByConnection };

    for (const id of ids) {
      if (!archive) conversationModelVersions.delete(id);
      const removed = conversations[id];
      delete conversations[id];
      delete messages[id];
      delete historyCoverage[id];
      if (removed && byConnection[removed.connectionId] === id) {
        delete byConnection[removed.connectionId];
      }
    }
    let nextActive = state.activeConversationId;
    if (state.activeConversationId != null && ids.includes(state.activeConversationId)) {
      const removed = state.conversations[conversationId];
      nextActive = removed
        ? pickPreferredConversationId(conversations, removed.connectionId, byConnection[removed.connectionId])
        : Object.keys(conversations)[0] || null;
      if (nextActive && removed) {
        byConnection[removed.connectionId] = nextActive;
      }
    }
    const list = archived && state.archivedConversations[archived.connectionId];
    return {
      ...detachRemovedBindings(state, new Set(ids)),
      archivedConversations: archived && list
        ? {
            ...state.archivedConversations,
            [archived.connectionId]: [
              { ...archived, archivedAt, pinned: false },
              ...list.filter((c) => c.id !== conversationId),
            ],
          }
        : state.archivedConversations,
      conversations,
      messages,
      historyCoverage,
      activeConversationId: nextActive,
      activeConversationByConnection: byConnection,
    };
  });
  if (archive) {
    useTaskStore.getState().clearConversationUnreadCompleted(conversationId);
    // 未关联 SSH 标签的历史预览仍加载同连接的下一条。
    const next = get().activeConversationId;
    if (!recovery && belongsToRemoval(before.activeConversationId) && next
      && activeSelectionGeneration === selectionGeneration && syncActiveGeneration === syncGeneration) {
      await get().switchConversation(next);
    }
  } else {
    for (const id of ids) {
      useTaskStore.getState().clearPlansByConversation(id);
      useTurnFoldStore.getState().clearConversation(id);
      useAgentDraftStore.getState().discard(draftKeyFor(id, null));
    }
  }

  if (recovery) {
    await recoverRemovedBinding(recovery, selectionGeneration, syncGeneration, archive ? '归档' : '删除');
  }
}

async function recoverRemovedBinding(
  recovery: NonNullable<Awaited<ReturnType<typeof currentSessionForRecovery>>>,
  selectionGeneration: number,
  syncGeneration: number,
  reason: string,
) {
  const get = useConversationStore.getState;
  const set = useConversationStore.setState;
  if (get().activeConversationBySession[recovery.sessionId]) return;
  const expectedActive = get().activeConversationId;
  const stillCurrent = () => {
    const sessions = recovery.sessionStore.getState();
    const currentSession = sessions.sessions[recovery.sessionId];
    const state = get();
    return activeSelectionGeneration === selectionGeneration
      && syncActiveGeneration === syncGeneration
      && sessions.activeSessionId === recovery.sessionId
      && currentSession?.status === 'connected'
      && currentSession.configId === recovery.connectionId
      // 连续删除会让默认回退页再次变化；显式切换仍由上面的意图代际拦截。
      && (state.activeConversationId === expectedActive
        || (!!expectedActive && !state.conversations[expectedActive]))
      && !state.activeConversationBySession[recovery.sessionId];
  };
  try {
    while (stillCurrent()) {
      const replacement = await recovery.manager.prepareReplacementAfterRemoval(
        recovery.sessionId, recovery.connectionId, stillCurrent,
      );
      if (!replacement || !stillCurrent()) return;
      const { conversation, created } = replacement;
      const id = conversation.id;
      // 与 syncActiveToSession 的热路径一致：已有缓存/在飞对话不重载，冷历史先拉齐。
      const needsLoad = !created && !get().messages[id]?.length && !conversationIsBusy(id);
      const [activeRes, storedPlans] = needsLoad
        ? await Promise.all([
          tauri.agentLoadActiveMessages(id),
          tauri.agentLoadPlansByConversation(id),
        ])
        : [null, null];
      if (!stillCurrent()) return;
      if ((!created && !get().conversations[id])
        || recovery.manager.getOccupiedConversationIds(recovery.sessionId).has(id)) {
        continue; // 等待期间候选被删或被别的标签占用，按同一规则重新挑选。
      }
      const preserveLive = conversationIsBusy(id) || !!get().messages[id]?.length;
      const loadedMessages = activeRes && !preserveLive
        ? clearIntermediateReasoning(activeRes.messages.map(storedMessageToAgentMessage))
        : null;
      // 占用检查与提交之间没有 await，不会双重绑定，也不会覆盖后来产生的消息。
      set((state) => ({
        conversations: created && !state.conversations[id]
          ? reorderByUpdatedAt({ ...state.conversations, [id]: conversation })
          : state.conversations,
        messages: loadedMessages || (created && !state.messages[id])
          ? { ...state.messages, [id]: loadedMessages ?? [] }
          : state.messages,
        hasEarlierMessages: activeRes && !preserveLive
          ? { ...state.hasEarlierMessages, [id]: activeRes.hasEarlier }
          : state.hasEarlierMessages,
        historyCoverage: activeRes && !preserveLive
          ? {
              ...state.historyCoverage,
              [id]: coverageForDisplayResult(activeRes.activeTruncated),
            }
          : created && !state.messages[id]
            ? { ...state.historyCoverage, [id]: 'complete' as const }
            : state.historyCoverage,
        activeConversationId: id,
        activeConversationBySession: { ...state.activeConversationBySession, [recovery.sessionId]: id },
        activeConversationByConnection: rememberActiveForConnection(
          state.activeConversationByConnection, recovery.connectionId, id,
        ),
      }));
      if (storedPlans && !preserveLive) useTaskStore.getState().loadPersistedPlans(id, storedPlans);
      restoreRunningTaskForConversation(id);
      useTaskStore.getState().clearConversationUnreadCompleted(id);
      return;
    }
  } catch (error) {
    // 操作已提交，恢复失败不能让全局历史页误判操作失败。
    if (stillCurrent()) {
      const state = get();
      const draftConversationId = draftConversationIdFor({
        activeConversationId: state.activeConversationId,
        conversations: state.conversations,
        activeConversationBySession: state.activeConversationBySession,
        activeSessionId: recovery.sessionId,
        activeConfigId: recovery.connectionId,
      });
      useAgentDraftStore.getState().setNotice(
        draftKeyFor(draftConversationId, recovery.sessionId),
        `会话已${reason}，但自动打开会话失败：${getErrorMessage(error)}。请新建会话或从历史记录重新选择。`,
      );
    }
  }
}

/** 显式选中与后台恢复共用读档。只在提交前确认选择仍有效，再切标签、改绑定和展示。 */
async function loadAndSelectConversation(
  conversationId: string,
  sessionId: string | undefined,
  intent: 'switch' | 'load',
  stillCurrent?: ConversationSelectionGuard,
): Promise<{ targetSessionId: string | null } | void> {
  const get = useConversationStore.getState;
  const preview = stillCurrent ? ++previewGeneration : undefined;
  if (intent === 'switch' && !stillCurrent) confirmSelection(sessionId);
  const generation = activeSelectionGeneration;
  const superseded = () => activeSelectionGeneration !== generation
    || (preview !== undefined && preview !== previewGeneration);
  const before = get();
  const known = before.conversations[conversationId];
  const guarded = typeof stillCurrent === 'object' ? stillCurrent : undefined;
  const running = conversationIsBusy(conversationId);
  const response = await Promise.all([
    running ? null : tauri.agentLoadActiveMessages(conversationId),
    running ? null : tauri.agentLoadPlansByConversation(conversationId),
    // 重启后从任务卡片跳转子对话时，输入区需要元数据才能显示「返回主对话」。
    known || guarded ? null : tauri.agentGetConversation(conversationId).catch(() => null),
    intent === 'switch' && sessionId ? import('./sessionConversationBindingManager') : null,
  ]).catch((error) => {
    if (stillCurrent && superseded()) return null;
    throw error;
  });
  if (!response || superseded()) return;
  const [activeRes, storedPlans, loadedMeta, bindings] = response;
  const meta = guarded ? await guarded.validate() : loadedMeta;
  if (guarded && (superseded() || meta?.id !== conversationId)) return;
  const current = get();
  if (known && !current.conversations[conversationId]) return;
  if (intent === 'load' && current.activeConversationId !== before.activeConversationId
    && current.activeConversationId !== conversationId) return;
  if (stillCurrent) {
    const commit = typeof stillCurrent === 'function' ? stillCurrent : stillCurrent.beforeCommit;
    if (!commit()) return;
    confirmSelection(sessionId);
  }

  const redirected = bindings?.sessionConversationBindingManager.focusOccupyingSession(
    conversationId, sessionId ?? null,
  );
  const targetSessionId = redirected ?? sessionId;
  // 加载中开始发送、撤回或补页时，保留实时消息和对应的翻页、覆盖与计划状态。
  const loaded = activeRes && !conversationIsBusy(conversationId)
    && get().messages[conversationId] === before.messages[conversationId]
    ? activeRes : null;
  useConversationStore.setState((state) => {
    const existing = state.conversations[conversationId];
    const connectionId = existing?.connectionId ?? meta?.connectionId;
    return {
      conversations: meta && !existing ? { ...state.conversations, [meta.id]: meta } : state.conversations,
      ...(loaded ? {
        messages: {
          ...state.messages,
          [conversationId]: clearIntermediateReasoning(loaded.messages.map(storedMessageToAgentMessage)),
        },
        hasEarlierMessages: { ...state.hasEarlierMessages, [conversationId]: loaded.hasEarlier },
        historyCoverage: {
          ...state.historyCoverage,
          [conversationId]: coverageForDisplayResult(loaded.activeTruncated),
        },
      } : {}),
      activeConversationId: conversationId,
      activeConversationBySession: targetSessionId
        ? { ...state.activeConversationBySession, [targetSessionId]: conversationId }
        : state.activeConversationBySession,
      activeConversationByConnection: connectionId
        ? rememberActiveForConnection(state.activeConversationByConnection, connectionId, conversationId)
        : state.activeConversationByConnection,
    };
  });
  if (loaded) useTaskStore.getState().loadPersistedPlans(conversationId, storedPlans ?? []);
  restoreRunningTaskForConversation(conversationId);
  useTaskStore.getState().clearConversationUnreadCompleted(conversationId);
  return { targetSessionId: targetSessionId ?? null };
}

export const useConversationStore = create<ConversationState>((set, get) => ({
  conversations: {},
  messages: {},
  hasEarlierMessages: {},
  historyCoverage: {},
  activeConversationId: null,
  activeConversationByConnection: {},
  activeConversationBySession: {},
  detachedSessions: new Set(),
  archivedConversations: {},
  archivedLoading: {},

  bindConversationToSession: (sessionId: string, conversationId: string, connectionId?: string) => {
    set((state) => {
      const bySession = { ...state.activeConversationBySession, [sessionId]: conversationId };
      const connId = connectionId || state.conversations[conversationId]?.connectionId;
      const byConn = connId
        ? rememberActiveForConnection(state.activeConversationByConnection, connId, conversationId)
        : state.activeConversationByConnection;
      return {
        activeConversationBySession: bySession,
        activeConversationByConnection: byConn,
      };
    });
  },

  unbindSessionConversation: (sessionId: string) => {
    set((state) => {
      if (!state.activeConversationBySession[sessionId] && !state.detachedSessions.has(sessionId)) return state;
      const bySession = { ...state.activeConversationBySession };
      delete bySession[sessionId];
      const detachedSessions = new Set(state.detachedSessions);
      detachedSessions.delete(sessionId);
      return { activeConversationBySession: bySession, detachedSessions };
    });
  },

  addMessage: (message: AgentMessage) => {
    const convId = get().activeConversationId;
    if (!convId) return;
    set((state) => ({
      messages: {
        ...state.messages,
        [convId]: [...(state.messages[convId] || []), message],
      },
    }));
  },

  clearMessages: () => {
    const convId = get().activeConversationId;
    if (!convId) return;
    set((state) => ({
      messages: { ...state.messages, [convId]: [] },
      historyCoverage: { ...state.historyCoverage, [convId]: 'unloaded' },
    }));
  },

  newConversation: (sessionId, connectionId, focused) =>
    createAndBindConversation(sessionId, connectionId, undefined, focused),

  switchConversation: (conversationId, sessionId, stillCurrent) =>
    loadAndSelectConversation(conversationId, sessionId, 'switch', stillCurrent),

  loadConversation: async (conversationId, sessionId) => {
    await loadAndSelectConversation(conversationId, sessionId, 'load');
  },

  loadEarlierHistory: async (conversationId: string) => {
    const current = get().messages[conversationId] || [];
    if (current.length === 0) return;
    const oldest = current[0];
    if (!oldest.dbId) return; // 只有实时骨架时由续派补历史，不能把临时 id 当数据库游标。
    const pending = earlierLoadsInFlight.get(conversationId);
    if (pending) return pending;
    const oldestMessageId = oldest.dbId;

    const load = tauri.agentLoadEarlierMessages(
      conversationId,
      oldestMessageId,
      EARLIER_PAGE_SIZE,
    ).then(({ messages: earlierStored, hasMore }) => {
      const existing = get().messages[conversationId] || [];
      // 等待期间可能因重开对话或发送补齐而换了页首。旧页不能跨过缺口拼到新窗口。
      if (existing[0]?.dbId !== oldestMessageId) return;
      const page = prependStoredPage(earlierStored, existing, storedMessageToAgentMessage);
      if (!page.added) {
        // 锚点失效也会返回空页，不能据此断定部分历史已补齐。
        set({ hasEarlierMessages: { ...get().hasEarlierMessages, [conversationId]: false } });
        return;
      }
      const merged = clearIntermediateReasoning(page.messages);
      if (page.expandedTurn) {
        useTurnFoldStore.getState().expandTurn(conversationId, page.expandedTurn);
      }
      set((state) => {
        const wasPartial = state.historyCoverage[conversationId] === 'partial';
        const completedActive = wasPartial && (!hasMore || merged.some(isHistoryCheckpoint));
        return {
          messages: {
            ...state.messages,
            [conversationId]: merged,
          },
          hasEarlierMessages: {
            ...state.hasEarlierMessages,
            // 后端说还有就还有；超大回合可能以严格页到达，前端负责继承展开状态。
            [conversationId]: hasMore,
          },
          historyCoverage: completedActive
            ? { ...state.historyCoverage, [conversationId]: 'complete' as const }
            : state.historyCoverage,
        };
      });
    }).catch((err) => {
      console.error('[conversationStore] loadEarlierHistory failed:', err);
    }).finally(() => {
      earlierLoadsInFlight.delete(conversationId);
    });
    earlierLoadsInFlight.set(conversationId, load);
    return load;
  },

  renameConversation: async (conversationId: string, title: string) => {
    const trimmed = title.trim();
    if (!trimmed) return;
    await tauri.agentRenameConversation(conversationId, trimmed);
    const now = new Date().toISOString();
    set((state) => {
      const conv = state.conversations[conversationId];
      if (!conv) return state;
      const updated = { ...conv, title: trimmed, updatedAt: now };
      return {
        conversations: reorderByUpdatedAt({
          ...state.conversations,
          [conversationId]: updated,
        }),
      };
    });
  },

  /**
   * 置顶/取消置顶会话。与 `renameConversation` 同一模式：**先 await 后端成功，
   * 再改本地**（后端才是权威，失败就不动本地，避免 UI 与磁盘不一致）。
   */
  setConversationPinned: async (conversationId: string, pinned: boolean) => {
    await tauri.agentSetConversationPinned(conversationId, pinned);
    set((state) => {
      const conv = state.conversations[conversationId];
      if (!conv) return state;
      return {
        conversations: reorderByUpdatedAt({
          ...state.conversations,
          [conversationId]: { ...conv, pinned },
        }),
      };
    });
  },

  /** 加载某连接的归档列表（归档视图打开时调用）。失败只影响归档视图，不抛出。 */
  loadArchivedConversations: async (connectionId: string) => {
    set((s) => ({ archivedLoading: { ...s.archivedLoading, [connectionId]: true } }));
    try {
      const convs = await tauri.agentListArchivedConversations(connectionId);
      set((s) => ({
        archivedConversations: { ...s.archivedConversations, [connectionId]: convs },
      }));
      return convs;
    } catch (err) {
      console.error(
        '[conversationStore] loadArchivedConversations failed:',
        getErrorMessage(err),
      );
      return [];
    } finally {
      set((s) => {
        const next = { ...s.archivedLoading };
        delete next[connectionId];
        return { archivedLoading: next };
      });
    }
  },

  archiveConversation: async (conversationId: string) => {
    const { conversations } = get();
    if (!conversations[conversationId]) return;
    const busy = Object.values(conversations).some((c) =>
      (c.id === conversationId || c.parentConversationId === conversationId) && conversationIsBusy(c.id));
    if (busy) throw new Error('该会话正在运行，请先停止任务再归档');
    await removeConversation(conversationId, 'archive');
  },

  /** 恢复归档会话：拉回元数据并重新并入默认列表（不自动切过去）。 */
  unarchiveConversation: async (conversationId: string) => {
    await tauri.agentUnarchiveConversation(conversationId);
    const conv = await tauri.agentGetConversation(conversationId);
    set((state) => {
      const list = state.archivedConversations[conv.connectionId] ?? [];
      return {
        conversations: reorderByUpdatedAt({ ...state.conversations, [conv.id]: conv }),
        messages: state.messages[conv.id]
          ? state.messages
          : { ...state.messages, [conv.id]: [] },
        archivedConversations: {
          ...state.archivedConversations,
          [conv.connectionId]: list.filter((c) => c.id !== conv.id),
        },
      };
    });
  },

  /** 永久删除（仅归档视图）：走原有硬删逻辑，再把归档缓存里的条目摘掉。 */
  deleteArchivedConversation: async (conversationId: string) => {
    await get().deleteConversation(conversationId);
    set((state) => {
      const archivedConversations: Record<string, AgentConversation[]> = {};
      for (const [connId, list] of Object.entries(state.archivedConversations)) {
        archivedConversations[connId] = list.filter((c) => c.id !== conversationId);
      }
      return { archivedConversations };
    });
  },

  forkConversation: async (conversationId: string, anchor?: ForkAnchorRef | null) => {
    const forked = await tauri.agentForkConversation(
      conversationId,
      anchor?.messageId ?? null,
      anchor?.turnStartedAt ?? null,
    );
    set((state) => ({
      conversations: reorderByUpdatedAt({ ...state.conversations, [forked.id]: forked }),
    }));
    return forked;
  },

  setConversationModel: (conversationId, modelId, onWarning, scope) =>
    selectConversationModel(conversationId, modelId, (reasoningEffort) => {
      set((state) => {
        const conv = state.conversations[conversationId];
        if (!conv) return state;
        const conversations = { ...state.conversations };
        if (scope !== 'conversationOnly') keepExistingModels(conversations, conversationId, modelId, markModelChanged);
        markModelChanged(conversationId);
        conversations[conversationId] = { ...conv, modelId, reasoningEffort };
        return { conversations };
      });
    }, onWarning, scope),

  setConversationEffort: async (conversationId: string, reasoningEffort: string | null) => {
    // 档位归属当前生效模型（会话记忆 → 全局最近使用 → 首个），按
    // 「会话 × 模型」双维写入后端（内存 + efforts_json 落盘，重启记住；
    // 任务启动时据此注入）
    const effModelId = effectiveModelId(
      useSettingsStore.getState().settings.llmRegistry,
      get().conversations[conversationId]?.modelId,
    );
    if (!effModelId) return; // 无模型可归属：不记录（UI 无模型时也不会显示选择器）
    await tauri.agentSetSessionEffort(conversationId, effModelId, reasoningEffort);
    // 本地 conv.reasoningEffort 同步（UI 读取点；load 时后端 overlay 也会带回来）
    set((state) => {
      const conv = state.conversations[conversationId];
      if (!conv) return state;
      // 保存期间可能切换了模型；旧模型的持久化结果不能覆盖新模型的显示档位。
      const currentModelId = effectiveModelId(
        useSettingsStore.getState().settings.llmRegistry,
        conv.modelId,
      );
      if (currentModelId !== effModelId) return state;
      return {
        conversations: {
          ...state.conversations,
          [conversationId]: { ...conv, reasoningEffort: reasoningEffort ?? null },
        },
      };
    });
  },

  deleteConversation: (conversationId) => removeConversation(conversationId, 'delete'),

  rollbackToMessage: exclusiveRollback(async (conversationId, messageId) => {
    const hadConversation = !!get().conversations[conversationId];
    let msgs = get().messages[conversationId] || [];
    const previousTail = msgs[msgs.length - 1];
    let index = msgs.findIndex((m) => messageMatchesId(m, messageId));
    // 目标不在当前活跃切片中：逐页补齐更早历史再寻找（归档现在是真分页，
    // 一次补页未必能覆盖目标所在位置）
    // 若目标就是页首，先取回上一页，避免截断后连向前翻的游标也一起消失。
    while (index <= 0 && get().hasEarlierMessages[conversationId]) {
      const cursor = msgs[0]?.dbId;
      if (!cursor) break;
      await get().loadEarlierHistory(conversationId);
      msgs = get().messages[conversationId] || [];
      index = msgs.findIndex((m) => messageMatchesId(m, messageId));
      if (msgs[0]?.dbId === cursor) {
        // 翻页失败时截掉页首就再也没有游标可重试。真正的空页会清掉 hasEarlier。
        if (index === 0 && get().hasEarlierMessages[conversationId]) {
          throw new Error('未能加载更早的消息，请稍后再撤回');
        }
        break;
      }
    }
    if (index < 0) {
      throw new Error('消息不存在');
    }

    const target = msgs[index];
    if (target.role !== 'user') {
      throw new Error('只能撤回用户消息');
    }

    if (conversationHasActiveWork(conversationId)) {
      throw new Error('会话正忙，请稍后再撤回');
    }
    // 补页只会向前追加。若尾部已变，即使新任务已经结束，也不能按旧时间截断。
    const tail = msgs[msgs.length - 1];
    if (previousTail && !sameMessage(tail, previousTail)) {
      throw new Error('会话有新消息，请确认后再撤回');
    }
    const removedCount = msgs.length - index;
    const truncateResult = await tauri.agentTruncateConversation(conversationId, target.timestamp);

    // 删除或断线清理过的缓存不能被迟到结果重建；草稿是否仍可恢复由其 owner 判定。
    // 只依据明确的「存在 → 移除」，兼容只有消息缓存的旧调用。
    if (!hadConversation || get().conversations[conversationId]) {
      set((state) => {
        // 后端截断期间可能向前翻了页，也可能重开对话把临时 id 换成了落库 id。
        // 只按同一条消息重新定位；新窗口已经没有它时不能按旧下标再截一次。
        const current = state.messages[conversationId];
        const cut = current?.findIndex((row) => sameMessage(row, target));
        if (cut == null || cut < 0) return state;
        const remaining = current.slice(0, cut);
        // 撤回到压缩卡之前时，尚未翻到的归档重新成为活跃历史。
        const needsPrefix = state.hasEarlierMessages[conversationId] && !remaining.some(isHistoryCheckpoint);
        return {
          messages: { ...state.messages, [conversationId]: remaining },
          historyCoverage: needsPrefix
            ? { ...state.historyCoverage, [conversationId]: 'partial' as const }
            : state.historyCoverage,
        };
      });

      // 仅当后端按快照调整过 plan 时同步 UI；旧数据无快照则不动 plan
      if (truncateResult.planAdjusted) {
        useTaskStore.getState().applyPlanAfterTruncate(
          conversationId,
          truncateResult.plan ?? null,
          truncateResult.planTaskId ?? null,
        );
      }
    }

    const userInput = validateUserInput(target.content, target.userInput);
    return {
      prompt: userInput ? userInput.text : target.content,
      removedCount: truncateResult.deletedMessages || removedCount,
      imagePaths: target.imagePaths ?? [],
      ...(userInput ? { userInput } : {}),
    };
  }),

  clearConnectionConversations: (connectionId: string) => {
    const convs = get().conversations;
    const toRemove = Object.values(convs)
      .filter((c) => c.connectionId === connectionId)
      .map((c) => c.id);
    set((state) => {
      const conversations = { ...state.conversations };
      const messages = { ...state.messages };
      const historyCoverage = { ...state.historyCoverage };
      for (const id of toRemove) {
        conversationModelVersions.delete(id);
        delete conversations[id];
        delete messages[id];
        delete historyCoverage[id];
      }
      const byConnection = { ...state.activeConversationByConnection };
      delete byConnection[connectionId];
      return {
        conversations,
        messages,
        historyCoverage,
        activeConversationId:
          state.activeConversationId && toRemove.includes(state.activeConversationId)
            ? Object.keys(conversations)[0] || null
            : state.activeConversationId,
        activeConversationByConnection: byConnection,
      };
    });
  },

  loadConnectionConversations: async (connectionId: string, focused = () => true) => {
    const modelVersionsAtRequest = new Map(conversationModelVersions);
    const knownAtRequest = get().conversations;
    const convs = await tauri.agentListConversationsByConnection(connectionId);
    let activeConversationId: string | null = null;
    const before = get();
    const selectionGeneration = activeSelectionGeneration;
    const syncGeneration = syncActiveGeneration;
    // 这里返回该连接完整的未归档主对话列表。不能根据分页消息、搜索结果或旧快照
    // 判断新建对话已被移除，子对话也只在所属主对话确认移除时一并清理。
    const incoming = new Set(convs.map((c) => c.id));
    const toRemove = new Set<string>();
    for (const c of Object.values(before.conversations)) {
      const known = knownAtRequest[c.id];
      if (c.connectionId === connectionId && !c.parentConversationId
        && known?.connectionId === connectionId && !known.parentConversationId
        && !incoming.has(c.id)) toRemove.add(c.id);
    }
    if (toRemove.size) {
      for (const c of Object.values(before.conversations)) {
        if (c.parentConversationId && toRemove.has(c.parentConversationId)) toRemove.add(c.id);
      }
    }
    const detached = detachRemovedBindings(before, toRemove);
    set((state) => {
      const newConversations: Record<string, AgentConversation> = { ...state.conversations };
      // 列表只登记元数据。未打开和已回收的对话不建空数组，避免流式更新每帧复制整份历史列表。
      let newMessages: Record<string, AgentMessage[]> | undefined;
      const historyCoverage = toRemove.size ? { ...state.historyCoverage } : state.historyCoverage;
      const hasEarlierMessages = toRemove.size ? { ...state.hasEarlierMessages } : state.hasEarlierMessages;
      const byConnection = { ...state.activeConversationByConnection };

      for (const id of toRemove) {
        conversationModelVersions.delete(id);
        delete newConversations[id];
        delete historyCoverage[id];
        delete hasEarlierMessages[id];
        if (state.messages[id]) {
          newMessages ??= { ...state.messages };
          delete newMessages[id];
        }
        if (byConnection[connectionId] === id) {
          delete byConnection[connectionId];
        }
      }

      for (const conv of convs) {
        const local = newConversations[conv.id];
        const modelChangedWhileLoading = local
          && conversationModelVersions.get(conv.id) !== modelVersionsAtRequest.get(conv.id);
        newConversations[conv.id] = modelChangedWhileLoading
          ? {
            ...conv,
            modelId: local.modelId,
            reasoningEffort: local.reasoningEffort,
            contextWindow: local.contextWindow,
          }
          : conv;
      }

      // 仅当「当前 active 属于本 connection」时保留；跨 connection 的 active 不抢（由 syncActiveToConnection 切换）
      const currentActive = state.activeConversationId;
      const activeBelongsHere =
        !!currentActive && newConversations[currentActive]?.connectionId === connectionId;
      const preferred = pickPreferredConversationId(
        newConversations,
        connectionId,
        byConnection[connectionId],
      );
      const firstConvId = convs.length > 0 ? convs[0].id : null;

      if (currentActive && toRemove.has(currentActive)) {
        // 不能先展示另一个 SSH 标签占用的对话，补位会排除这些对话。
        activeConversationId = null;
      } else if (focused() && (!currentActive || activeBelongsHere)) {
        activeConversationId = activeBelongsHere
          ? currentActive!
          : preferred || firstConvId || null;
        if (activeConversationId) {
          byConnection[connectionId] = activeConversationId;
        }
      } else {
        // 当前 UI 在别的 connection 上：只合并本 connection 的列表
        activeConversationId = currentActive;
        if (preferred) {
          byConnection[connectionId] = preferred;
        } else if (firstConvId) {
          byConnection[connectionId] = firstConvId;
        }
      }

      return {
        conversations: reorderByUpdatedAt(newConversations),
        messages: newMessages ?? state.messages,
        historyCoverage,
        hasEarlierMessages,
        ...detached,
        activeConversationId,
        activeConversationByConnection: byConnection,
      };
    });

    if (detached.activeConversationBySession) {
      const recovery = await currentSessionForRecovery();
      if (recovery?.connectionId === connectionId
        && toRemove.has(before.activeConversationBySession[recovery.sessionId])) {
        await recoverRemovedBinding(recovery, selectionGeneration, syncGeneration, '移出当前列表');
        return;
      }
    }
    if (focused() && activeConversationId && !get().messages[activeConversationId]?.length) {
      const activeConv = get().conversations[activeConversationId];
      if (activeConv?.connectionId === connectionId) {
        await get().loadConversation(activeConversationId);
      }
    }
  },

  syncActiveToSession: async (sessionId: string, connectionId: string) => {
    const myGeneration = ++syncActiveGeneration;
    const boundConvId = get().activeConversationBySession[sessionId];
    // 面板可能先于连接成功回调挂载，甚至拿到临时标签 id。普通标签只恢复已有绑定，
    // 首次分配统一由 sessionConversationBindingManager 排除被占用的对话。调试会话没有连接回调。
    const stillTarget = () => syncActiveGeneration === myGeneration
      && get().activeConversationBySession[sessionId] === boundConvId;
    if (!boundConvId && !isDebugSession(sessionId) && !isDebugConnection(connectionId)) {
      if (get().detachedSessions.has(sessionId)) {
        const { sessionConversationBindingManager } = await import('./sessionConversationBindingManager');
        if (stillTarget()) await sessionConversationBindingManager.onSessionReconnected(sessionId);
      }
      return;
    }

    const restoreActiveTaskForConversation = (conversationId: string) => {
      if (syncActiveGeneration !== myGeneration || get().activeConversationBySession[sessionId] !== conversationId) return;
      restoreRunningTaskForConversation(conversationId);
    };

    const applyActive = (
      conversationId: string,
      msgs?: AgentMessage[],
      hasEarlier?: boolean,
      coverage?: HistoryCoverage,
    ) => {
      if (!stillTarget()) return false;
      set((s) => ({
        ...(msgs
          ? { messages: { ...s.messages, [conversationId]: msgs } }
          : {}),
        ...(hasEarlier === undefined
          ? {}
          : { hasEarlierMessages: { ...s.hasEarlierMessages, [conversationId]: hasEarlier } }),
        ...(coverage
          ? { historyCoverage: { ...s.historyCoverage, [conversationId]: coverage } }
          : {}),
        activeConversationId: conversationId,
        activeConversationBySession: {
          ...s.activeConversationBySession,
          [sessionId]: conversationId,
        },
        activeConversationByConnection: rememberActiveForConnection(
          s.activeConversationByConnection,
          connectionId,
          conversationId,
        ),
      }));
      return syncActiveGeneration === myGeneration;
    };

    if (!boundConvId || !get().conversations[boundConvId]) {
      await get().loadConnectionConversations(connectionId, stillTarget);
      if (!stillTarget()) return;
    }

    const afterLoad = get();
    if (boundConvId && !afterLoad.conversations[boundConvId]) return;
    const preferred = boundConvId ?? pickPreferredConversationId(
      afterLoad.conversations,
      connectionId,
      afterLoad.activeConversationByConnection[connectionId],
    );

    if (!preferred) {
      if (afterLoad.activeConversationId && stillTarget()) {
        const stillOther =
          afterLoad.conversations[afterLoad.activeConversationId]?.connectionId !== connectionId;
        if (stillOther) {
          set({ activeConversationId: null });
          useTaskStore.getState().clearActiveTask();
        }
      }
      return;
    }

    if (boundConvId && afterLoad.activeConversationId === boundConvId) {
      restoreActiveTaskForConversation(boundConvId);
      return;
    }

    const cached = afterLoad.messages[preferred];
    if (cached?.length) {
      if (!applyActive(preferred)) return;
      restoreActiveTaskForConversation(preferred);
      return;
    }

    const [activeRes, storedPlans] = await Promise.all([
      tauri.agentLoadActiveMessages(preferred),
      tauri.agentLoadPlansByConversation(preferred),
    ]);
    if (!stillTarget()) return;
    const msgs: AgentMessage[] = clearIntermediateReasoning(activeRes.messages.map(storedMessageToAgentMessage));
    if (!applyActive(preferred, msgs, activeRes.hasEarlier, coverageForDisplayResult(activeRes.activeTruncated))) return;
    useTaskStore.getState().loadPersistedPlans(preferred, storedPlans);
    restoreActiveTaskForConversation(preferred);
  },

  syncActiveToConnection: async (connectionId: string, sessionId?: string) => {
    if (sessionId) {
      return get().syncActiveToSession(sessionId, connectionId);
    }
    const myGeneration = ++syncActiveGeneration;
    const stillTarget = () => syncActiveGeneration === myGeneration;

    const restoreActiveTaskForConversation = (conversationId: string) => {
      if (!stillTarget()) return;
      restoreRunningTaskForConversation(conversationId);
    };

    const applyActive = (
      conversationId: string,
      msgs?: AgentMessage[],
      hasEarlier?: boolean,
      coverage?: HistoryCoverage,
    ) => {
      if (!stillTarget()) return false;
      set((s) => ({
        ...(msgs
          ? { messages: { ...s.messages, [conversationId]: msgs } }
          : {}),
        ...(hasEarlier === undefined
          ? {}
          : { hasEarlierMessages: { ...s.hasEarlierMessages, [conversationId]: hasEarlier } }),
        ...(coverage
          ? { historyCoverage: { ...s.historyCoverage, [conversationId]: coverage } }
          : {}),
        activeConversationId: conversationId,
        activeConversationByConnection: rememberActiveForConnection(
          s.activeConversationByConnection,
          connectionId,
          conversationId,
        ),
      }));
      return stillTarget();
    };

    const state = get();
    const current = state.activeConversationId
      ? state.conversations[state.activeConversationId]
      : null;
    if (current?.connectionId === connectionId) {
      if (state.activeConversationId && stillTarget()) {
        set({
          activeConversationByConnection: rememberActiveForConnection(
            state.activeConversationByConnection,
            connectionId,
            state.activeConversationId,
          ),
        });
      }
      return;
    }

    await get().loadConnectionConversations(connectionId);
    if (!stillTarget()) return;

    const afterLoad = get();
    const preferred = pickPreferredConversationId(
      afterLoad.conversations,
      connectionId,
      afterLoad.activeConversationByConnection[connectionId],
    );

    if (!preferred) {
      // 该 connection 无对话：清空 active，避免仍显示其它主机的聊天
      if (afterLoad.activeConversationId && stillTarget()) {
        const stillOther =
          afterLoad.conversations[afterLoad.activeConversationId]?.connectionId !== connectionId;
        if (stillOther) {
          set({ activeConversationId: null });
          useTaskStore.getState().clearActiveTask();
        }
      }
      return;
    }

    const cached = afterLoad.messages[preferred];
    if (cached?.length) {
      if (!applyActive(preferred)) return;
      restoreActiveTaskForConversation(preferred);
      return;
    }

    // 不走 loadConversation：它会无条件改 active，竞态下会盖掉更新的 tab。
    // 活跃窗口加载（同 syncActiveToSession）：冷路径不再隐式全量拉归档。
    const [activeRes, storedPlans] = await Promise.all([
      tauri.agentLoadActiveMessages(preferred),
      tauri.agentLoadPlansByConversation(preferred),
    ]);
    if (!stillTarget()) return;
    const msgs: AgentMessage[] = clearIntermediateReasoning(activeRes.messages.map(storedMessageToAgentMessage));
    if (!applyActive(preferred, msgs, activeRes.hasEarlier, coverageForDisplayResult(activeRes.activeTruncated))) return;
    useTaskStore.getState().loadPersistedPlans(preferred, storedPlans);
    restoreActiveTaskForConversation(preferred);
  },

  getCurrentMessages: () => {
    const convId = get().activeConversationId;
    if (!convId) return [];
    return get().messages[convId] || [];
  },

  ensureConversation: async (sessionId: string, connectionId: string, fallbackTitle: string) => {
    // 首次发送可能早于面板恢复。无论正在显示还是连接上次记住的对话，都须排除其他标签占用。
    const { sessionConversationBindingManager } = await import('./sessionConversationBindingManager');
    const occupied = sessionConversationBindingManager.getOccupiedConversationIds(sessionId);
    const { activeConversationId, conversations } = get();
    const activeConv = activeConversationId ? conversations[activeConversationId] : null;
    const activeMatches =
      !!activeConversationId &&
      !!activeConv &&
      !occupied.has(activeConv.parentConversationId ?? activeConversationId) &&
      (!connectionId || activeConv.connectionId === connectionId);

    let conversationId: string;

    if (!activeMatches) {
      // 优先检查本 session 已有记忆
      const boundId = get().activeConversationBySession[sessionId];
      const preferred = (boundId && !occupied.has(boundId) && conversations[boundId] && !conversations[boundId].parentConversationId)
        ? boundId
        : (connectionId
            ? pickPreferredConversationId(
                conversations,
                connectionId,
                get().activeConversationByConnection[connectionId],
                occupied,
              )
            : null);

      if (preferred) {
        conversationId = preferred;
        set((state) => ({
          activeConversationId: preferred,
          activeConversationBySession: {
            ...state.activeConversationBySession,
            [sessionId]: preferred,
          },
          activeConversationByConnection: connectionId
            ? rememberActiveForConnection(state.activeConversationByConnection, connectionId, preferred)
            : state.activeConversationByConnection,
        }));
        // 复用已有对话时若本地无消息，先从 DB 拉齐活跃段（LLM 历史只取
        // 最新压缩卡之后的内容，这里拉齐窗口即可，归档交给翻页），避免
        // LLM 历史为空
        if (!get().messages[preferred]?.length) {
          const activeRes = await tauri.agentLoadActiveMessages(preferred);
          if (get().activeConversationId === preferred) {
            const msgs = clearIntermediateReasoning(activeRes.messages.map(storedMessageToAgentMessage));
            set((state) => ({
              messages: { ...state.messages, [preferred]: msgs },
              hasEarlierMessages: {
                ...state.hasEarlierMessages,
                [preferred]: activeRes.hasEarlier,
              },
              historyCoverage: {
                ...state.historyCoverage,
                [preferred]: coverageForDisplayResult(activeRes.activeTruncated),
              },
            }));
          }
        }
      } else {
        return createAndBindConversation(sessionId, connectionId, fallbackTitle.slice(0, 30));
      }
    } else {
      conversationId = activeConversationId!;
      set((state) => ({
        activeConversationBySession: {
          ...state.activeConversationBySession,
          [sessionId]: conversationId,
        },
      }));
      const conv = get().conversations[conversationId];
      if (conv && conv.title === '新会话') {
        const newTitle = fallbackTitle.slice(0, 30);
        set((state) => ({
          conversations: {
            ...state.conversations,
            [conversationId]: { ...conv, title: newTitle },
          },
        }));
      }
    }

    return conversationId;
  },

  appendMessages: (conversationId: string, messages: AgentMessage[]) => {
    const previousTime = get().conversations[conversationId]?.updatedAt;
    const now = new Date().toISOString();
    set((state) => {
      const conv = state.conversations[conversationId];
      const nextConvs = conv
        ? reorderByUpdatedAt({
            ...state.conversations,
            [conversationId]: { ...conv, updatedAt: now },
          })
        : state.conversations;
      return {
        conversations: nextConvs,
        messages: {
          ...state.messages,
          [conversationId]: [...(state.messages[conversationId] || []), ...messages],
        },
      };
    });
    return () => set((state) => {
      const current = state.messages[conversationId];
      if (!current) return state;
      const ids = new Set(messages.map((message) => message.id));
      const kept = current.filter((message) => !ids.has(message.id));
      if (kept.length === current.length) return state;
      const conv = state.conversations[conversationId];
      return {
        messages: { ...state.messages, [conversationId]: kept },
        conversations: conv?.updatedAt === now && previousTime
          ? reorderByUpdatedAt({
              ...state.conversations,
              [conversationId]: { ...conv, updatedAt: previousTime },
            })
          : state.conversations,
      };
    });
  },

  updateConversationMessages: (conversationId: string, updater: (messages: AgentMessage[]) => AgentMessage[]) => {
    set((state) => ({
      messages: {
        ...state.messages,
        [conversationId]: updater(state.messages[conversationId] || []),
      },
    }));
  },

  compactConversation: async (conversationId: string) => {
    // busy 守卫（与后端一致）：有任务在跑、或已经在压缩 → 拒绝（'/' 菜单同样
    // 不唤出）。守卫在 listener 建立之前，事件路径不可达 → 直接给可见提示再拒绝。
    // 分两种文案：用户要能分清「等任务」还是「等这次压缩」。
    if (conversationIsBusy(conversationId)) {
      const err = new Error(
        conversationIsCompacting(conversationId)
          ? '该会话正在压缩上下文，请等待完成或取消后再试'
          : '会话正在运行任务，请等待任务结束或停止后再压缩',
      );
      get().updateConversationMessages(conversationId, (msgs) => [
        ...msgs,
        {
          id: crypto.randomUUID(),
          role: 'system',
          content: getErrorMessage(err),
          timestamp: new Date().toISOString(),
        },
      ]);
      throw err;
    }
    // 占位：从这里开始到 `finally` 解锁为止，本会话对外表现为「忙」——
    // 发送、`/` 菜单、撤回、后台作业自动继续全部让路。
    //
    // 先同步占位，再异步补齐历史，防止读取期间另一个任务写入。try/finally 覆盖
    // 补齐失败与摘要失败，保证锁一定释放。压缩卡按提交时的队尾落位；从补齐到提交
    // 期间的写入都已被占位拦住，不会有一笔消息落到卡前、另一笔落到卡后。
    const taskId = crypto.randomUUID();
    useTaskStore.getState().beginCompaction(conversationId);
    try {
      // 与 agent_start_task 同源的原始消息快照；显示分页时先补齐完整活跃段，
      // 压缩边界和 tool 协议闭合仍由后端统一投影。
      const historySnapshot = await get().prepareHistorySnapshot(conversationId);
      // 完整复用现有 stream 监听：后端把压缩事件实时转发到
      // `agent://stream/{taskId}`，经 attachStreamListener 分发到
      // handleCompactionStart/Progress/Done/Skipped —— 进行中卡片、原位替换、
      // attempted 区分、进度实时文本全在其中。
      await attachStreamListener(taskId, conversationId, '');
      const result = await tauri.agentCompactConversation(conversationId, historySnapshot, taskId);
      // live store 的原位插入由 Done 事件路径（handleCompactionDone）负责；
      // 结果路径不再操作 store——原文全保留，事件丢失时缺的只是卡片标记
      // （DB 已由后端落库，重载可见），无副作用风险。
      if (result.compacted) {
        // 压缩已由后端持久化；前端 live 视图靠事件更新。
      } else {
        // compacted:false 兜底：Skipped 事件可能已处理或已丢失，按残留状态收尾
        const state = getStreamState(taskId);
        const cardId = state.compactionMessageId;
        if (cardId) {
          // 残留 running 卡 = Skipped 事件丢失：结果路径兜底，
          // 语义与 handleCompactionSkipped 一致（attempted → 转文本；否则移除）。
          state.compactionMessageId = null;
          setStreamState(taskId, state);
          get().updateConversationMessages(conversationId, (msgs) => {
            const idx = msgs.findIndex((m) => m.id === cardId);
            if (idx === -1) return msgs;
            const newMsgs = [...msgs];
            if (result.attempted) {
              newMsgs[idx] = {
                ...newMsgs[idx],
                content: `上下文压缩未完成：${result.reason ?? '压缩未完成'}`,
                compaction: undefined,
              };
            } else {
              newMsgs.splice(idx, 1);
            }
            return newMsgs;
          });
        } else if (!result.attempted) {
          // 无可压区间 / 区间过小（attempted=false）：事件路径刻意不留痕，
          // 结果路径给手动场景可见提示（普通 system 通知，不落库）。
          get().updateConversationMessages(conversationId, (msgs) => [
            ...msgs,
            {
              id: crypto.randomUUID(),
              role: 'system',
              content: `无需压缩：${result.reason ?? '没有可压缩的早期历史区间'}`,
              timestamp: new Date().toISOString(),
            },
          ]);
        }
        // attempted=true 且无残留卡 = 事件已正常处理（卡已转"未完成"文本）→ 不重复插入
      }
      return result;
    } catch (err) {
      // 命令失败（未配置 LLM / 任务运行中 等）：进行中卡片转错误文本（若有）；
      // 无卡时插入普通 system 失败提示，避免静默无反馈。
      const cardId = getStreamState(taskId).compactionMessageId;
      if (cardId) {
        get().updateConversationMessages(conversationId, (msgs) =>
          msgs.map((m) =>
            m.id === cardId ? { ...m, content: `上下文压缩失败：${getErrorMessage(err)}` } : m,
          ),
        );
      } else {
        get().updateConversationMessages(conversationId, (msgs) => [
          ...msgs,
          {
            id: crypto.randomUUID(),
            role: 'system',
            content: `上下文压缩失败：${getErrorMessage(err)}`,
            timestamp: new Date().toISOString(),
          },
        ]);
      }
      throw err;
    } finally {
      cleanupTaskListeners(taskId);
      // 解锁（成功 / 跳过 / 失败 / 被取消都要走到）。漏掉它 = 该会话输入框
      // 永久禁用：发送、`/` 菜单、撤回全被 `conversationIsBusy` 拦住。
      useTaskStore.getState().endCompaction(conversationId);
    }
  },

  cancelCompaction: async (conversationId: string) => {
    return tauri.agentCancelCompaction(conversationId);
  },

  registerSubConversation: (conversationId, connectionId, title, subTaskId, prompt, parentConversationId) => {
    const now = new Date().toISOString();
    const loadingId = `sub-loading-${subTaskId}`;
    let result: string | null = loadingId;
    set((state) => {
      if (state.conversations[conversationId]) {
        const existing = state.messages[conversationId] ?? [];
        // 幂等：这一轮（同一个 subTaskId）已经登记过（可能由 toolResult 兜底路径先
        // 注册）则不再覆盖骨架，避免把已有实时流式消息冲掉。
        if (existing.some((m) => m.id === `sub-user-${subTaskId}` || m.id === loadingId)) {
          result = null;
          return state;
        }
        // 续派（`continue_id`）：对话早已登记，但这是一个新的 subTaskId —— 同一个子
        // 对话里接着跑下一轮。把主 agent 的指令和新的骨架追加在原有消息之后，调用方据
        // 返回的 loadingId 给新任务挂流 listener（对话条目本身不动：标题、归属、父对话沿用）。
        return {
          conversations: {
            ...state.conversations,
            [conversationId]: { ...state.conversations[conversationId], updatedAt: now },
          },
          messages: {
            ...state.messages,
            [conversationId]: [
              ...existing,
              { id: `sub-user-${subTaskId}`, role: 'user' as const, content: prompt, timestamp: now },
              { id: loadingId, role: 'assistant', content: '', timestamp: now, isLoading: true },
            ],
          },
        };
      }
      return {
        conversations: {
          ...state.conversations,
          [conversationId]: {
            id: conversationId,
            connectionId,
            title,
            createdAt: now,
            updatedAt: now,
            parentConversationId,
          },
        },
        messages: {
          ...state.messages,
          [conversationId]: [
            {
              id: `sub-user-${subTaskId}`,
              role: 'user',
              content: prompt,
              timestamp: now,
            },
            {
              id: loadingId,
              role: 'assistant',
              content: '',
              timestamp: now,
              isLoading: true,
            },
          ],
        },
      };
    });
    return result;
  },

  clearAllAssistantFlags: (conversationId?: string) => {
    set((state) => ({
      messages: Object.fromEntries(
        Object.entries(state.messages).map(([convId, msgs]) => [
          convId,
          !conversationId || convId === conversationId
            ? msgs.map((m) =>
                m.role === 'assistant' && (m.isThinking || m.isLoading)
                  ? { ...m, isThinking: false, isLoading: false }
                  : m,
              )
            : msgs,
        ]),
      ),
    }));
  },

  clearRetryingFlags: (conversationId?: string) => {
    // 本地收尾专用（finalizeTaskLocally）：删掉「正在重试请求」系统行。
    // 点停止/断连时事件通道先拆、后端的 Cancelled 事件收不到，
    // handleCancelled 里的同款清理不会执行，必须在这里补上。
    set((state) => ({
      messages: Object.fromEntries(
        Object.entries(state.messages).map(([convId, msgs]) => [
          convId,
          !conversationId || convId === conversationId
            ? msgs.filter((m) => !(m.role === 'system' && m.isRetrying))
            : msgs,
        ]),
      ),
    }));
  },

  clearExecutingToolFlags: () => {
    set((state) => ({
      messages: Object.fromEntries(
        Object.entries(state.messages).map(([convId, msgs]) => [
          convId,
          msgs.map((m) =>
            m.role === 'tool' && (m.isExecuting || m.modelApproval) ? { ...m, isExecuting: false, modelApproval: undefined } : m,
          ),
        ]),
      ),
    }));
  },

  markAbortedToolFlags: (conversationId?: string) => {
    // 用户点停止时调用。把所有正在执行的 tool 卡片标记为「已中断」：
    // - isExecuting=false, modelApproval 清除
    // - wasAborted=true
    // - 文案按**工具声称的收尾语义**挑（`interruptNoticeKind`，不是「流式与否」）：
    //   远端流式命令（bash）说「已停止等待输出并关闭 SSH 通道…」；本机命令
    //   （local_bash）说「已停止等待本机命令…本机进程不保证已结束…」；其余说
    //   「工具可能已执行完成」。
    // 文案与后端 agent_loop 检查点4 的中断保持逐字节一致（同一份语义，
    // 前后端任何路径触发都不能让用户看到两套说辞）。⚠️ 本机那套文案后端目前
    // **还没有**（`agent_loop.rs` 的收尾分支只认 `bash`，local_bash 会落到
    // 「工具可能已执行完成」）—— 后端补上同一段字节前，前端这条是本机视角的
    // 唯一正确说法，后端那条要跟着改。
    // 注意：非流式工具后端有完整 output 但前端不可能收到（listener 已卸载），
    // 这里只反映用户视角的 UI 状态；LLM 历史由后端持久化保证完整。
    // conversationId 参数：子agent存在后，停止某个任务只标记该任务所属对话的
    // 卡片，避免误伤其他对话（主/子对话）并行执行中的工具卡片。
    set((state) => ({
      messages: Object.fromEntries(
        Object.entries(state.messages).map(([convId, msgs]) => [
          convId,
          !conversationId || convId === conversationId
            ? msgs.map((m) => {
                if (m.role !== 'tool' || !(m.isExecuting || m.modelApproval)) return m;
                const suffix =
                  INTERRUPT_NOTICE_SUFFIX[interruptNoticeKind(m.toolResult?.toolName ?? '')];
                const existing = m.toolResult?.result ?? '';
                // 已有流式输出时追加，否则整体替换为提示
                const result = existing || m.toolResult?.outputPages?.length
                  ? existing + suffix
                  : suffix.trimStart();
                return {
                  ...m,
                  isExecuting: false,
                  modelApproval: undefined,
                  toolResult: m.toolResult
                    ? { ...m.toolResult, wasAborted: true, success: false, result }
                    : m.toolResult,
                };
              })
            : msgs,
        ]),
      ),
    }));
  },

  markTailTurnState: (conversationId: string, state: TurnState) => {
    // 回合收尾状态的内存镜像：写到该对话**尾回合的锚点**（最后一条 user
    // 消息）上 —— 后端持久化的是同一行同一字段（`messages.turn_state`），
    // 重载后由 load 路径填回，两边落点一致。判定规则见 `agentTurnFold`：
    // 只有 completed 允许把过程折叠起来。
    //
    // 为何要在这里写而不是等后端事件：手动停止时前端已按设计拆掉该任务的
    // 流通道（避免晚到的 Done 被当成「已完成」），事件不可能到达。
    set((store) => {
      const msgs = store.messages[conversationId];
      if (!msgs) return store;
      // 同时记下结束时刻：任务用时的 live 终点（assistant 消息的时间戳是开始
      // 流式输出的时刻，不能当终点）。重载后由落库时间戳兜底，见 turnTranscript。
      const next = withTailTurnState(msgs, state, new Date().toISOString());
      if (next === msgs) return store;
      return {
        messages: { ...store.messages, [conversationId]: next },
      };
    });
  },

  snapshotHistory: (conversationId: string) =>
    createHistorySnapshot(get().messages[conversationId] ?? []),

  prepareHistorySnapshot: async (conversationId: string) => {
    const before = get();
    const coverage = before.historyCoverage[conversationId];
    // 未登记覆盖状态的冷缓存一律先读库确认，不能凭“数组非空”冒充完整历史。
    if (coverage === 'complete') return before.snapshotHistory(conversationId);

    // 注意：这里**不能**因 conversationIsBusy 就跳过补齐。startTask 的顺序是
    // 「append 用户消息 → 登记 task（会话变 busy）→ 本函数」，若在此按 busy 短路，
    // 就会拿刚加载的那一页当完整历史发给模型。合并以下面的实时尾部为锚、保留所有
    // 未落库行，所以对刚变 busy 的本次发送补齐是安全且必需的。
    const activeRes = await tauri.agentLoadFullActiveMessages(conversationId);
    const latest = get();
    const full = clearIntermediateReasoning(
      activeRes.messages.map(storedMessageToAgentMessage),
    );
    const current = latest.messages[conversationId] ?? [];
    const merged = mergeCompleteActiveWithCurrent(
      full,
      current,
      activeRes.hasEarlier,
      latest.hasEarlierMessages[conversationId] ?? false,
    );
    set((state) => ({
      messages: { ...state.messages, [conversationId]: merged.messages },
      hasEarlierMessages: {
        ...state.hasEarlierMessages,
        [conversationId]: merged.hasEarlier,
      },
      historyCoverage: { ...state.historyCoverage, [conversationId]: 'complete' },
    }));
    // 与 set 之间没有 await；直接冻结刚合并的数组，不让订阅者插入另一条消息。
    return createHistorySnapshot(merged.messages);
  },
}));
