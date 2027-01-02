import { useSessionStore } from './sessionStore';
import { useConversationStore, type ConversationSelectionGuard } from './conversationStore';
import { useFileNavStore } from './fileNavStore';
import { getErrorMessage } from '@/lib/errors';
import { useTaskStore, finalizeTaskLocally } from './taskStore';
import { isTaskBusy } from '@/lib/agentStatus';
import { isDebugConnection, isDebugSession } from '@/lib/debugServer';
import { isLocalSessionId } from '@/lib/toolCatalog';
import type { AgentConversation, Session } from '@/lib/types';
import { createMainConversation } from './conversationModels';
import type { ForkAnchorRef } from '@/lib/forkConversation';

/** 首次连接已成功，打开对话的失败不进入认证流程。手机此时可能已离开连接列表。 */
export function onInitialConversationFailure(sessionId: string) {
  const epoch = useSessionStore.getState().sessions[sessionId]?.connectionEpoch;
  return (error: unknown) => {
    const active = useSessionStore.getState().getActiveSession();
    // 全局提示只能给原标签、原连接，用户已另选对话时也不再打扰。
    if (active?.id !== sessionId || active.status !== 'connected' || active.connectionEpoch !== epoch
      || useConversationStore.getState().activeConversationBySession[sessionId]) return;
    useFileNavStore.getState().notify(
      `已连接，但打开对话失败：${getErrorMessage(error)}。请在助手中新建对话重试，或打开历史对话。`,
    );
  };
}

/**
 * SessionConversationBindingManager
 * 统一管理 SSH 会话（Session Tab）与 AI 对话（Conversation）的绑定、
 * 独占占用检测、跨 Tab 智能路由跳转以及生命周期清理。
 */
class SessionConversationBindingManager {
  /**
   * 查找某个对话当前是否被尚未关闭的会话占用。
   * 优先检查 taskStore 中该 conversation 是否有正在执行的 running task（绑定了特定 sessionId）；
   * 其次检查尚未关闭的标签。断线或重连失败时继续保留绑定，避免另一标签接走其草稿。
   */
  public findOccupyingSession(conversationId: string): { sessionId: string; session: Session } | null {
    const sessionState = useSessionStore.getState();
    const liveSessions = sessionState.sessions;

    // 1. 优先检查正在运行的任务所绑定的 sessionId
    //    （本机子任务的 sessionId 是哨兵值，不是会话：下面 `liveSessions[...]`
    //    本来就查不到它，这里再显式排除一次，语义上写清「哨兵不当占用者」）
    const taskStore = useTaskStore.getState();
    const runningTask = Object.values(taskStore.tasks).find(
      (t) =>
        t.conversationId === conversationId &&
        !!t.sessionId &&
        !isLocalSessionId(t.sessionId) &&
        liveSessions[t.sessionId] &&
        liveSessions[t.sessionId].status === 'connected' &&
        isTaskBusy(t.status),
    );
    if (runningTask && runningTask.sessionId) {
      const sess = liveSessions[runningTask.sessionId];
      if (sess) {
        return { sessionId: runningTask.sessionId, session: sess };
      }
    }

    // 2. 检查各 session 当前记忆/激活的 conversationId
    const convState = useConversationStore.getState();
    const bySession = convState.activeConversationBySession;

    for (const [sid, cid] of Object.entries(bySession)) {
      if (cid === conversationId) {
        const sess = liveSessions[sid];
        if (sess) {
          return { sessionId: sid, session: sess };
        }
      }
    }

    return null;
  }

  /**
   * 获取所有被在线 Session 占用的 conversationId 集合（用于排除已被占用的对话，避免多 Tab 抢同一个）
   */
  public getOccupiedConversationIds(excludeSessionId?: string): Set<string> {
    const occupied = new Set<string>();
    const sessionState = useSessionStore.getState();
    const liveSessions = sessionState.sessions;
    const convState = useConversationStore.getState();
    const bySession = convState.activeConversationBySession;

    // 1. 运行中任务占用的 conversation
    //    （同样排除本机子任务的哨兵值：它不属于任何 SSH 会话，也就谈不上
    //    「被某个 Tab 占用」）
    const taskStore = useTaskStore.getState();
    for (const t of Object.values(taskStore.tasks)) {
      if (
        t.sessionId &&
        !isLocalSessionId(t.sessionId) &&
        t.sessionId !== excludeSessionId &&
        liveSessions[t.sessionId] &&
        liveSessions[t.sessionId].status === 'connected' &&
        isTaskBusy(t.status)
      ) {
        occupied.add(t.conversationId);
      }
    }

    // 2. 在线 session 绑定的 conversation
    for (const [sid, cid] of Object.entries(bySession)) {
      if (sid === excludeSessionId) continue;
      const sess = liveSessions[sid];
      if (sess) {
        occupied.add(cid);
      }
    }

    return occupied;
  }

