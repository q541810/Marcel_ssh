import { create } from "zustand";
import type {
  AgentTask,
  AgentMessage,
  AgentMode,
  AgentTaskPlan,
  ConversationUsage,
  ContextUsageEvent,
  UserInputMetadata,
} from "@/lib/types";
import * as tauri from "@/lib/tauri";
import { getErrorMessage, parseAppError } from "@/lib/errors";
import { currentVision } from "@/lib/llmRegistry";
import {
  attachStreamListener,
  attachPlanListener,
  cleanupTaskListeners,
} from "./agentStreamManager";
import { flushLeftoverDeltas } from "./agentStreamHandlers";
import { conversationIsBusy, conversationIsRollingBack, useConversationStore } from "./conversationStore";
import { pendingModelSelection } from "./conversationModels";
import { resetAutoContinues } from "./wakeBudget";
import { isTaskAlive, isTaskBusy } from "@/lib/agentStatus";
import { useSettingsStore } from "./settingsStore";
import {
  useDebugStore,
  DEBUG_67_DEFAULT_SPEED,
  DEBUG_67_DEFAULT_TOKEN_LIMIT,
} from "./debugStore";
import { estimateTextTokens, usageFromContextEvent } from "@/lib/tokenUsage";
import { deletePersistedImagePaths } from "@/lib/imageAttach";
import { prepareAgentInput, encodeAgentImages } from "./agentDraftPayload";

export interface StartTaskOptions {
  conversationId?: string;
  jobNotice?: boolean;
  userInput?: UserInputMetadata;
  /** 用户消息通过发送前检查，可以提交与它一起做的选择。 */
  onInputAccepted?: () => void;
  /** 任务已启动但输入未获确认时，由来源恢复队列、选项等状态。缺省恢复至草稿。 */
  onInputRejected?: () => void;
}

/** 一个会话的 token 用量读数（实时事件写进来，重启后由会话数据兜底）。 */
export interface ConversationUsageEntry {
  usage: ConversationUsage;
  /** 生效上下文窗口（0 = 未配置）。后端 overlay 给的，前端不自己解析。 */
  windowTokens: number;
}

/** 一个运行中任务的输出 token 计数（见 `TaskState.taskOutputByConversation`）。 */
export interface TaskOutputEntry {
  base: number;
  settled: number;
  live: number;
}

/**
 * 新任务的输出计数初值：`base` = 此刻会话累计的 completionTokens（事件值优先、落库兜底，
 * 与 `contextUsage` 事件同口径），`settled` / `live` 从 0 起。
 *
 * **所有「开始一个任务」的入口都必须经它建条目**（主任务 `startTask`、子 agent 的
 * `registerSubTask`）：没有条目，`recordOutputDelta` / `recordContextUsage` 一律当无事发生，
 * 状态条会永远停在 0。
 */
export function newTaskOutputEntry(conversationId: string): TaskOutputEntry {
  const base =
    useTaskStore.getState().usageByConversation[conversationId]?.usage.completionTokens ??
    useConversationStore.getState().conversations[conversationId]?.usage?.completionTokens ??
    0;
  return { base, settled: 0, live: 0 };
}

export interface TaskState {
  tasks: Record<string, AgentTask>;
  activeTaskId: string | null;
  mode: AgentMode;
  plans: Record<string, AgentTaskPlan>;
  plansDirty: boolean;
  /**
   * 各会话的 token 用量读数，key = conversationId。
   *
   * 只装**实时事件**写进来的值（按会话分桶，子 agent 的事件进它自己的子会话
   * 桶）；重启后打开会话时读的是会话数据里的落库用量，由
   * `lib/tokenUsage.ts` 的 `conversationUsageView` 做「事件优先、落库兜底」的合成。
   *
   * 为什么只覆盖不累加：事件带的是**后端写库后**的累计值（与重启后读到的
   * 是同一个数字），累加会把每一轮算两遍。
   *
   * 刻意不做删除清理：条目大小约百字节、会话 id 不复用，上限就是「本次运行
   * 跑过任务的会话数」。
   */
  usageByConversation: Record<string, ConversationUsageEntry>;
  /**
   * **正在运行的任务**到目前为止的模型输出 token 数，key = conversationId
   * （一个会话同一时刻只有一个任务；每次 `startTask` 重置）。
   *
   * `base` = 任务开始时会话累计的 completionTokens；`settled` = 已结算轮次的精确值；
   * `live` = 当前轮流式文本的本地估算（该轮 `contextUsage` 到达时被精确值取代）。
   * 显示值 = `settled + live`。
   */
  taskOutputByConversation: Record<string, TaskOutputEntry>;
  unreadCompletedConversations: string[];
  /**
   * 正在手动压缩上下文的会话（key = conversationId；在册即为进行中）。
   *
   * **为什么压缩要上这张表**：压缩不是任务（不进 `tasks`），此前对「这个会话忙不
   * 忙」的所有判定完全不可见。而压缩卡片按「**提交那一刻**的队尾」落位，从快照
   * 到提交之间隔着一次完整的摘要调用（几十秒）——这期间写进来的消息会被卡片盖到
   * 后面，再被归档边界（最新一张卡之前的行）从后续所有请求里抹掉，等于静默丢
   * 上下文。在册期间 `conversationStore.conversationIsBusy` 为真，发送、`/` 菜单、
   * 撤回、后台作业自动继续、二次压缩全部让路。
   *
   * 与 `tasks` 的分工：这张表**只**回答「能不能往这个会话写东西」，不代表界面上的
   * 「任务」（不进任务中心抽屉）——压缩不是可停止的任务，它是该
   * 会话的一次独占操作，入口在 `conversationStore.compactConversation`。
   *
   * 只在前端存活期内有效（不落库）：压缩被中断/重启后本来就没有结果可留。
   */
  compacting: Record<string, true>;

