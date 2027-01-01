import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { isTurnStart } from '@/lib/agentTurnFold';
import { messageMatchesId } from '@/lib/messageId';
import type {
  LlmStreamEvent,
  ToolResultPayload,
  PlanStreamEvent,
  ModelApprovalStartPayload,
  ModelApprovalDonePayload,
  ContextUsageEvent,
  SubTaskStartPayload,
  SubTaskResultMetadata,
  AgentTask,
} from '@/lib/types';
import {
  handleToolResult,
  handleToolCallStart,
  handleTextDelta,
  handleThinkingDelta,
  handleDone,
  handleCancelled,
  handleAwaitingParent,
  handleError,
  handleRetrying,
  handleToolOutput,
  handleToolCallDelta,
  settleComposing,
  markRoundEnded,
  handleModelApprovalStart,
  handleModelApprovalDone,
  handleCompactionStart,
  handleCompactionProgress,
  handleCompactionDone,
  handleCompactionSkipped,
  handleMessageSaved,
  type MessageSavedEvent,
  type StreamHandler,
  cleanupStreamState,
} from './agentStreamHandlers';
import { createDefaultStreamHandler } from './storeStreamAdapter';
import { storedMessageToAgentMessage, clearIntermediateReasoning } from './messageConversion';
import { onTurnFinished } from './jobWake';
import { applyInterjection, noteInterjectionRewrite } from './agentQueueStore';
import { createInputReceipt, type PendingAgentInput } from './agentInputReceipt';
import * as tauri from '@/lib/tauri';

// ---------------------------------------------------------------------------
// Listener maps
// ---------------------------------------------------------------------------

const streamListeners = new Map<string, { dispose: UnlistenFn; input: ReturnType<typeof createInputReceipt> }>();
const planListeners: Map<string, UnlistenFn> = new Map();
const streamHandlers: Map<string, StreamHandler> = new Map();

// ---------------------------------------------------------------------------
// Type guards
// ---------------------------------------------------------------------------

function isToolResultPayload(ev: any): ev is ToolResultPayload {
  return 'toolCallId' in ev && 'toolName' in ev && 'success' in ev;
}

function hasEventType<T extends string>(ev: any, type: T): ev is { type: T } & Record<string, unknown> {
  return 'type' in ev && ev.type === type;
}

// ---------------------------------------------------------------------------
// Subagent (task tool) wiring
// ---------------------------------------------------------------------------

function subTaskTerminalStatus(status: SubTaskResultMetadata['status']): AgentTask['status'] {
  switch (status) {
    case 'completed':
      return 'completed';
    case 'cancelled':
      return 'cancelled';
    case 'failed':
      return 'failed';
  }
}

/** 注册子agent上下文（对话条目 + 骨架消息 + 子agent task 记录）。 */
export function registerSubTaskContext(
  handler: StreamHandler,
  parentTaskId: string,
  subTaskId: string,
  subConversationId: string,
  description: string,
  prompt: string,
  status: AgentTask['status'],
  parentConversationId = '',
  explicitConnectionId?: string,
  subSessionId?: string,
  subMode?: AgentTask['mode'],
): string | null {
  if (handler.getTask(subTaskId)) return null;

  const parent = handler.getTask(parentTaskId);
  const parentConv = parent ? handler.getConversation(parent.conversationId) : undefined;
  // 重启恢复兜底路径（toolResult 触发）父任务不在内存，用 agentGetConversation
  // 返回的 connectionId 补齐，避免子对话条目 connectionId 落空。
  // 多机：live 路径显式传子 agent 真实运行机器的 connectionId（≠ 父推断值）。
  const connectionId = explicitConnectionId ?? parentConv?.connectionId ?? '';
  // 多机：子 agent 运行在目标机器 session（≠ 父 session）；缺省时继承父。
  const sessionId = subSessionId || parent?.sessionId || '';

  const loadingId = handler.registerSubConversation({
    conversationId: subConversationId,
    connectionId,
    title: `${description}（子agent）`,
    subTaskId,
    prompt,
    parentConversationId,
  });

  // 把子任务登记进 taskStore —— 子任务是流编排创建的（不走 `taskStore.startTask`
  // 那条主任务路径），所以经 handler 的 `registerSubTask` 写入，manager 不直接碰 store。
  handler.registerSubTask({
    id: subTaskId,
    sessionId,
    conversationId: subConversationId,
    prompt,
    mode: subMode ?? 'plan',
    status,
    parentTaskId,
  });

  return loadingId;
}