  /** 连接、归档和删除后恢复共用同一条分配规则：同连接、主对话、未被别的标签占用。 */
  private findAvailableConversation(connectionId: string, sessionId: string): AgentConversation | undefined {
    const occupiedIds = this.getOccupiedConversationIds(sessionId);
    return Object.values(useConversationStore.getState().conversations)
      .filter((c) => c.connectionId === connectionId && !c.parentConversationId)
      .sort((a, b) => new Date(b.updatedAt).getTime() - new Date(a.updatedAt).getTime())
      .find((c) => !occupiedIds.has(c.id));
  }

  /**
   * 归档或删除后的恢复只准备候选，绝不顺带激活页面。
   * 调用方在消息就绪后核对选择意图和占用，再一次提交绑定及展示状态。
   */
  public async prepareReplacementAfterRemoval(
    sessionId: string,
    connectionId: string,
    stillCurrent: () => boolean,
  ): Promise<{ conversation: AgentConversation; created: boolean } | null> {
    if (!stillCurrent()) return null;
    const available = this.findAvailableConversation(connectionId, sessionId);
    if (available) return { conversation: available, created: false };
    const conversation = await createMainConversation(sessionId, connectionId);
    // 已发出的建库不能撤销；用户已切走时仅留下未激活的空历史，下次列表加载可见。
    if (!stillCurrent()) return null;
    return { conversation, created: true };
  }

  /** 显式打开历史时，加载前和写入绑定前都核对一次，期间另一个标签可能刚刚连上。 */
  public focusOccupyingSession(conversationId: string, currentSessionId: string | null): string | null {
    const owner = this.findOccupyingSession(conversationId);
    if (!owner || owner.sessionId === currentSessionId) return null;
    useSessionStore.getState().setActiveSession(owner.sessionId);
    return owner.sessionId;
  }

  /**
   * 智能切换或跳转对话：
   * - 若目标 conversation 正在被另一个在线 Session A 占用（例如在 A 中正在运行或已打开）：
   *   → 智能切换终端 Tab 到 A 会话，并在 A 中激活该对话；
   * - 若目标 conversation 未被任何其他 Session 占用：
   *   → 在当前 Session 中打开该对话并记录绑定。
   *
   * 加载期间选择已过期则返回 null，不能用标签已有的绑定推断本次打开成功。
   */
  public async selectOrJumpToConversation(
    conversationId: string,
    currentSessionId: string | null,
    stillCurrent?: ConversationSelectionGuard,
  ): Promise<{ switchedSession: boolean; targetSessionId: string | null } | null> {
    const convStore = useConversationStore.getState();
    // 可取消的历史预览等加载完再切标签，取消时不能留下提前写入的绑定。
    const owner = stillCurrent ? null : this.focusOccupyingSession(conversationId, currentSessionId);
    // 先更新绑定，切换标签后面板会立即读取它。
    if (owner) convStore.bindConversationToSession(owner, conversationId);
    const selected = await convStore.switchConversation(
      conversationId, owner ?? currentSessionId ?? undefined, stillCurrent,
    );
    if (!selected) return null;
    const { targetSessionId } = selected;
    return { switchedSession: targetSessionId !== currentSessionId, targetSessionId };
  }