  startTask: (
    sessionId: string,
    prompt: string,
    connectionId?: string,
    imageSources?: Array<Blob | string>,
    /** 撤回恢复图重发成功后要删除的旧落盘路径 */
    replaceImagePaths?: string[],
    /**
     * 开一轮的附加语义：
     * - `conversationId`：**指定**开在哪条会话，跳过 `ensureConversation` 的
     *   「当前活跃会话」启发式。自动继续必须用它：作业归属的会话可能不是
     *   用户此刻正在看的那条，走启发式会开错会话、还会把界面劫持过去。
     * - `jobNotice`：这一轮的 prompt 是系统替后台作业写的结算告知。它落库
     *   role=notice（界面上是独立告知卡），且**不算用户输入**（自动继续的
     *   额度只由真的用户输入重置）。
     */
    options?: StartTaskOptions,
  ) => Promise<string>;
  stopTask: (taskId: string) => Promise<void>;
  setMode: (mode: AgentMode, options?: { temporary: boolean }) => void;
  updateTaskStatus: (taskId: string, status: AgentTask["status"]) => void;
  setPlan: (taskId: string, plan: AgentTaskPlan) => void;
  getActivePlan: () => AgentTaskPlan | null;
  loadPersistedPlans: (
    conversationId: string,
    storedPlans: { taskId: string; plan: AgentTaskPlan; updatedAt: string }[],
  ) => void;
  clearPlansByConversation: (conversationId: string) => void;
  /** 撤回消息后应用后端返回的 plan（null = 清空该对话 plan） */
  applyPlanAfterTruncate: (
    conversationId: string,
    plan: AgentTaskPlan | null,
    planTaskId: string | null,
  ) => void;
  /**
   * 记一轮 LLM 请求后的用量快照（`contextUsage` 事件）。
   *
   * `conversationId` 来自**订阅该任务那条流时**用的会话 id（子 agent 是它自己
   * 的子会话），所以父子天然分桶、不重不漏。只覆盖不累加 —— 事件带的是后端
   * 写库后的累计值，前端的活就是把它显示出来。
   */
  recordContextUsage: (conversationId: string, ev: ContextUsageEvent) => void;
  /**
   * 任务之外花掉的 token（后台复盘）记进会话后，后端发来的新累计值。只换累计数，
   * `lastContext`（上下文占用）沿用后端读数——复盘不占这段对话的上下文。
   */
  applySideUsage: (conversationId: string, usage: ConversationUsage) => void;
  /** 流式文本增量（正文 / 思考 / 工具参数）→ 累加当前轮的输出 token 估算。 */
  recordOutputDelta: (conversationId: string, text: string) => void;
  /**
   * 同 [`recordOutputDelta`]，但直接给**已按片估算好的数字**——rAF 合帧路径
   * 攒一帧的增量只做一次 store 写入（逐 delta 调 `recordOutputDelta` 会绕过
   * 合帧、每个 delta 一次 zustand set）。
   */
  recordOutputTokens: (conversationId: string, tokens: number) => void;