/**
 * 续派开始时把子对话**已落库的历史**补进消息桶（只补前缀，绝不覆盖实时内容）。
 *
 * 起因：应用重启后子对话只载入了元数据、消息桶是空的；而 `conversationStore.loadConversation`
 * 在任务运行中**刻意不重载**（怕把实时流式消息冲掉）。续派一登记，桶里就只剩
 * 「续派指令 + 骨架」，用户点开子对话看到的是「历史全没了」。
 *
 * 时机由调用方保证：只在 `resumed` 且登记前桶为空时启动——此刻本轮还没有任何实时消息，
 * 读到的这批行只能是历史；它们插在最前面，之后流进来的正文照常追加在后面。
 */
async function hydrateResumedSubConversation(
  handler: StreamHandler,
  conversationId: string,
  prompt: string,
) {
  try {
    const stored = await tauri.agentLoadConversation(conversationId);
    // 读不到（命令失败 / 测试桩没配）就没有历史可补：不打断这一轮。
    if (!stored?.length) return;
    const history = clearIntermediateReasoning(stored.map(storedMessageToAgentMessage));
    handler.updateMessages(conversationId, (cur) => {
      const known = new Set(cur.map((m) => m.dbId ?? m.id));
      // 库里可能已经把这一轮的续派指令落好了：与实时那条重复。本轮的指令若已落库，
      // 必然是历史里的**最后一行**（它是最新的消息）——只认这一行；往前找同文会把
      // 「用户两次都说『继续』」时更早那条历史一起丢掉。
      const liveHasPrompt =
        !!prompt && cur.some((c) => c.role === 'user' && c.content.trim() === prompt.trim());
      let duplicateIndex = -1;
      if (liveHasPrompt) {
        const last = history[history.length - 1];
        if (last && last.role === 'user' && last.content.trim() === prompt.trim()) {
          duplicateIndex = history.length - 1;
        }
      }
      const rows = history.filter((m, i) => {
        if (known.has(m.dbId ?? m.id)) return false;
        if (i === duplicateIndex) return false;
        return true;
      });
      return rows.length ? [...rows, ...cur] : cur;
    });
  } catch (err) {
    console.warn('[agent] failed to load sub-conversation history before resume', err);
  }
}

/** subTaskStart 事件：注册子对话并挂载子agent实时流 listener。 */
export function handleSubTaskStart(handler: StreamHandler, parentTaskId: string, ev: SubTaskStartPayload) {
  // 续派 + 消息桶还空着 = 重启后第一次接上这个子对话：这一轮登记完要把历史补回来。
  // 必须在 `registerSubTaskContext` **之前**判断（它会把续派指令和骨架写进桶里）。
  const needsHistory = !!ev.resumed && handler.getMessages(ev.subConversationId).length === 0;
  const loadingId = registerSubTaskContext(
    handler,
    parentTaskId,
    ev.subTaskId,
    ev.subConversationId,
    ev.description,
    ev.prompt,
    'planning',
    ev.parentConversationId,
    ev.connectionId,
    ev.sessionId,
    ev.mode,
  );
  // 续派是一个新任务：上一轮以交回收尾的旧任务到此为止（任务中心里不会留两条）。
  if (ev.resumed) handler.retireAwaitingParent(ev.subConversationId, ev.subTaskId);
  if (loadingId) {
    // 子agent仍在运行：挂 listener 消费实时流事件。
    void attachStreamListener(ev.subTaskId, ev.subConversationId, loadingId);
  }
  if (needsHistory) void hydrateResumedSubConversation(handler, ev.subConversationId, ev.prompt);
  // 把子对话 id 挂到主对话的 subagent 工具卡片上：运行中即可"查看"实时过程
  // （toolResult 完成后会被后端 metadata 覆盖，无冲突）。
  const parentTask = handler.getTask(parentTaskId);
  if (parentTask) {
    handler.updateMessages(parentTask.conversationId, (msgs) =>
      msgs.map((m) =>
        m.role === 'tool' && m.isExecuting && m.toolResult?.toolCallId === ev.toolCallId
          ? {
                ...m,
                toolResult: m.toolResult
                  ? {
                      ...m.toolResult,
                      metadata: {
                        subTaskId: ev.subTaskId,
                        subConversationId: ev.subConversationId,
                        status: 'running',
                      },
                    }
                  : m.toolResult,
              }
            : m,
        ),
    );
  }
}