  /**
   * 从「任务中心 / 交互弹窗 / 工具卡 / 返回主对话」这类入口打开一条对话。
   *
   * 这些入口以前直接 `switchConversation(id)`、不带机器会话 id，只改显示、不改绑定：
   * 跳到另一条主对话（或另一条主对话的子对话）后，这台机器仍绑在旧对话上，
   * 输入区判定「归属对不上」就一直卡在「会话尚未就绪」。统一经这里：
   * - 主对话：走 `selectOrJumpToConversation`（占用检测 + 绑定，与历史列表同路径）；
   * - 子对话：绑定只落到它的主对话（子对话从不独占绑定，见 `draftConversationIdFor`
   *   按根对话匹配），再切显示；
   * - 对话元数据未知（重启后从卡片跳转）或与当前机器会话不是同一连接：照旧只切显示，
   *   `switchConversation` 会补拉元数据，这里不替它猜归属。
   */
  public async openConversation(conversationId: string): Promise<void> {
    const convStore = useConversationStore.getState();
    const conv = convStore.conversations[conversationId];
    const sessionId = useSessionStore.getState().activeSessionId;
    const session = sessionId ? useSessionStore.getState().sessions[sessionId] : undefined;
    if (!conv || !sessionId || !session || session.configId !== conv.connectionId) {
      await convStore.switchConversation(conversationId);
      return;
    }

    const rootId = conv.parentConversationId;
    if (!rootId) {
      await this.selectOrJumpToConversation(conversationId, sessionId);
      return;
    }

    const bound = convStore.activeConversationBySession[sessionId];
    const boundRoot = bound ? (convStore.conversations[bound]?.parentConversationId ?? bound) : undefined;
    const occupying = this.findOccupyingSession(rootId);
    if (boundRoot !== rootId && (!occupying || occupying.sessionId === sessionId)) {
      convStore.bindConversationToSession(sessionId, rootId);
    }
    await convStore.switchConversation(conversationId);
  }

  /**
   * 分叉当前会话并切到分叉：锚点所在回合（缺省 = 整个会话）之前的历史被复制成
   * 一条独立会话，原会话原封不动留在列表里，随时可以回去继续。锚点由
   * `resolveForkAnchor`（`lib/forkConversation.ts`）解析：库内 id 优先，live
   * 回合的前端临时 id 在库里不存在、由回合起点时间戳兜底。
   *
   * 切换走 `selectOrJumpToConversation`，与点历史列表同一条路径（占用检测、绑定、
   * 代际令牌都不用在这里重做）。同一个分叉点的重复触发（双击、两个入口同时点）共用
   * 一次请求——否则会各自复制出一条，列表里平白多出一堆重复分支。
   */
  public forkAndOpen(
    conversationId: string,
    anchor: ForkAnchorRef | null,
    currentSessionId: string | null,
  ): Promise<AgentConversation> {
    const key = `${conversationId}\u0000${anchor?.messageId ?? ''}\u0000${anchor?.turnStartedAt ?? ''}`;
    const pending = this.forksInFlight.get(key);
    if (pending) return pending;
    const run = (async () => {
      const forked = await useConversationStore
        .getState()
        .forkConversation(conversationId, anchor);
      await this.selectOrJumpToConversation(forked.id, currentSessionId);
      return forked;
    })().finally(() => {
      this.forksInFlight.delete(key);
    });
    this.forksInFlight.set(key, run);
    return run;
  }

  private readonly forksInFlight = new Map<string, Promise<AgentConversation>>();

  /**
   * 当 SSH 会话连接成功时触发：
   * 1. 加载本连接的历史对话；
   * 2. 检查本 session 是否已有绑定的对话；
   * 3. 若无绑定对话，寻找一个「未被其他活着的 Tab 占用」的历史对话；
   * 4. 若所有历史对话都被其他在线 Tab 占用了（或该连接没有任何历史对话），自动新建属于当前 Tab 的专属独立会话，
   *    确保新 Tab 不会和已有 Tab 抢同一个会话。
   */
  private readonly opening = new Map<string, Promise<string>>();

  public onSessionConnected(connectionId: string, sessionId: string): Promise<string> {
    const pending = this.opening.get(sessionId);
    if (pending) return pending;
    const result = this.bindConnected(connectionId, sessionId).finally(() => {
      this.opening.delete(sessionId);
    });
    this.opening.set(sessionId, result);
    return result;
  }

  /** 初次连接失败的标签重试成功后才分配对话。普通重连保留原对话、草稿和队列。 */
  public async onSessionReconnected(sessionId: string): Promise<void> {
    const session = useSessionStore.getState().sessions[sessionId];
    if (!session?.configId || session.status !== 'connected') return;
    if (isDebugConnection(session.configId) || isDebugSession(sessionId)) return;
    if (useConversationStore.getState().activeConversationBySession[sessionId]) return;
    await this.onSessionConnected(session.configId, sessionId);
  }