  clearActiveTask: () => void;
  clearActiveTaskIf: (taskId: string) => void;
  markConversationUnreadCompleted: (conversationId: string) => void;
  clearConversationUnreadCompleted: (conversationId: string) => void;
  /** 进入「该会话正在手动压缩上下文」。**必须**与 `endCompaction` 成对，且放在
   *  `try/finally` 里：漏掉解锁 = 该会话的输入框永久禁用、发送永久被拦。 */
  beginCompaction: (conversationId: string) => void;
  /** 退出压缩占位（成功 / 跳过 / 失败 / 被取消都要走到）。 */
  endCompaction: (conversationId: string) => void;
}

const currentAssistantMessageId: Map<string, string> = new Map();
const stopRequests = new Map<string, symbol>();

// 保存图片是确定会话后、登记真实任务前唯一的异步步骤。这里不能提前创建可停止的
// 任务（写图可能失败，后端还没有任务），但会话已经由这次发送占用。
const preparingTaskImages = new Set<string>();
export function isPreparingTaskImages(conversationId: string): boolean {
  return preparingTaskImages.has(conversationId);
}

/** 任务列表只展示仍在进行或等待续派的任务。结束后保留计划和状态，
 * 释放对整份输入（含附件）的引用。查看、撤回和重试仍读对话里的原消息。 */
export function taskStatusFields(status: AgentTask["status"], prompt: string) {
  return { status, prompt: isTaskAlive(status) ? prompt : "" };
}

const DEBUG_67_CHUNK_SIZE = 10;

function waitForDebug67Chunk(speed: number): Promise<void> {
  const delay = 1000 / Math.max(1, speed);
  return new Promise((resolve) => globalThis.setTimeout(resolve, delay));
}

/**
 * Debug-only model substitute. It deliberately stays in the task store so
 * enabling the switch never reaches the Rust command or a real provider.
 * A task can still be cancelled through the normal stop button; the next
 * iteration observes its terminal status and exits.
 */
export async function runDebug67Simulation(
  taskId: string,
  conversationId: string,
  assistantMessageId: string,
  tokenLimit: number,
  speed: number,
  thinking: boolean,
): Promise<void> {
  if (thinking) {
    useConversationStore.getState().updateConversationMessages(conversationId, (messages) =>
      messages.map((message) =>
        message.id === assistantMessageId
          ? { ...message, isLoading: true, isThinking: true }
          : message,
      ),
    );
    await new Promise<void>((resolve) => globalThis.setTimeout(resolve, 1600));
    const task = useTaskStore.getState().tasks[taskId];
    if (!task || !isTaskBusy(task.status)) return;
  }

  let output = "";
  for (let offset = 0; offset < tokenLimit; offset += DEBUG_67_CHUNK_SIZE) {
    await waitForDebug67Chunk(speed);
    const task = useTaskStore.getState().tasks[taskId];
    if (!task || !isTaskBusy(task.status)) return;
    const chunk = Array.from(
      { length: Math.min(DEBUG_67_CHUNK_SIZE, tokenLimit - offset) },
      () => "67",
    ).join(" ");
    output += `${output ? " " : ""}${chunk}`;
    useConversationStore.getState().updateConversationMessages(conversationId, (messages) =>
      messages.map((message) =>
        message.id === assistantMessageId
          // Once the first chunk arrives, render the answer while the rest of
          // the local stream continues. `AgentMessage` intentionally hides
          // content for loading skeletons, so leaving this flag true would
          // make the simulated 67 output invisible until completion.
          ? { ...message, content: output, isLoading: false, isThinking: false }
          : message,
      ),
    );
  }

  useConversationStore.getState().updateConversationMessages(conversationId, (messages) =>
    messages.map((message) =>
      message.id === assistantMessageId
        ? { ...message, content: output, isLoading: false, isThinking: false }
        : message,
    ),
  );
  useConversationStore.getState().markTailTurnState(conversationId, "completed");
  useTaskStore.getState().updateTaskStatus(taskId, "completed");
  useTaskStore.getState().clearActiveTaskIf(taskId);
}