/**
 * toolResult 兜底：子agent（subagent 工具）必然已终态（后端同步等待），
 * 若此前未注册（应用重启 / subTaskStart 事件丢失），从 DB 加载完整消息，
 * 并补齐对话元数据（parentConversationId / connectionId）保证"返回主对话"可用。
 * 已注册（live 路径）时也收敛任务终态：防 done 事件在 listener 挂载前
 * 丢失导致子任务永久停留在 planning + 骨架 loading 转圈。
 */
export async function handleSubTaskFallback(
  handler: StreamHandler,
  parentTaskId: string,
  meta: SubTaskResultMetadata,
  description: string,
  prompt: string,
) {
  if (!handler.getTask(meta.subTaskId)) {
    // 补注册只属于收到结果时的那一轮。取元数据期间若下一轮已接上，旧任务
    // 不能再向队尾追加指令和骨架。重启后的历史由续派自己的前缀补加载负责。
    const lastTurnId = () => handler.getMessages(meta.subConversationId).filter(isTurnStart).pop()?.id;
    const before = lastTurnId();
    const conv = await tauri.agentGetConversation(meta.subConversationId).catch(() => null);
    if (!handler.getTask(meta.subTaskId) && lastTurnId() !== before) {
      cleanupTaskListeners(meta.subTaskId);
      return;
    }
    registerSubTaskContext(
      handler,
      parentTaskId,
      meta.subTaskId,
      meta.subConversationId,
      description,
      prompt,
      subTaskTerminalStatus(meta.status),
      conv?.parentConversationId ?? '',
      conv?.connectionId ?? undefined,
    );
  }
  // 无论是否新注册，都把任务状态收敛为 toolResult 携带的终态（幂等）。
  // 走 handler：`updateTaskStatus` 本来就是 StreamHandler 的成员（它转发到
  // taskStore），manager 没有理由绕过它直接读 store。
  const existing = handler.getTask(meta.subTaskId);
  if (existing && existing.status !== subTaskTerminalStatus(meta.status)) {
    handler.updateTaskStatus(meta.subTaskId, subTaskTerminalStatus(meta.status));
  }
  // 收敛到终态后这个子任务不会再有事件：终态 = 拆通道（与 stopTask 同一条
  // 契约）。子任务的终态事件丢在 listener 挂载之前（重启 / 注册竞态）时，
  // 不拆就会留下一条永远收不到事件、也没人再摘的监听器。
  // 若仍有等待中的回复，下面按原回合补载历史。
  cleanupTaskListeners(meta.subTaskId);
  // 交回等正常终态已经消掉骨架，直接保留实时内容。工具结果可能重建骨架，
  // 因此记住当前实际的 id，不能只认 subTaskStart 创建的初始骨架。
  const loading = handler.getMessages(meta.subConversationId).filter((m) => m.isLoading).pop();
  if (!loading) return;
  try {
    const stored = await tauri.agentLoadConversation(meta.subConversationId);
    const msgs = clearIntermediateReasoning(stored.map(storedMessageToAgentMessage));
    handler.updateMessages(meta.subConversationId, (cur) => {
      const index = cur.findIndex((m) => m.id === loading.id && m.isLoading);
      if (!msgs.length || index < 0) return cur;
      const next = cur.findIndex((m, i) => i > index && isTurnStart(m));
      if (next < 0) return msgs;

      // 续派已经写入，只补旧轮。库里也可能已有续派指令，不能把它再拼一次。
      // 优先用落库 id，丢了回填事件时只接受唯一匹配的指令；同文歧义不猜。
      const old = cur.slice(0, index).filter(isTurnStart).pop();
      const matches = msgs.filter((m) => isTurnStart(m) && (old?.dbId
        ? messageMatchesId(m, old.dbId)
        : m.content === old?.content));
      if (matches.length !== 1) return cur.filter((m) => m.id !== loading.id);
      const start = msgs.indexOf(matches[0]);
      const end = msgs.findIndex((m, i) => i > start && isTurnStart(m));
      return [...msgs.slice(0, end < 0 ? msgs.length : end), ...cur.slice(next)];
    });
  } catch (err) {
    console.warn('[agent] failed to load sub-conversation messages', err);
  }
}