  private async bindConnected(connectionId: string, sessionId: string): Promise<string> {
    const convStore = useConversationStore.getState();
    const focused = () => useSessionStore.getState().activeSessionId === sessionId;
    const tracked = !!useSessionStore.getState().sessions[sessionId];
    const closed = () => tracked && !useSessionStore.getState().sessions[sessionId];
    await convStore.loadConnectionConversations(connectionId, focused);
    if (closed()) return '';

    const afterLoad = useConversationStore.getState();
    const currentBySession = afterLoad.activeConversationBySession[sessionId];

    if (currentBySession && afterLoad.conversations[currentBySession]) {
      // 本 session 已有明确记忆，直接同步
      if (focused()) await convStore.syncActiveToSession(sessionId, connectionId);
      return currentBySession;
    }

    // 查找本 connection 下所有主对话
    const freeConv = this.findAvailableConversation(connectionId, sessionId);

    if (freeConv) {
      convStore.bindConversationToSession(sessionId, freeConv.id, connectionId);
      if (focused()) await convStore.syncActiveToSession(sessionId, connectionId);
      return freeConv.id;
    }

    // 所有现有会话都被其他在线会话占用了，或者没有任何会话：创建专属新会话
    const newId = await convStore.newConversation(sessionId, connectionId, focused);
    if (closed()) convStore.unbindSessionConversation(sessionId);
    return newId;
  }

  /**
   * 当 SSH 会话断开或关闭 Tab 时触发：
   * 清理该 session 的绑定关系，释放其对 conversation 的独占占用。
   */
  public onSessionDisconnected(sessionId: string, connectionId?: string): void {
    const convStore = useConversationStore.getState();
    convStore.unbindSessionConversation(sessionId);

    // 若该 connection 下已无任何在线 session，清理连接层级缓存
    if (connectionId) {
      const sessionStore = useSessionStore.getState();
      const stillActive = Object.values(sessionStore.sessions).some(
        (s) => s.id !== sessionId && s.configId === connectionId,
      );
      if (!stillActive) {
        convStore.clearConnectionConversations(connectionId);
      }
    }

    // 会话断开时，收尾属于该 sessionId 的孤儿 running / waiting_approval tasks：
    // 界面上的转圈与「待审批」标注都由任务状态驱动，不收尾就会一直亮着。
    //
    // **必须**经 `finalizeTaskLocally`（而不是就地改 status）：只改 status 会
    // 同时丢掉三件收尾 —— 在飞卡片永久转圈、流通道没人拆（晚到的终态事件会把
    // **新回合**的锚点写成 completed、并删掉新任务正在飞的工具卡）、回合收尾
    // 状态不写（折叠判定只能拿 running 去猜）。
    //
    // 同一件事的另一半在后端：断连观察者按会话级联停止这些任务（
    // `agent::manager::stop_task_cascade`，与停止按钮同一套语义，含全部子 agent），
    // 所以这里标的「已取消」是真的取消了 —— 命令、后台作业、在飞的 LLM 调用都
    // 随之收场。
    //
    // 前端**不**为这些任务下发停止命令：断的是**这一个** SSH 会话，多机任务的
    // 子 agent 可能跑在别的机器上（`multi_host`），按单个任务下发会连它们一起
    // 误杀；后端观察者按「会话 → 任务树」停，边界才是对的。
    //
    // 为什么还要在本地同步收尾一遍，而不是等后端那条 `StreamEvent::Cancelled`
    // 自己落下来：通道必须**先**拆 —— 晚到的终态事件会按「自然结束」处理，把新
    // 回合的锚点写成 completed、并删掉新任务正在飞的工具卡。本地收尾之后那条
    // 事件在界面上就没有接收端了（后端仍会照常落库）。
    const taskStore = useTaskStore.getState();
    for (const [tid, task] of Object.entries(taskStore.tasks)) {
      if (task.sessionId === sessionId && isTaskBusy(task.status)) {
        finalizeTaskLocally(tid, 'cancelled');
      }
    }
  }
}

export const sessionConversationBindingManager = new SessionConversationBindingManager();
export const sessionConversationManager = sessionConversationBindingManager;