/**
 * 任务本地收尾（**唯一入口**）。
 *
 * 任何改写任务终态的路径都必须走它 —— 就地 `setState` 改 `status` 会同时
 * 绕过收尾契约的三件事（历史教训：绕开 `stopTask` 去改任务状态 = 绕过收尾）：
 * 1. `markAbortedToolFlags`：在飞的工具卡片标成「已中断」，否则永久转圈；
 * 2. `cleanupTaskListeners`：拆流通道。不拆的话晚到的终态事件仍会被当成模型
 *    自然结束处理（把回合写成 completed、把新任务正在飞的工具卡删掉）；
 * 3. `markTailTurnState`：落回合收尾状态（只有 completed 允许折叠回合，
 *    不写就只能拿 running 去猜）。后端也会落库，但收尾时通道已拆、
 *    前端收不到任何事件，**这里必须自己写**。
 *
 * 级联：连同该任务的全部后代子任务（subagent 工具派发）一起收尾 —— 后端
 * 取消/断连是整条线一起的，漏掉子任务会让它的终态事件被残留 listener 消费
 * 而误标 completed。
 * 幂等：只处理仍在运行中的任务，已终态的跳过（避免把「子任务已自然完成、
 * 主任务仍在等结果」误标成取消）。
 *
 * 用它收尾的是「前端自己决定的终态」（本地模拟停止 / 会话断连）；后端回灌的
 * 权威结论不经这里 —— 那是各 `handleXxx` 事件处理器的职责，它们的卡片与
 * 回合语义与本函数不同（completed 不算中断、failed 不是用户中断）。
 *
 * @returns 真正被收尾的 taskId（含级联到的子任务）
 */
export function finalizeTaskLocally(
  taskId: string,
  status: Extract<AgentTask["status"], "cancelled" | "failed">,
): string[] {
  // 收集该任务及其全部后代（BFS；每轮重读 tasks，子链可以任意深）
  const ids = [taskId];
  let i = 0;
  while (i < ids.length) {
    const parent = ids[i++];
    for (const [id, t] of Object.entries(useTaskStore.getState().tasks)) {
      if (t.parentTaskId === parent && !ids.includes(id)) ids.push(id);
    }
  }

  // 只处理运行中的任务（限定到各自所属对话，不误伤其他对话的工具卡片）
  const runningIds: string[] = [];
  for (const id of ids) {
    const task = useTaskStore.getState().tasks[id];
    if (!task || !isTaskBusy(task.status)) continue;
    runningIds.push(id);
    const convStore = useConversationStore.getState();
    // 先补齐这一帧还没上屏的尾行，再追加中断提示，最后才拆通道。
    flushLeftoverDeltas(id);
    convStore.markAbortedToolFlags(task.conversationId);
    const unsent = cleanupTaskListeners(id)?.disconnect();
    convStore.clearAllAssistantFlags(task.conversationId);
    // 本地收尾会拆通道，后续 Cancelled 事件未必能收到，重试提示也在这里清理。
    convStore.clearRetryingFlags(task.conversationId);
    if (!unsent) convStore.markTailTurnState(task.conversationId, status);
  }

  if (runningIds.length === 0) return runningIds;
  useTaskStore.setState((state) => {
    const tasks = { ...state.tasks };
    let nextActive = state.activeTaskId;
    for (const id of runningIds) {
      const task = tasks[id];
      if (!task) continue;
      tasks[id] = { ...task, ...taskStatusFields(status, task.prompt) };
      if (state.activeTaskId === id) nextActive = null;
    }
    return { tasks, activeTaskId: nextActive };
  });
  return runningIds;
}