export function extractSubTaskMeta(ev: ToolResultPayload): SubTaskResultMetadata | null {
  const meta = ev.metadata as Partial<SubTaskResultMetadata> | undefined;
  if (
    meta?.subTaskId &&
    meta.subConversationId &&
    (meta.status === 'completed' || meta.status === 'failed' || meta.status === 'cancelled')
  ) {
    return { subTaskId: meta.subTaskId, subConversationId: meta.subConversationId, status: meta.status };
  }
  return null;
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/** 回收任务监听。提前断线的调用方还要处理尚未送达的用户输入。 */
export function cleanupTaskListeners(taskId: string) {
  const stream = streamListeners.get(taskId);
  if (stream) {
    stream.dispose();
    streamListeners.delete(taskId);
  }
  const planFn = planListeners.get(taskId);
  if (planFn) {
    planFn();
    planListeners.delete(taskId);
  }
  streamHandlers.delete(taskId);
  // 收尾前的最后一笔 flush 在 cleanupStreamState 里（所有收尾路径都经过它）。
  cleanupStreamState(taskId);
  return stream?.input;
}

export async function attachStreamListener(
  taskId: string,
  conversationId: string,
  loadingAssistantId: string,
  pending?: PendingAgentInput,
) {
  if (streamListeners.has(taskId)) return;

  const handler = createDefaultStreamHandler();
  streamHandlers.set(taskId, handler);

  // 退订句柄必须**同步**可用：`listen()` 是异步的，注册往返还没完成时任务就
  // 可能被收尾（刚发出去就点停止 / 会话断连）。旧写法把 unlisten 押到 await
  // 之后才入表，那次清理便只能删 handler、摘不掉监听器 —— 之后才入表的
  // unlisten 再没人调用，监听器永久留在事件总线上，被取消的任务继续把事件
  // 写进 store（已停任务的文本与卡片回魂）。
  // `tauriEvent.ts` 的 `subscribeTauriEvent` 正是为这一类坑写的原语，这里用
  // 同构的 disposed 标志兜住；差别只在于本函数还必须**等注册往返结束**才返回：
  // 调用方（startTask）依赖「订阅已就绪」才去发会立刻产生事件的后端命令。
  let unlisten: UnlistenFn | null = null;
  let disposed = false;
  const input = createInputReceipt(taskId, conversationId, loadingAssistantId, pending);
  streamListeners.set(taskId, {
    input,
    dispose() {
      disposed = true;
      unlisten?.();
      unlisten = null;
    },
  });

  // 只有 toolCallStart 会把卡片置为撰写中。每条流只在新工具出现后的首段
  // 输出兜底收一次，避免长命令的每个分片都扫遍历史。
  let outputStarted = false;
  const fn = await listen<LlmStreamEvent | ToolResultPayload>(
    `agent://stream/${taskId}`,
    (event) => {
      if (disposed) return;
      const ev = event.payload;

      if (isToolResultPayload(ev)) {
        // 子agent（subagent 工具）结果：若此前从未注册（重启/事件丢失），
        // 兜底注册子对话并从 DB 加载终态消息。
        const subMeta = extractSubTaskMeta(ev);
        if (subMeta) {
          const description =
            typeof ev.arguments?.description === 'string' ? ev.arguments.description : '';
          const prompt = typeof ev.arguments?.prompt === 'string' ? ev.arguments.prompt : '';
          void handleSubTaskFallback(handler, taskId, subMeta, description, prompt);
        }
        handleToolResult(handler, taskId, conversationId, loadingAssistantId, ev);
        return;
      }

      if (hasEventType(ev, 'subTaskStart')) {
        settleComposing(handler, conversationId);
        handleSubTaskStart(handler, taskId, ev as unknown as SubTaskStartPayload);
        return;
      }

      if (hasEventType(ev, 'awaitingParent')) {
        // 子 agent 把情况交回主 agent：这一轮以交回收尾（流已结束），任务没做完，不是完成。
        handleAwaitingParent(
          handler,
          taskId,
          conversationId,
          loadingAssistantId,
          ev as unknown as { toolCallId: string; report: string },
        );
        cleanupTaskListeners(taskId);
        onTurnFinished(conversationId, taskId);
        return;
      }

      if (hasEventType(ev, 'modelApprovalStart')) {
        settleComposing(handler, conversationId);
        handleModelApprovalStart(handler, taskId, conversationId, ev as unknown as ModelApprovalStartPayload);
        return;
      }

      if (hasEventType(ev, 'modelApprovalDone')) {
        handleModelApprovalDone(handler, taskId, conversationId, ev as unknown as ModelApprovalDonePayload);
        return;
      }

      if (hasEventType(ev, 'textDelta')) {
        // 输出 token 估算随 rAF 合帧一并记账（见 agentStreamHandlers 的
        // pendingOutputTokens），不再逐 delta 直写 taskStore。
        handleTextDelta(handler, taskId, conversationId, loadingAssistantId, ev);
        return;
      }

      if (hasEventType(ev, 'thinkingDelta')) {
        handleThinkingDelta(handler, taskId, conversationId, loadingAssistantId, ev);
        return;
      }

      if (hasEventType(ev, 'toolCallStart')) {
        outputStarted = false;
        handleToolCallStart(handler, taskId, conversationId, ev, loadingAssistantId);
        return;
      }

      if (hasEventType(ev, 'toolOutput')) {
        if (!outputStarted) {
          outputStarted = true;
          settleComposing(handler, conversationId);
        }
        const outputEv = ev as unknown as { type: 'toolOutput'; toolCallId: string; chunk: string };
        handleToolOutput(handler, taskId, conversationId, outputEv.toolCallId, outputEv.chunk);
        return;
      }

      if (hasEventType(ev, 'toolCallDelta')) {
        const deltaEv = ev as unknown as { type: 'toolCallDelta'; id: string; argumentsDelta: string };
        handleToolCallDelta(handler, taskId, conversationId, deltaEv);
        return;
      }

      if (ev.type === 'pluginMemoryUnavailable') {
        if (ev.conversationId === conversationId) input.memoryUnavailable();
        return;
      }

      if (ev.type === 'pluginEngineContinued') {
        // 用户已同意在完整回复之后继续工作。只切换输出气泡，保留任务、队列和订阅。
        if (ev.conversationId === conversationId) {
          settleComposing(handler, conversationId);
          cleanupStreamState(taskId);
        }
        return;
      }

      if (ev.type === 'conversationTitle') {
        if (ev.conversationId === conversationId) input.title(ev.dbId, ev.title);
        return;
      }

      if (ev.type === 'pluginUserMessage') {
        if (ev.conversationId !== conversationId) return;
        if (ev.requestId == null) input.receive(ev.text);
        else if (ev.text !== null) noteInterjectionRewrite(conversationId, taskId, ev.requestId, ev.text);
        return;
      }

      if (ev.type === 'interjectionApplied') {
        // 先把旧气泡的最后一个字和工具输出刷完，下一段 delta 必须新开气泡。
        applyInterjection(conversationId, taskId, ev, () => {
          settleComposing(handler, conversationId);
          cleanupStreamState(taskId);
        });
        return;
      }

      // 拒绝发生在回合开始之前。留下的最后一条用户消息属于上一轮，不能改它的终态。
      if ((ev.type === 'error' || ev.type === 'cancelled' || ev.type === 'interjectionForced') && input.finishRejection(
        ev.type === 'error' ? `未发送：${ev.message}` : '已取消发送，输入已保留',
      )) {
        if (ev.type === 'interjectionForced') applyInterjection(conversationId, taskId, ev);
        handler.updateTaskStatus(taskId, ev.type === 'error' ? 'failed' : 'cancelled');
        cleanupTaskListeners(taskId);
        return;
      }

      if (hasEventType(ev, 'done')) {
        settleComposing(handler, conversationId);
        handleDone(handler, taskId, conversationId, loadingAssistantId);
        cleanupTaskListeners(taskId);
        onTurnFinished(conversationId, taskId);
        return;
      }

      if (ev.type === 'interjectionForced' || hasEventType(ev, 'cancelled')) {
        if (ev.type === 'interjectionForced') applyInterjection(conversationId, taskId, ev);
        settleComposing(handler, conversationId);
        // 取消终止（后端取消路径）：**不能**走 handleDone——那会把在飞的工具
        // 卡片当成"没跑完的调用"删掉、把回合写成 completed 进而折叠。
        handleCancelled(handler, taskId, conversationId, loadingAssistantId);
        cleanupTaskListeners(taskId);
        onTurnFinished(conversationId, taskId);
        return;
      }

      if (hasEventType(ev, 'error')) {
        settleComposing(handler, conversationId);
        handleError(handler, taskId, conversationId, loadingAssistantId, ev);
        cleanupTaskListeners(taskId);
        onTurnFinished(conversationId, taskId);
        return;
      }

      if (hasEventType(ev, 'retrying')) {
        handleRetrying(handler, taskId, conversationId, ev);
        return;
      }

      if (hasEventType(ev, 'compactionStart')) {
        handleCompactionStart(handler, taskId, conversationId, ev as unknown as { type: 'compactionStart'; trigger: string });
        return;
      }

      if (hasEventType(ev, 'compactionProgress')) {
        handleCompactionProgress(handler, taskId, conversationId, ev as unknown as { type: 'compactionProgress'; text: string });
        return;
      }

      if (hasEventType(ev, 'compactionDone')) {
        handleCompactionDone(handler, taskId, conversationId, ev as unknown as {
          type: 'compactionDone';
          summary: string;
          shadowedMessages: number;
          shadowedTokens: number;
          tailDbId: string | null;
        });
        return;
      }

      if (hasEventType(ev, 'compactionSkipped')) {
        handleCompactionSkipped(handler, taskId, conversationId, ev as unknown as { type: 'compactionSkipped'; reason: string; attempted: boolean });
        return;
      }

      if (hasEventType(ev, 'messageSaved')) {
        const saved = ev as unknown as MessageSavedEvent;
        handleMessageSaved(handler, taskId, conversationId, saved);
        if (saved.conversationId === conversationId && saved.role === 'user') input.saved();
        return;
      }

      if (hasEventType(ev, 'contextUsage')) {
        // 本轮模型输出已结束：还没写完标记的（无参数工具）此刻必须亮出卡片
        settleComposing(handler, conversationId);
        // 本轮撤销标记作废：下一轮若续写同一气泡，流中途重试不能截到上一轮
        markRoundEnded(taskId);
        // 按**订阅这条流时用的会话 id**落桶：子 agent 的流订阅时用的是它自己
        // 的子会话 id，所以父子天然分开；而后端给的读数里子会话已经并进父会话，
        // 这里再累加就会算两遍。
        handler.recordContextUsage(conversationId, ev as unknown as ContextUsageEvent);
        return;
      }

      console.warn('[agent] unknown event type', ev);
    },
  );

  if (disposed) {
    // 取消比注册先到：当场回收，不给已经不存在的调用方留监听器
    // （也不能把 unlisten 写回表里 —— 那条任务已被收尾）。
    fn();
    return;
  }
  unlisten = fn;
}

export async function attachPlanListener(taskId: string) {
  if (planListeners.has(taskId)) return;

  let handler = streamHandlers.get(taskId);
  if (!handler) {
    handler = createDefaultStreamHandler();
    streamHandlers.set(taskId, handler);
  }

  // 与 attachStreamListener 同构：同步登记取消句柄，注册落地时若已取消则当场回收。
  let unlisten: UnlistenFn | null = null;
  let disposed = false;
  planListeners.set(taskId, () => {
    disposed = true;
    unlisten?.();
    unlisten = null;
  });

  const fn = await listen<PlanStreamEvent>(
    `agent://plan/${taskId}`,
    (event) => {
      const ev = event.payload;

      switch (ev.type) {
        case 'plan-created':
        case 'plan-item-started':
        case 'plan-item-completed':
        case 'plan-item-failed':
        case 'plan-item-skipped':
        case 'plan-completed':
        case 'plan-edited': {
          // 每次都用完整快照覆盖，避免更新步骤后丢掉验收标准。
          handler.setPlan(taskId, {
            taskId,
            items: ev.items,
            currentIndex: ev.currentIndex ?? 0,
            acceptanceCriteria: ev.acceptanceCriteria,
          });
          break;
        }
      }
    },
  );

  if (disposed) {
    // 同上：注册比取消晚到，当场回收。
    fn();
    return;
  }
  unlisten = fn;
}