export const useTaskStore = create<TaskState>((set, get) => ({
  tasks: {},
  activeTaskId: null,
  mode: "agent",
  plans: {},
  plansDirty: false,
  usageByConversation: {},
  taskOutputByConversation: {},
  unreadCompletedConversations: [],
  compacting: {},

  startTask: async (
    sessionId: string,
    prompt: string,
    connectionId?: string,
    imageSources?: Array<Blob | string>,
    replaceImagePaths?: string[],
    options?: StartTaskOptions,
  ) => {
    const { mode } = get();
    const isJobNotice = options?.jobNotice === true;
    const requestedImages = imageSources ?? [];
    const { prompt: requestPrompt, userInput } = prepareAgentInput(
      prompt, isJobNotice ? undefined : options?.userInput, requestedImages.length,
    );
    const conversationStore = useConversationStore.getState();
    // 指定会话（自动继续）时不走 ensureConversation：它的选择依据是「当前
    // 活跃会话」，会给别的会话开轮时开错地方，并把界面切过去。
    const conversationId =
      options?.conversationId ??
      (await conversationStore.ensureConversation(
        sessionId,
        connectionId ?? "",
        // 首条正文可能被插件改写或拒绝，回执之前不能把原文存成标题。
        "新会话",
      ));
    // 选完模型立即发送时，只等本对话的选择写入，不等档位回读或全局设置落盘。
    const selection = pendingModelSelection(conversationId);
    if (selection) await selection.written;
    // 所有入口最终都经过这里，包括手动发送、排队、建议卡和后台作业唤醒。
    // ensureConversation 可能等过 IO，必须按最终会话再查一次，且在写图、追加消息之前。
    if (conversationIsBusy(conversationId)) {
      const message = conversationIsRollingBack(conversationId)
        ? "正在撤回消息，请稍后重试"
        : "该会话正在运行任务或压缩上下文，请稍后重试";
      throw Object.assign(new Error(message), {
        kind: "ConversationBusy", conversationId,
      });
    }

    // 验图和发送用同一模型，保存图片或补历史期间的选择留给下一轮。
    const conv = useConversationStore.getState().conversations[conversationId];
    const convModelId = selection ? selection.modelId : conv?.modelId ?? null;
    const effectiveVision = currentVision(
      useSettingsStore.getState().settings.llmRegistry,
      convModelId,
    );
    // 即使本轮只发路径，也要把快照留在本机历史。请求层按当次模型决定是否读取图像。
    if (requestedImages.length > 0 && !effectiveVision && !userInput?.imageOriginalPaths?.every(Boolean)) {
      const error = new Error("当前模型不支持图片，请更换模型或移除图片后发送");
      Object.assign(error, { conversationId });
      throw error;
    }
    const userMessageId = crypto.randomUUID();
    let imagePaths: string[] | undefined;
    if (requestedImages.length > 0) {
      preparingTaskImages.add(conversationId);
      try {
        // 占用会话后再逐张读取，失败时不发部分图片，也不把临时字符串带回草稿。
        const dataUrls = await encodeAgentImages(requestedImages);
        imagePaths = await tauri.agentSaveMessageImages(
          conversationId,
          userMessageId,
          dataUrls,
        );
      } catch (err) {
        conversationStore.updateConversationMessages(conversationId, (msgs) => [
          ...msgs,
          {
            id: crypto.randomUUID(),
            role: "system",
            content: `保存图片失败：${getErrorMessage(err)}`,
            timestamp: new Date().toISOString(),
          },
        ]);
        const e = err instanceof Error ? err : new Error(getErrorMessage(err));
        (e as Error & { stage?: string }).stage = "save_images";
        Object.assign(e, { conversationId });
        throw e;
      } finally {
        preparingTaskImages.delete(conversationId);
      }
    }

    // 后端拒绝并发开轮时草稿仍要复用原图。只有消息真正进入对话后才能回收。
    const commitInput = () => {
      if (!isJobNotice) resetAutoContinues(conversationId);
      if (imagePaths?.length && replaceImagePaths?.length) {
        void deletePersistedImagePaths(replaceImagePaths, tauri.agentDeleteMessageImage);
      }
    };

    const userMessage: AgentMessage = {
      id: userMessageId,
      // 自动继续那一轮：这条是系统替作业写的告知，不是用户打的字。
      role: isJobNotice ? "notice" : "user",
      content: requestPrompt,
      ...(userInput ? { userInput } : {}),
      timestamp: new Date().toISOString(),
      imagePaths,
    };

    const loadingAssistantId = crypto.randomUUID();
    const loadingAssistantMessage: AgentMessage = {
      id: loadingAssistantId,
      role: "assistant",
      content: "",
      timestamp: new Date().toISOString(),
      isLoading: true,
    };

    const undoMessages = conversationStore.appendMessages(conversationId, [
      userMessage,
      loadingAssistantMessage,
    ]);

    // 先生成 taskId 并挂载事件 listener，再启动后端任务，消除 startTask 返回前
    // 后端已发出首批事件或终态事件的竞态。
    const taskId = crypto.randomUUID();
    const debugState = useDebugStore.getState();
    const task: AgentTask = {
      id: taskId,
      sessionId,
      conversationId,
      prompt: requestPrompt,
      mode,
      status: "planning",
      starting: !debugState.debug67Mode,
      localOnly: debugState.debug67Mode,
      hasPlan: false,
      createdAt: new Date().toISOString(),
    };
    // 自动继续给**别的**会话开轮时，不能抢 `activeTaskId`：它是全局单槽，
    // 「正在跑的任务」的发送/停止按钮与回滚禁用都看它 —— 抢过来会把用户
    // 正在看的会话变成「运行中」，按回车被静默吞掉（正是这次要修掉的那种
    // 困惑）。给当前会话开轮（用户自己发消息）照旧占槽。
    const conversationIsActive =
      useConversationStore.getState().activeConversationId === conversationId;
    const previousActive = get().activeTaskId;
    const previousOutput = get().taskOutputByConversation[conversationId];
    set((state) => ({
      tasks: { ...state.tasks, [taskId]: task },
      taskOutputByConversation: {
        ...state.taskOutputByConversation,
        [conversationId]: newTaskOutputEntry(conversationId),
      },
      activeTaskId: conversationIsActive ? taskId : state.activeTaskId,
      // 用量读数**不在这里清**：它是按会话累计的落库值（跨任务接着算），
      // 新一轮的第一个 `contextUsage` 事件会带着后端算好的累计值覆盖过来。
    }));

    if (task.localOnly) {
      options?.onInputAccepted?.();
      commitInput();
      // Keep the task visible as running while the local simulator streams.
      // No listeners or backend command are created in this branch.
      set((state) => ({
        tasks: {
          ...state.tasks,
          [taskId]: { ...state.tasks[taskId], status: "executing" },
        },
      }));
      void runDebug67Simulation(
        taskId,
        conversationId,
        loadingAssistantId,
        debugState.debug67TokenLimit || DEBUG_67_DEFAULT_TOKEN_LIMIT,
        debugState.debug67Speed || DEBUG_67_DEFAULT_SPEED,
        debugState.debug67Thinking,
      );
      return taskId;
    }

    try {
      await Promise.all([
        attachStreamListener(taskId, conversationId, loadingAssistantId, isJobNotice ? undefined : {
          id: userMessageId, images: requestedImages, undoMessages,
          onInputAccepted: options?.onInputAccepted,
          onInputRejected: options?.onInputRejected,
        }),
        attachPlanListener(taskId),
      ]);
      const historySnapshot = await conversationStore.prepareHistorySnapshot(conversationId);
      // 等待原生监听或补历史期间断连，通道已拆且该次输入已经退还，不能再提交。
      const current = get().tasks[taskId];
      if (!current || !isTaskBusy(current.status)) {
        if (isJobNotice) throw new Error("任务已停止，后台作业通知尚未送达");
        commitInput();
        return taskId;
      }
      await tauri.agentStartTask(
        sessionId,
        requestPrompt,
        mode,
        conversationId,
        historySnapshot,
        taskId,
        convModelId,
        isJobNotice ? "job_notice" : undefined,
        userInput,
      );
    } catch (err) {
      cleanupTaskListeners(taskId);
      const current = get().tasks[taskId];
      if (!isJobNotice && (!current || !isTaskBusy(current.status))) {
        commitInput();
        return taskId;
      }
      let failure = parseAppError(err);
      // 保留原有兜底：普通启动失败仍补存用户输入。通知不是用户发言；占用冲突
      // 也不能补写，否则会把未被接受的消息插进另一轮（或压缩卡）里面。
      let rollback = isJobNotice || failure.kind === "ConversationBusy";
      if (!rollback) {
        try {
          await tauri.agentSaveUserMessage(
            conversationId,
            requestPrompt,
            userMessage.timestamp,
            imagePaths,
            userInput,
          );
        } catch (persistErr) {
          const persistence = parseAppError(persistErr);
          // 插件处理尚未完成时宿主会拒绝补写。未落库的原文不能留在下一轮历史。
          rollback = true;
          if (persistence.kind === "ConversationBusy") failure = persistence;
        }
      }
      set((state) => {
        const tasks = { ...state.tasks };
        delete tasks[taskId];
        const output = { ...state.taskOutputByConversation };
        if (previousOutput) output[conversationId] = previousOutput;
        else delete output[conversationId];
        const restore = rollback && previousActive && tasks[previousActive]?.conversationId === conversationId
          ? previousActive : null;
        return {
          tasks,
          taskOutputByConversation: output,
          activeTaskId:
            state.activeTaskId === taskId ? restore : state.activeTaskId,
        };
      });
      if (rollback) {
        undoMessages();
        if (imagePaths?.length) void deletePersistedImagePaths(imagePaths, tauri.agentDeleteMessageImage);
        // 不带 start_task 阶段，草稿与发送队列才会把未提交的输入放回原处。
        throw Object.assign(new Error(failure.message), { kind: failure.kind, conversationId });
      }
      commitInput();
      conversationStore.updateConversationMessages(conversationId, (msgs) => [
        ...msgs.filter((m) => m.id !== loadingAssistantId),
        {
          id: crypto.randomUUID(),
          role: "system",
          content: `启动任务失败：${getErrorMessage(err)}`,
          timestamp: new Date().toISOString(),
        },
      ]);
      const e = err instanceof Error ? err : new Error(getErrorMessage(err));
      (e as Error & { stage?: string }).stage = "start_task";
      Object.assign(e, { conversationId });
      throw e;
    }

    set((state) => {
      const current = state.tasks[taskId];
      if (!current?.starting) return state;
      return { tasks: { ...state.tasks, [taskId]: { ...current, starting: false } } };
    });
    commitInput();
    return taskId;
  },

  stopTask: async (taskId: string) => {
    const task = get().tasks[taskId];
    if (!task || !isTaskBusy(task.status)) return;
    const request = Symbol();
    stopRequests.set(taskId, request);
    set((state) => {
      const task = state.tasks[taskId];
      if (!task || !isTaskBusy(task.status)) return state;
      return { tasks: { ...state.tasks, [taskId]: { ...task, stopRequested: true, stopping: true } } };
    });
    try {
      if (task.localOnly) {
        finalizeTaskLocally(taskId, "cancelled");
      } else {
        // 命令返回只说明取消请求已记录，工具仍可能在收尾。
        // 保留 busy、卡片和监听，等 cancelled / done / error 事件确认退出。
        await tauri.agentStopTask(taskId);
      }
    } catch (error) {
      // 重试可以与旧请求交叠；旧请求的失败不能覆盖新请求的等待状态。
      if (stopRequests.get(taskId) !== request) return;
      set((state) => {
        const task = state.tasks[taskId];
        if (!task || !isTaskBusy(task.status)) return state;
        return { tasks: { ...state.tasks, [taskId]: { ...task, stopping: false } } };
      });
      // 停止意图保留到这次任务结束，队列与自动继续不自行恢复。
      throw error;
    } finally {
      if (stopRequests.get(taskId) === request) stopRequests.delete(taskId);
    }
  },



  setMode: (mode, options) => {
    set({ mode });
    if (options?.temporary) return;
    const settingsStore = useSettingsStore.getState();
    if (
      settingsStore.loaded &&
      settingsStore.settings.defaultAgentMode !== mode
    ) {
      settingsStore.update({ defaultAgentMode: mode }).catch((err) => {
        console.error("[taskStore] persist defaultAgentMode failed", err);
      });
    }
  },

  updateTaskStatus: (taskId: string, status: AgentTask["status"]) => {
    set((state) => {
      const task = state.tasks[taskId];
      if (!task) return state;
      return {
        tasks: { ...state.tasks, [taskId]: { ...task, ...taskStatusFields(status, task.prompt) } },
      };
    });
  },




  setPlan: (taskId: string, plan: AgentTaskPlan) => {
    set((state) => ({
      plans: { ...state.plans, [taskId]: plan },
      plansDirty: !state.plansDirty,
    }));
  },

  getActivePlan: () => {
    const activeTaskId = get().activeTaskId;
    if (!activeTaskId) return null;
    return get().plans[activeTaskId] || null;
  },

  loadPersistedPlans: (conversationId, storedPlans) => {
    set((state) => {
      const newPlans = { ...state.plans };
      const newTasks = { ...state.tasks };
      // 先清理当前 conversationId 下的旧占位 task 和对应 plan，
      // 避免切换对话时旧数据累积。真实 task（sessionId 非空）保留。
      for (const [tid, t] of Object.entries(newTasks)) {
        if (t.conversationId === conversationId && !t.sessionId) {
          delete newTasks[tid];
          delete newPlans[tid];
        }
      }
      for (const sp of storedPlans) {
        // 原样加载 plan，完全还原重启前状态（包括 in_progress item 的旋转
        // 图标——这符合事实，task 确实中断在那一步）。
        newPlans[sp.taskId] = sp.plan;
        // 为重启前的 task 创建轻量占位条目，使 PlanList selector 能按
        // conversationId 找到对应 plan。sessionId 用空字符串标记占位 task，
        // PlanList 据此跳过"task 完成 + plan 全终态 → 隐藏"检查。
        if (!newTasks[sp.taskId]) {
          newTasks[sp.taskId] = {
            id: sp.taskId,
            sessionId: "",
            conversationId,
            prompt: "",
            mode: "agent",
            status: "completed",
            createdAt: sp.updatedAt,
          };
        }
      }
      return { plans: newPlans, tasks: newTasks };
    });
  },

  clearPlansByConversation: (conversationId) => {
    set((state) => {
      const newPlans = { ...state.plans };
      const newTasks = { ...state.tasks };
      let changed = false;
      for (const [tid, t] of Object.entries(newTasks)) {
        if (t.conversationId === conversationId) {
          delete newTasks[tid];
          delete newPlans[tid];
          changed = true;
        }
      }
      return changed ? { plans: newPlans, tasks: newTasks } : state;
    });
  },

  applyPlanAfterTruncate: (conversationId, plan, planTaskId) => {
    set((state) => {
      const newPlans = { ...state.plans };
      const newTasks = { ...state.tasks };
      for (const [tid, t] of Object.entries(newTasks)) {
        if (t.conversationId === conversationId) {
          delete newTasks[tid];
          delete newPlans[tid];
        }
      }
      if (plan && planTaskId) {
        const restored = { ...plan, taskId: planTaskId };
        newPlans[planTaskId] = restored;
        if (!newTasks[planTaskId]) {
          newTasks[planTaskId] = {
            id: planTaskId,
            sessionId: "",
            conversationId,
            prompt: "",
            mode: "agent",
            status: "completed",
            createdAt: new Date().toISOString(),
          };
        } else {
          newTasks[planTaskId] = {
            ...newTasks[planTaskId],
            conversationId,
          };
        }
      }
      return {
        plans: newPlans,
        tasks: newTasks,
        plansDirty: !state.plansDirty,
      };
    });
  },

  recordOutputDelta: (conversationId, text) => {
    if (!text) return;
    set((state) => {
      const cur = state.taskOutputByConversation[conversationId];
      if (!cur) return state;
      return {
        taskOutputByConversation: {
          ...state.taskOutputByConversation,
          [conversationId]: { ...cur, live: cur.live + estimateTextTokens(text) },
        },
      };
    });
  },

  recordOutputTokens: (conversationId, tokens) => {
    if (tokens <= 0) return;
    set((state) => {
      const cur = state.taskOutputByConversation[conversationId];
      if (!cur) return state;
      return {
        taskOutputByConversation: {
          ...state.taskOutputByConversation,
          [conversationId]: { ...cur, live: cur.live + tokens },
        },
      };
    });
  },

  recordContextUsage: (conversationId, ev) => {
    set((state) => {
      const cur = state.taskOutputByConversation[conversationId];
      if (!cur) return {};
      // provider 报了输出用量 → 精确值覆盖；没报（增量为 0）→ 把估算并入已结算，数字不回落。
      const exact = Math.max(0, ev.completionTokens - cur.base);
      return {
        taskOutputByConversation: {
          ...state.taskOutputByConversation,
          [conversationId]: {
            base: cur.base,
            settled: exact > 0 ? Math.max(exact, 0) : cur.settled + cur.live,
            live: 0,
          },
        },
      };
    });
    set((state) => ({
      usageByConversation: {
        ...state.usageByConversation,
        [conversationId]: {
          usage: usageFromContextEvent(ev),
          windowTokens: ev.contextWindow,
        },
      },
    }));
  },

  applySideUsage: (conversationId, usage) => {
    set((state) => {
      const prev = state.usageByConversation[conversationId];
      const windowTokens =
        prev?.windowTokens ??
        useConversationStore.getState().conversations[conversationId]?.contextWindow ??
        0;
      return {
        usageByConversation: {
          ...state.usageByConversation,
          [conversationId]: { usage, windowTokens },
        },
      };
    });
  },

  clearActiveTask: () => {
    set({ activeTaskId: null });
  },

  clearActiveTaskIf: (taskId: string) => {
    set((state) => ({
      activeTaskId: state.activeTaskId === taskId ? null : state.activeTaskId,
    }));
  },

  markConversationUnreadCompleted: (conversationId: string) => {
    set((state) => {
      if (state.unreadCompletedConversations.includes(conversationId)) return state;
      return {
        unreadCompletedConversations: [
          ...state.unreadCompletedConversations,
          conversationId,
        ],
      };
    });
  },

  clearConversationUnreadCompleted: (conversationId: string) => {
    set((state) => {
      if (!state.unreadCompletedConversations.includes(conversationId)) return state;
      return {
        unreadCompletedConversations: state.unreadCompletedConversations.filter(
          (id) => id !== conversationId,
        ),
      };
    });
  },

  beginCompaction: (conversationId: string) => {
    set((state) => {
      if (state.compacting[conversationId]) return state;
      return { compacting: { ...state.compacting, [conversationId]: true } };
    });
  },

  endCompaction: (conversationId: string) => {
    set((state) => {
      if (!state.compacting[conversationId]) return state;
      const next = { ...state.compacting };
      delete next[conversationId];
      return { compacting: next };
    });
  },
}));
