import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { ArrowUp, Bookmark, ChevronDown, ChevronRight, Loader2, Plus, Square, X } from "lucide-react";
import { Archive, ArchiveRestore, Pencil, Pin, Trash2 } from "lucide-react";
import { useAgent } from "@/hooks/useAgent";
import { useAgentAttachments } from "@/hooks/useAgentAttachments";
import { useAgentDraftActions } from "@/hooks/useAgentDraftActions";
import { EMPTY_DRAFT, useAgentDraftStore } from "@/stores/agentDraftStore";
import DraftAttachments from "@/components/agent/DraftAttachments";
import DraftSkillChips from "@/components/agent/DraftSkillChips";
import AgentQueueTray from "@/components/agent/AgentQueueTray";
import { ForkOriginBar } from "@/components/agent/panel/ForkOriginBar";
import { ForkMark } from "@/components/agent/ForkMark";
import { useTaskStore } from "@/stores/taskStore";
import { useJobStore } from "@/stores/jobStore";
import { getConversationAgentStatus, taskCenterEntry } from "@/stores/agentStatusSelectors";
import { AgentStatusIndicator } from "@/components/agent/AgentStatusIndicator";
import MobileActiveAgentsSheet from "./MobileActiveAgentsSheet";
import { useAnimatedPresence } from "@/hooks/useAnimatedPresence";
import { useConnectionStore } from "@/stores/connectionStore";
import { useSessionStore } from "@/stores/sessionStore";
import {
  useConversationStore,
  conversationIsBusy,
} from "@/stores/conversationStore";
import { sessionConversationBindingManager } from "@/stores/sessionConversationBindingManager";
import { resolveForkAnchor } from "@/lib/forkConversation";
import { groupConversationsWithPinned } from "@/lib/dateGrouping";
import { getErrorMessage } from "@/lib/errors";
import {
  canOpenCommandMenu,
  compactingSelectorOf,
  deriveSubAgentDispatch,
} from "@/lib/agentPanelDerived";
import { AGENT_MODES } from "@/lib/constants";
import { useModePulse } from "@/hooks/useModePulse";
import { currentVision } from "@/lib/llmRegistry";
import { useSettingsStore } from "@/stores/settingsStore";
import type { AgentMessage, AgentMode, Skill } from "@/lib/types";
import { expandSkillForInput } from "@/lib/skillInvocation";
import MobileSessionTranscript from "./MobileSessionTranscript";
import { AgentDraft, AgentTextarea } from "@/components/agent/AgentDraft";
import { useAgentInputMaxHeight } from "@/hooks/useViewportSize";
import { isCommandDraft } from "@/components/agent/agentCommandEntries";
import PlanList from "@/components/agent/PlanList";
import AgentCommandMenu from "@/components/agent/AgentCommandMenu";
import { ContextMeterRing } from "@/components/agent/ContextMeterRing";
import { TokenUsagePanel } from "@/components/agent/TokenUsagePanel";
import { contextMeterView, formatPercent } from "@/lib/tokenUsage";
import { ReasoningEffortPicker } from "@/components/agent/ReasoningEffortPicker";
import {
  DEBUG_REASONING_EFFORTS,
  useDebugStore,
} from "@/stores/debugStore";
import { effectiveModel, modelLabel, modelReasoningEfforts } from "@/lib/llmRegistry";
import { registerBackHandler } from "@/lib/backHandler";
import MobileChatHistorySheet from "./MobileChatHistorySheet";
import MobileMultiHostPicker from "./MobileMultiHostPicker";
import MobileSheet from "./ui/MobileSheet";
import { InjectedMemoryList } from "@/components/memory/InjectedMemories";
import { useInjectedMemories } from "@/components/memory/useInjectedMemories";
import {
  agentEmptyStateReason,
  canSendAgentPrompt,
  resolveAgentIds,
  type AgentEmptyStateReason,
} from "./agentUi";
import MobileSessionSwitcher, { SessionCountButton } from "./MobileSessionSwitcher";
import { useLinuxReconnectIssue, useLinuxStore } from "@/stores/linuxStore";
import { requestMobileReconnect, useMobileSessions } from "./mobileSessions";
import { canReconnectSession, sessionTitle, sessionStatusLabel } from "./sessionUi";
import { MascotHero } from "@/components/mascot/MascotPerch";
import { mascotForEmptyState } from "@/lib/mascot/mood";

interface MobileAgentHostProps {
  /** When false, host stays mounted but hidden (tab keep-alive). */
  visible?: boolean;
}

const EMPTY_STATE_COPY: Record<
  Exclude<AgentEmptyStateReason, "ready">,
  { title: string; body: string }
> = {
  "no-session": {
    title: "未选择会话",
    body: "请先在终端页打开会话。",
  },
  connecting: {
    title: "正在连接…",
    body: "连接完成后可使用智能助手。",
  },
  disconnected: {
    title: "连接已断开",
    body: "重新连接后即可继续。",
  },
  error: {
    title: "连接失败",
    body: "请在终端页检查连接后重试。",
  },
  "no-config": {
    title: "无法使用助手",
    body: "当前会话未绑定已保存连接，请从连接列表重新连接。",
  },
};

export default function MobileAgentHost({
  visible = true,
}: MobileAgentHostProps) {
  const activeSession = useSessionStore((s) => {
    const id = s.activeSessionId;
    return id ? (s.sessions[id] ?? null) : null;
  });
  const connections = useConnectionStore((s) => s.connections);
  const linuxIssue = useLinuxReconnectIssue(activeSession);
  const ids = resolveAgentIds(activeSession);
  /** Connected + bound saved connection — required for conversation/task IPC. */
  const canInteract = !!ids && activeSession?.status === "connected";
  const forceReasoningEffortPicker = useDebugStore(
    (s) => s.forceReasoningEffortPicker,
  );
  const emptyReason = agentEmptyStateReason(activeSession);
  const showMascot = useSettingsStore((s) => s.settings.showMascot ?? true);

  const {
    stopActiveTask,
    mode,
    setMode,
    setInputDraft,
    isRunning,
    isStopping,
    conversations,
    activeConversationId,
    draftKey,
    draftConversationId,
    draftSendUnavailableReason,
    newConversation,
    renameConversation,
    setConversationPinned,
    archivedConversations,
    archivedLoading,
    loadArchivedConversations,
    archiveConversation,
    unarchiveConversation,
    deleteArchivedConversation,
    setConversationModel,
    setConversationEffort,
    syncActiveToConnection,
    activeUsageView,
  } = useAgent({ subscribeMessages: false, subscribeDraft: false });

  // 当前会话（含会话级模型记忆 overlay）：提前到 vision 依赖之前
  const activeConversation = activeConversationId
    ? (conversations[activeConversationId] ?? null)
    : null;
  const bound = useConversationStore(s => activeSession ? s.activeConversationBySession[activeSession.id] : undefined);
  const isSubConversation = !!activeConversation?.parentConversationId;
  const viewingChild =
    isSubConversation &&
    (activeConversation?.parentConversationId === bound ||
      activeConversation?.connectionId === activeSession?.configId);
  const parentConversationId = activeConversation?.parentConversationId ?? null;
  // 图片支持按「当前会话实际生效模型」判定（会话记忆 → 全局最近使用）
  const registry = useSettingsStore((s) => s.settings.llmRegistry);
  const visionEnabled = currentVision(registry, activeConversation?.modelId ?? null);
  const attachments = useAgentAttachments({
    conversationId: draftConversationId,
    sessionId: activeSession?.id ?? null,
    visionEnabled,
    canInteract,
    subscribeText: false,
    sendUnavailableReason: draftSendUnavailableReason,
  });
  // 本会话是否正在手动压缩上下文（订阅而非直接读：压缩一开始就要禁用发送并
  // 显示原因，不能等第一条压缩事件把它带出来）
  const isCompacting = useTaskStore(compactingSelectorOf(activeConversationId));
  // 「会话忙」= 任务在跑或正在压缩 —— 发送、`/` 菜单、撤回共用这一个判定
  // （与桌面同源，见 conversationStore.conversationIsBusy）。
  const conversationBusy = isRunning || isCompacting;

  // 占用环读数（百分比、未配置窗口的降级都由 `lib/tokenUsage.ts` 定，与桌面端同一份）
  const meter = contextMeterView(activeUsageView?.usage, activeUsageView?.windowTokens);

  const [modeOpen, setModeOpen] = useState(false);
  const [historyOpen, setHistoryOpen] = useState(false);
  /** 抽屉两种视图：默认列表 / 已归档（归档先落库、再切走，见 conversationStore）。 */
  const [historyMode, setHistoryMode] = useState<"active" | "archived">("active");
  const [archiveError, setArchiveError] = useState<string | null>(null);
  const modePresence = useAnimatedPresence(modeOpen);
  const historyPresence = useAnimatedPresence(historyOpen);
  /** 未连接时的只读历史浏览面板（对齐桌面 AgentPanel 的 ChatHistoryModal 分支） */
  const [historyBrowserOpen, setHistoryBrowserOpen] = useState(false);
  const [activeAgentsSheetOpen, setActiveAgentsSheetOpen] = useState(false);
  /** Token 用量面板（输入框行那个占用环点开）。 */
  const [usageSheetOpen, setUsageSheetOpen] = useState(false);
  const [memorySheetOpen, setMemorySheetOpen] = useState(false);
  const injectedMemories = useInjectedMemories(activeConversationId, activeSession?.id ?? null);
  const [deleteTargetId, setDeleteTargetId] = useState<string | null>(null);
  const [rollbackHint, setRollbackHint] = useState<string | null>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const composerRef = useRef<HTMLDivElement>(null);
  const inputMaxHeight = useAgentInputMaxHeight(composerRef, !isSubConversation);
  const rollbackHintTimerRef = useRef<ReturnType<typeof setTimeout> | null>(
    null,
  );
  const userJustSentRef = useRef(false);

  const [renameTargetId, setRenameTargetId] = useState<string | null>(null);
  const [renameTitleInput, setRenameTitleInput] = useState("");

  const tasks = useTaskStore((s) => s.tasks);
  const unreadCompletedConversations = useTaskStore(
    (s) => s.unreadCompletedConversations,
  );
  /**
   * 当前子对话的派发信息：
   * - `mode`（plan 只读调研 / agent 读写执行）驱动输入区文案；
   * - `isLocal` 判定它是不是**本机**子任务 —— 横条据此标「本机」，否则用户
   *   会以为这条子对话跑在某台服务器上。
   *
   * 派生逻辑与桌面 `AgentPanel` 共用 `lib/agentPanelDerived` 的
   * `deriveSubAgentDispatch`（哨兵值口径等细节见其注释）。
   */
  const subAgentDispatch = useMemo(
    () => deriveSubAgentDispatch(tasks, activeConversationId),
    [tasks, activeConversationId],
  );
  const { mode: subAgentMode, isLocal: subAgentIsLocal } = subAgentDispatch;
  // 后台作业（跨会话）：header 胶囊与任务/作业中心的显示入口依赖它——
  // 「有需要用户知道结局的作业」（重启恢复出来的 interrupted）同样要给入口：
  // 那种状态下没有任何 running，只看 running 的话抽屉就永远打不开。
  // 判定与桌面 AgentPanel 共用 `taskCenterEntry`（见其注释）。
  const jobs = useJobStore((s) => s.jobs);
  // interrupted 作业的已读表：读过结局说明的不再触发警示胶囊（口径见 taskCenterEntry）
  const readInterrupted = useJobStore((s) => s.readInterrupted);
  const taskCenter = useMemo(
    () => taskCenterEntry(tasks, jobs, activeConversationId ?? null, readInterrupted),
    [tasks, jobs, activeConversationId, readInterrupted],
  );
  const [agentsSheetTab, setAgentsSheetTab] = useState<"agents" | "jobs">("agents");

  const sessionConversations = useMemo(
    () =>
      Object.values(conversations).filter(
        (c) =>
          ids?.configId != null &&
          c.connectionId === ids.configId &&
          // 子agent对话不在会话列表展示：只通过主对话的 task 卡片进入/返回
          !c.parentConversationId,
      ),
    [conversations, ids?.configId],
  );

  const groupedSessionConversations = useMemo(
    () => groupConversationsWithPinned(sessionConversations),
    [sessionConversations],
  );

  const handleStartRename = (convId: string, currentTitle: string) => {
    setRenameTargetId(convId);
    setRenameTitleInput(currentTitle);
  };

  const handleConfirmRename = async () => {
    if (!renameTargetId) return;
    const trimmed = renameTitleInput.trim();
    if (trimmed) {
      try {
        await renameConversation(renameTargetId, trimmed);
      } catch (err) {
        console.error("Failed to rename conversation:", err);
      }
    }
    setRenameTargetId(null);
    setRenameTitleInput("");
  };

  const currentModeInfo =
    AGENT_MODES.find((m) => m.value === mode) ?? AGENT_MODES[1];
  const modePulse = useModePulse(mode);

  useEffect(() => {
    if (!ids?.configId || !ids?.sessionId) return;
    // 首连由 useSessionLifecycle 分配未被其他标签占用的对话。切回时只恢复自己的绑定。
    const state = useConversationStore.getState();
    const bound = state.activeConversationBySession[ids.sessionId];
    if (!bound) return;
    const active = state.activeConversationId && state.conversations[state.activeConversationId];
    if (active && active.parentConversationId === bound) return;
    void syncActiveToConnection(ids.configId, ids.sessionId);
  }, [ids?.configId, ids?.sessionId, syncActiveToConnection]);

  const handleStop = useCallback(() => {
    void stopActiveTask();
  }, [stopActiveTask]);

  // 子agent对话：输入区替换为"返回主对话"条（子agent由主 Agent 停止，停止主 Agent 级联停止）
  // （activeConversation / isSubConversation / parentConversationId 已在顶部派生）

  const handleBackToParent = useCallback(() => {
    if (parentConversationId) {
      void sessionConversationBindingManager.openConversation(parentConversationId);
    }
  }, [parentConversationId]);

  const handleNewConversation = useCallback(async () => {
    if (!canInteract || !ids) return;
    try {
      await newConversation(ids.sessionId, ids.configId);
      setHistoryOpen(false);
    } catch (err) {
      console.error("Failed to create conversation:", err);
    }
  }, [canInteract, ids, newConversation]);

  const handleSelectConversation = useCallback(
    async (conversationId: string) => {
      try {
        await sessionConversationBindingManager.selectOrJumpToConversation(
          conversationId,
          ids?.sessionId ?? null,
        );
        setHistoryOpen(false);
      } catch (err) {
        console.error("Failed to switch conversation:", err);
      }
    },
    [ids?.sessionId],
  );

  const configId = ids?.configId ?? null;
  const archivedList = configId ? (archivedConversations[configId] ?? []) : [];
  const archivedLoadingNow = configId ? !!archivedLoading[configId] : false;

  const handleArchiveConversation = useCallback(
    async (conversationId: string) => {
      setArchiveError(null);
      try {
        await archiveConversation(conversationId);
      } catch (err) {
        setArchiveError(getErrorMessage(err));
      }
    },
    [archiveConversation],
  );

  const handleRestoreConversation = useCallback(
    async (conversationId: string) => {
      setArchiveError(null);
      try {
        await unarchiveConversation(conversationId);
      } catch (err) {
        setArchiveError(getErrorMessage(err));
      }
    },
    [unarchiveConversation],
  );

  const handleDeleteConversation = useCallback(async () => {
    if (!deleteTargetId) return;
    const id = deleteTargetId;
    setDeleteTargetId(null);
    try {
      await deleteArchivedConversation(id);
    } catch (err) {
      setArchiveError(getErrorMessage(err));
    }
  }, [deleteTargetId, deleteArchivedConversation]);

  const deleteTargetTitle = deleteTargetId
    ? (archivedList.find((c) => c.id === deleteTargetId)?.title ?? "该会话")
    : "";

  const showRollbackHint = useCallback((text: string) => {
    setRollbackHint(text);
    if (rollbackHintTimerRef.current)
      clearTimeout(rollbackHintTimerRef.current);
    rollbackHintTimerRef.current = setTimeout(
      () => setRollbackHint(null),
      3200,
    );
  }, []);

  useEffect(() => () => {
    if (rollbackHintTimerRef.current) clearTimeout(rollbackHintTimerRef.current);
  }, []);

  const onRollbackRestored = useCallback((removedCount: number) => {
    showRollbackHint(`已撤回 ${removedCount} 条消息，文字与附件已恢复到草稿`);
  }, [showRollbackHint]);

  // ── 分叉（与桌面 AgentPanel 同一套语义） ─────────────────────────────────
  const handleForkAt = useCallback(
    async (messageId: string) => {
      if (!activeConversationId) return;
      // 锚点从 live 消息解析：dbId 优先（messageSaved 已回填），live 回合由
      // 回合起点时间戳兜底——只传前端临时 id 的话后端在库里解析不到。
      const messages =
        useConversationStore.getState().messages[activeConversationId] ?? [];
      await sessionConversationBindingManager.forkAndOpen(
        activeConversationId,
        resolveForkAnchor(messages, messageId),
        ids?.sessionId ?? null,
      );
    },
    [activeConversationId, ids?.sessionId],
  );

  const handleForkWhole = useCallback(() => {
    if (!activeConversationId) return;
    sessionConversationBindingManager
      .forkAndOpen(activeConversationId, null, ids?.sessionId ?? null)
      .catch((err) => {
        console.error("Failed to fork conversation:", err);
        showRollbackHint(`分叉失败：${getErrorMessage(err)}`);
      });
  }, [activeConversationId, ids?.sessionId, showRollbackHint]);

  const forkOrigin = activeConversation?.forkedFromId
    ? conversations[activeConversation.forkedFromId]
    : undefined;

  const { send: handleSend, rollback: handleRollbackMessage, sending } = useAgentDraftActions({
    attachments,
    sessionId: ids?.sessionId ?? null,
    connectionId: ids?.configId,
    conversationId: draftConversationId,
    canInteract,
    userJustSentRef,
    onRollback: onRollbackRestored,
  });

  const handleCopyMessage = useCallback(async (message: AgentMessage) => {
    try {
      await writeText(message.content);
    } catch (err) {
      console.error("Failed to copy message:", err);
    }
  }, []);

  // 任务收尾条的复制（与桌面同一契约：失败抛出，由收尾条提示「复制失败」）。
  const handleCopyText = useCallback(async (text: string) => {
    await writeText(text);
  }, []);

  // ── `/` 命令面板（与桌面同款组件）：输入以 "/" 开头时在输入框上方弹出，
  // 手机端以触摸点选为主；软键盘回车/发送语义不变。
  // 唤出门控（任务运行中/压缩中不唤出，理由见共享函数注释）与桌面
  // `AgentPanel` 共用 `canOpenCommandMenu`。
  const commandDraft = useAgentDraftStore((s) => isCommandDraft((s.drafts[draftKey] ?? EMPTY_DRAFT).text));
  // 命令菜单的已选技能 id：引用稳定（map 出的新数组会让菜单在宿主每次渲染时破 memo）
  const selectedSkillIds = useMemo(
    () => attachments.skills.map((skill) => skill.skillId),
    [attachments.skills],
  );
  const commandMenuOpen = canOpenCommandMenu(
    commandDraft,
    activeConversationId,
    conversationIsBusy,
  );

  const handleCompact = useCallback(() => {
    if (!activeConversationId) return;
    // 压缩结果/失败以消息卡片形式出现在会话列表里（compactConversation 内部处理）
    useConversationStore
      .getState()
      .compactConversation(activeConversationId)
      .catch((err) => {
        console.error("Failed to compact conversation:", err);
      });
  }, [activeConversationId]);

  // 「取消压缩」：中断正在跑的摘要调用（后端置位取消通道），随后走既有的
  // Skipped 分支把进行中的卡片转成「未完成：已取消」，会话占位随之释放。
  // 解锁交给 compactConversation 的 finally —— 这里提前放行会让「取消晚于摘要
  // 完成」的那次落库和新消息撞在一起。
  const handleCancelCompaction = useCallback(() => {
    if (!activeConversationId) return;
    void useConversationStore
      .getState()
      .cancelCompaction(activeConversationId)
      .catch((err) => {
        console.error("Failed to cancel compaction:", err);
      });
  }, [activeConversationId]);

  const handlePickSkill = useCallback(
    (skill: Skill) => {
      attachments.addSkill({
        skillId: skill.id,
        name: skill.name,
        content: expandSkillForInput(skill),
      });
      setInputDraft("");
    },
    [attachments, setInputDraft],
  );

  // 菜单打开时系统返回键 = 关闭（清空命令输入）
  useEffect(() => {
    if (!commandMenuOpen || !visible) return;
    return registerBackHandler(() => setInputDraft(""));
  }, [commandMenuOpen, setInputDraft, visible]);

  const tab = useMobileSessions((s) => (activeSession ? s.deck.tabs[activeSession.id] : undefined));
  const hostLabel = activeSession ? sessionTitle(activeSession, connections, tab) : '智能助手';
  const statusText = activeSession
    ? sessionStatusLabel(activeSession.status) + (activeSession.linuxId ? " · 本机 Linux" : "")
    : "无会话";

  return (
    <div
      className="marcel-viz-surface-page relative flex h-full min-h-0 flex-col bg-surface-sunken"
      data-region="mobile-agent"
    >
      <header
        className="flex flex-shrink-0 items-center gap-2 border-b border-edge-subtle bg-surface-sunken px-3 py-2"
        style={{ paddingTop: "max(0.5rem, env(safe-area-inset-top, 0px))" }}
      >
        <SessionCountButton />
        <MobileSessionSwitcher>
          <div className="truncate whitespace-nowrap text-body font-semibold text-fg">
            {hostLabel}
          </div>
          <div
            className={`truncate whitespace-nowrap text-caption ${
              activeSession?.status === "connected"
                ? "text-emerald-400"
                : activeSession?.status === "connecting"
                  ? "text-amber-400"
                  : activeSession?.status === "error"
                    ? "text-red-400"
                    : "text-fg-tertiary"
            }`}
          >
            {statusText}
            {isRunning ? (isStopping ? " · 正在停止" : " · 运行中") : ""}
          </div>
        </MobileSessionSwitcher>
        <MobileMultiHostPicker disabled={!canInteract || !ids} />
        {taskCenter.visible && (
          <button
            type="button"
            onClick={() => {
              setAgentsSheetTab(taskCenter.initialTab);
              setActiveAgentsSheetOpen(true);
            }}
            className={`flex flex-shrink-0 items-center gap-1 whitespace-nowrap px-2 py-1 border rounded-full text-meta font-medium pressable ${
              taskCenter.runningTasks.length === 0 && taskCenter.runningJobs.length === 0
                ? "bg-amber-500/10 border-amber-500/30 text-amber-300"
                : taskCenter.runningJobs.length > 0
                  ? "bg-sky-500/10 border-sky-500/30 text-sky-300"
                  : "bg-indigo-500/10 border-indigo-500/30 text-indigo-300"
            }`}
            title={
              taskCenter.runningTasks.length === 0 && taskCenter.runningJobs.length === 0
                ? "有上次运行留下的作业：结局未知，点开查看"
                : "查看所有运行中的任务与后台作业"
            }
          >
            {taskCenter.runningTasks.length === 0 && taskCenter.runningJobs.length === 0 ? (
              <svg
                className="h-3 w-3 flex-shrink-0"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
              >
                <path
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  strokeWidth={2}
                  d="M12 9v4m0 4h.01M10.29 3.86L1.82 18a2 2 0 001.71 3h16.94a2 2 0 001.71-3L13.71 3.86a2 2 0 00-3.42 0z"
                />
              </svg>
            ) : (
              <AgentStatusIndicator status="running" size="xs" />
            )}
            <span aria-label="任务和后台作业">
              {taskCenter.runningTasks.length + taskCenter.runningJobs.length ||
                taskCenter.attentionJobs.length}
            </span>
            <span className="sr-only">
              {taskCenter.runningTasks.length > 0 && `${taskCenter.runningTasks.length} 任务`}
              {taskCenter.runningTasks.length > 0 && taskCenter.runningJobs.length > 0 && " · "}
              {taskCenter.runningJobs.length > 0 && `${taskCenter.runningJobs.length} 作业`}
              {taskCenter.runningTasks.length === 0 && taskCenter.runningJobs.length === 0 &&
                `${taskCenter.attentionJobs.length} 作业中断`}
            </span>
          </button>
        )}
        <button
          type="button"
          onClick={() => void handleNewConversation()}
          disabled={!canInteract || !ids}
          className="hit-area rounded-lg bg-indigo-600 px-2.5 py-1.5 text-caption font-medium text-white pressable active:bg-indigo-500 disabled:opacity-40"
        >
          新对话
        </button>
        <button
          type="button"
          onClick={() => {
            // 对齐桌面 AgentPanel：已连接切会话，未连接只读浏览全部历史
            if (canInteract) {
              // 每次打开都从默认列表进入，并清掉上次的归档错误
              setHistoryMode("active");
              setArchiveError(null);
              setHistoryOpen((v) => !v);
            } else {
              setHistoryBrowserOpen(true);
            }
          }}
          className="hit-area rounded-lg bg-surface-raised px-2.5 py-1.5 text-caption text-fg pressable active:bg-state-mid"
        >
          历史
        </button>
      </header>

      {forkOrigin && !isSubConversation && (
        <ForkOriginBar
          mobile
          originTitle={forkOrigin.title}
          onBack={() => void handleSelectConversation(forkOrigin.id)}
        />
      )}

      {rollbackHint && (
        <div className="flex-shrink-0 border-b border-edge bg-surface px-3 py-1.5 text-center text-meta text-fg-secondary">
          {rollbackHint}
        </div>
      )}

      {activeSession && canReconnectSession(activeSession) && (
        <div className="flex shrink-0 items-center justify-between gap-2 border-b border-edge bg-surface px-3 py-1 text-meta text-fg-secondary">
          <span>
            {linuxIssue ?? (activeSession.status === 'error'
              ? '连接失败，可在终端查看原因'
              : '已断开，重连后可继续发送')}
          </span>
          <button
            type="button"
            className="hit-area pressable shrink-0 px-2 py-2 text-indigo-400"
            onClick={() =>
              linuxIssue ? useLinuxStore.getState().show(true) : requestMobileReconnect(activeSession.id)
            }
          >
            {linuxIssue ? '本机 Linux' : '重连'}
          </button>
        </div>
      )}
      <MobileSessionTranscript
        sessionId={activeSession?.id}
        conversationId={ids ? (viewingChild ? activeConversationId : draftConversationId) : null}
        readOnly={!!ids && !canInteract}
        canInteract={canInteract}
        rollbackDisabled={conversationBusy || sending}
        userJustSentRef={userJustSentRef}
        onRollback={handleRollbackMessage}
        onCopy={handleCopyMessage}
        onCopyText={handleCopyText}
        onFork={canInteract && !isSubConversation ? handleForkAt : undefined}
        mobile
        visible={visible}
        emptyState={<>
          {showMascot && (
            <div className="mt-10">
              <MascotHero state={mascotForEmptyState(emptyReason)} />
            </div>
          )}
          {emptyReason !== "ready" && (
            <div className={`${showMascot ? "mt-3" : "mt-10"} text-center text-body text-fg-tertiary`}>
              <p className="font-medium text-fg-secondary">
                {linuxIssue ? "当前会话仅供查看" : EMPTY_STATE_COPY[emptyReason].title}
              </p>
              <p className="mt-1">
                {linuxIssue
                  ? "点「历史」查看对话，或到「本机 Linux」打开其他环境。"
                  : EMPTY_STATE_COPY[emptyReason].body}
              </p>
            </div>
          )}
          {emptyReason === "ready" && (
            <div className={`${showMascot ? "mt-3" : "mt-10"} text-center text-body text-fg-tertiary`}>
              <p className="font-medium text-fg-secondary">
                {activeConversationId ? "暂无消息" : "暂无会话"}
              </p>
              <p className="mt-1">
                {activeConversationId
                  ? "描述您想做的事，智能助手会协助您。"
                  : "点击「新对话」开始，或直接输入发送。"}
              </p>
            </div>
          )}
        </>}
      />

      <PlanList />

      {historyPresence.mounted && canInteract && (
        <>
          <div
            className={`absolute inset-0 z-20 bg-black/40 ${
              historyPresence.phase === "exit"
                ? "mobile-backdrop-exit"
                : "mobile-backdrop-enter"
            }`}
            onClick={() => setHistoryOpen(false)}
          />
          <div
            onAnimationEnd={historyPresence.onAnimationEnd}
            className={`absolute inset-x-0 bottom-0 z-30 max-h-[55%] overflow-y-auto rounded-t-2xl border-t border-edge bg-surface p-3 shadow-overlay ${
              historyPresence.phase === "exit"
                ? "mobile-sheet-exit"
                : "mobile-sheet-enter"
            }`}
          >
            <div className="mb-2 flex items-center justify-between gap-2">
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => setHistoryMode("active")}
                  className={
                    "rounded-lg px-2 py-1 text-meta font-medium " +
                    (historyMode === "active"
                      ? "bg-fill text-fg"
                      : "text-fg-secondary active:bg-state-soft/60")
                  }
                >
                  历史会话
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setArchiveError(null);
                    setHistoryMode("archived");
                    if (configId) void loadArchivedConversations(configId);
                  }}
                  className={
                    "rounded-lg px-2 py-1 text-meta font-medium " +
                    (historyMode === "archived"
                      ? "bg-amber-950/50 text-amber-300"
                      : "text-fg-secondary active:bg-state-soft/60")
                  }
                >
                  已归档{archivedList.length > 0 ? ` (${archivedList.length})` : ""}
                </button>
              </div>
              <button
                type="button"
                onClick={() => {
                  setHistoryOpen(false);
                  setHistoryMode("active");
                }}
                className="text-meta text-fg-secondary"
              >
                关闭
              </button>
            </div>
            {archiveError && (
              <div
                role="alert"
                className="mb-2 rounded-lg border border-red-900/50 bg-red-950/40 px-3 py-2 text-meta text-red-300"
              >
                {archiveError}
              </div>
            )}
            {historyMode === "archived" ? (
              <div className="space-y-2">
                {archivedLoadingNow && (
                  <p className="py-6 text-center text-body text-fg-tertiary">
                    加载归档会话…
                  </p>
                )}
                {!archivedLoadingNow && archivedList.length === 0 && (
                  <p className="py-6 text-center text-body text-fg-tertiary">
                    暂无归档会话
                  </p>
                )}
                {archivedList.map((conv) => (
                  <div
                    key={conv.id}
                    className="flex items-center gap-1 rounded-lg border border-amber-900/30 bg-amber-950/20"
                  >
                    <div className="min-w-0 flex-1 px-3 py-2">
                      <div className="truncate text-body font-medium text-fg-secondary">
                        {conv.title}
                      </div>
                      <div className="mt-0.5 text-caption text-fg-tertiary">
                        归档于 {conv.archivedAt ? new Date(conv.archivedAt).toLocaleString() : '未知时间'}
                      </div>
                    </div>
                    <button
                      type="button"
                      onClick={() => void handleRestoreConversation(conv.id)}
                      className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft active:text-fg"
                      aria-label={`恢复 ${conv.title}`}
                      title="恢复会话"
                    >
                      <ArchiveRestore className="h-3.5 w-3.5" />
                    </button>
                    <button
                      type="button"
                      onClick={() => setDeleteTargetId(conv.id)}
                      className="mr-1 flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg text-red-400/80 active:bg-red-950/40"
                      aria-label={`永久删除 ${conv.title}`}
                      title="永久删除"
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </button>
                  </div>
                ))}
              </div>
            ) : sessionConversations.length === 0 ? (
              <p className="py-6 text-center text-body text-fg-tertiary">
                暂无历史会话
              </p>
            ) : (
              <div className="space-y-3">
                {groupedSessionConversations.map((group) => (
                  <div key={group.key} className="space-y-1">
                    <div className="px-1 text-caption font-semibold uppercase tracking-wider text-fg-tertiary">
                      {group.label}
                    </div>
                    <ul className="space-y-1">
                      {group.items.map((conv) => {
                        const active = conv.id === activeConversationId;
                        return (
                          <li
                            key={conv.id}
                            className={`flex items-center gap-1 rounded-lg ${
                              active
                                ? "bg-indigo-600/20 text-indigo-200"
                                : "bg-surface-raised/60 text-fg-secondary"
                            }`}
                          >
                            <button
                              type="button"
                              onClick={() => void handleSelectConversation(conv.id)}
                              className="min-w-0 flex-1 px-3 py-2 text-left text-body active:opacity-80 flex items-center justify-between gap-2"
                            >
                              <div className="min-w-0 flex-1">
                                <div className="truncate font-medium leading-snug">{conv.title}</div>
                                <div className="mt-0.5 text-caption text-fg-tertiary">
                                  {conv.forkedFromId && <ForkMark />}
                                  {new Date(conv.updatedAt).toLocaleString()}
                                </div>
                              </div>
                              <AgentStatusIndicator
                                status={getConversationAgentStatus(
                                  conv.id,
                                  tasks,
                                  unreadCompletedConversations,
                                )}
                                size="xs"
                              />
                            </button>
                            <button
                              type="button"
                              onClick={() =>
                                // 失败就原地不动 —— 必须接住，否则是未处理拒绝
                                setConversationPinned(conv.id, !conv.pinned).catch((err) =>
                                  console.error('Failed to toggle pin:', getErrorMessage(err)),
                                )
                              }
                              className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft active:text-fg"
                              aria-label={conv.pinned ? `取消置顶 ${conv.title}` : `置顶 ${conv.title}`}
                            >
                              <Pin className="h-3.5 w-3.5" />
                            </button>
                            <button
                              type="button"
                              onClick={() => handleStartRename(conv.id, conv.title)}
                              className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft active:text-fg"
                              aria-label={`重命名 ${conv.title}`}
                            >
                              <Pencil className="h-3.5 w-3.5" />
                            </button>
                            <button
                              type="button"
                              onClick={() => void handleArchiveConversation(conv.id)}
                              className="mr-1 flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft active:text-fg"
                              aria-label={`归档 ${conv.title}`}
                              title="归档会话（可恢复）"
                            >
                              <Archive className="h-3.5 w-3.5" />
                            </button>
                          </li>
                        );
                      })}
                    </ul>
                  </div>
                ))}
              </div>
            )}
          </div>
        </>
      )}

      <MobileSheet
        open={renameTargetId != null}
        onClose={() => setRenameTargetId(null)}
        title="重命名会话"
      >
        <div className="flex flex-col gap-3 px-4 pb-4">
          <input
            type="text"
            value={renameTitleInput}
            onChange={(e) => setRenameTitleInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                void handleConfirmRename();
              }
            }}
            placeholder="请输入会话名称"
            className="w-full rounded-xl field px-3.5 py-2.5 text-body text-fg"
            autoFocus
          />
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => setRenameTargetId(null)}
              className="flex-1 rounded-xl bg-fill px-4 py-2.5 text-body font-medium text-fg-secondary active:bg-state-mid"
            >
              取消
            </button>
            <button
              type="button"
              onClick={() => void handleConfirmRename()}
              disabled={!renameTitleInput.trim()}
              className="flex-1 rounded-xl bg-indigo-600 px-4 py-2.5 text-body font-medium text-white disabled:opacity-50 active:bg-indigo-500"
            >
              保存
            </button>
          </div>
        </div>
      </MobileSheet>

      <MobileSheet
        open={deleteTargetId != null}
        onClose={() => setDeleteTargetId(null)}
        title="永久删除会话"
      >
        <div className="flex flex-col gap-2 px-4 pb-4">
          <p className="pb-1 text-body text-fg-secondary">
            永久删除会话「{deleteTargetTitle}」？消息会一起删除，此操作不可撤销。
            若只是想让它从列表里消失，请改用归档。
          </p>
          <button
            type="button"
            onClick={() => void handleDeleteConversation()}
            className="rounded-xl bg-red-600 px-4 py-3 text-body font-medium text-white active:bg-red-500"
          >
            永久删除
          </button>
          <button
            type="button"
            onClick={() => setDeleteTargetId(null)}
            className="rounded-xl px-4 py-3 text-body text-fg-secondary active:bg-state-soft"
          >
            取消
          </button>
        </div>
      </MobileSheet>

      <MobileSheet
        open={usageSheetOpen}
        onClose={() => setUsageSheetOpen(false)}
        title="Token 用量"
      >
        <div className="px-4 pb-4 text-body">
          <TokenUsagePanel
            usage={activeUsageView?.usage}
            windowTokens={activeUsageView?.windowTokens ?? 0}
          />
          {/* 上下文里除了对话本身还带着什么：长期记忆（桌面在面板头部，手机放这里） */}
          <button
            type="button"
            disabled={!canInteract}
            onClick={() => {
              setUsageSheetOpen(false);
              setMemorySheetOpen(true);
            }}
            className="mt-3 flex w-full items-center gap-2 rounded-xl border border-edge-subtle bg-surface px-3 py-3 text-left pressable disabled:opacity-40"
          >
            <Bookmark className="h-4 w-4 flex-shrink-0 text-fg-secondary" aria-hidden />
            <span className="min-w-0 flex-1 text-fg">这段对话带着的记忆</span>
            <span className="text-meta text-fg-tertiary">
              {!canInteract
                ? "连接后可查看"
                : injectedMemories.data
                  ? injectedMemories.data.enabled
                    ? `${injectedMemories.data.items.length} 条`
                    : "已关闭"
                  : ""}
            </span>
            <ChevronRight className="h-4 w-4 flex-shrink-0 text-fg-disabled" aria-hidden />
          </button>
        </div>
      </MobileSheet>

      <MobileSheet
        open={memorySheetOpen}
        onClose={() => setMemorySheetOpen(false)}
        title="记忆"
      >
        <div className="px-4 pb-4 text-body">
          <InjectedMemoryList
            data={injectedMemories.data}
            error={injectedMemories.error}
            focus={activeSession?.configId ? { scope: "host", key: activeSession.configId } : undefined}
            mobile
            onNavigate={() => setMemorySheetOpen(false)}
          />
        </div>
      </MobileSheet>

      <MobileChatHistorySheet
        open={historyBrowserOpen}
        onClose={() => setHistoryBrowserOpen(false)}
      />

      <MobileActiveAgentsSheet
        open={activeAgentsSheetOpen}
        onClose={() => setActiveAgentsSheetOpen(false)}
        initialTab={agentsSheetTab}
      />

      {isSubConversation ? (
        <div className="flex-shrink-0 border-t border-edge-subtle p-3">
          <div className="flex items-center gap-3 rounded-xl border border-edge/60 bg-surface/70 px-3 py-3">
            <button
              type="button"
              onClick={handleBackToParent}
              className="flex flex-shrink-0 items-center gap-1 rounded-lg bg-indigo-600/20 px-2.5 py-1.5 text-caption font-medium text-indigo-300 pressable active:bg-indigo-600/30 hit-area"
            >
              <svg
                className="h-3.5 w-3.5"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
              >
                <path
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  strokeWidth={2}
                  d="M10 19l-7-7m0 0l7-7m-7 7h18"
                />
              </svg>
              返回主对话
            </button>
            <div className="min-w-0 flex-1 border-l border-edge/50 pl-3">
              <div className="flex min-w-0 items-center gap-1.5 text-meta text-fg-secondary">
                {/* 本机子任务（local_subagent）：这条子对话在用户这台电脑上跑，
                    没有 SSH 会话。不标的话用户会以为它跑在某台服务器上。
                    措辞与桌面一致（任务/作业中心的 `本机`、本机工具审批横幅）。 */}
                {subAgentIsLocal && (
                  <span className="flex-shrink-0 rounded border border-sky-500/30 bg-sky-500/10 px-1.5 py-0.5 text-caption font-semibold text-sky-300">
                    本机
                  </span>
                )}
                <span className="min-w-0 truncate">
                  {subAgentMode === "agent" ? "子agent执行" : "子agent调研"} ·{" "}
                  {activeConversation?.title ?? "子agent对话"}
                </span>
              </div>
              <div className="mt-0.5 text-caption text-fg-disabled">
                {subAgentMode === "agent"
                  ? "由主 Agent 派发的读写执行，不支持输入"
                  : "由主 Agent 派发的只读调研，不支持输入"}
              </div>
            </div>
          </div>
        </div>
      ) : (
        <div ref={composerRef} className="relative flex-shrink-0 border-t border-edge-subtle p-3">
          {/* `/` 命令面板：锚定输入框上方，触摸点选执行；遮罩点击/返回键关闭。
              草稿文本只在这一小块被消费（菜单 query）——其余 composer 子树不进
              AgentDraft 作用域，每击键不再整段重渲染（发送键自订阅，见下）。 */}
          {commandMenuOpen && (
            <div
              className="fixed inset-0 z-40"
              onClick={() => setInputDraft("")}
              aria-hidden
            />
          )}
          <AgentDraft draftKey={draftKey}>
            {(menuQuery) => (
              <AgentCommandMenu
                open={commandMenuOpen}
                query={commandMenuOpen ? menuQuery.slice(1) : ""}
                currentMode={mode}
                onSelectMode={setMode}
                onPickSkill={handlePickSkill}
                selectedSkillIds={selectedSkillIds}
                onCompact={handleCompact}
                onFork={handleForkWhole}
                onClose={() => setInputDraft("")}
              />
            )}
          </AgentDraft>
          {/* 压缩中常驻的原因说明（与桌面同文案）：发送键这时是「取消压缩」，
              回车也发不出去，没有这一行用户只会觉得输入框坏了。 */}
          {isCompacting && (
            <div className="mb-2 flex items-center gap-2 rounded-lg border border-violet-800/50 bg-violet-950/50 px-2.5 py-1.5 text-meta text-violet-200">
              <span className="h-2 w-2 shrink-0 rounded-full bg-violet-400/90" />
              正在压缩上下文，完成后即可发送（可点右下角取消）
            </div>
          )}
          <AgentQueueTray conversationId={attachments.conversationId} mobile />
          <DraftSkillChips attachments={attachments} mobile />
          <DraftAttachments attachments={attachments} mobile />
          <div className="agent-input rounded-2xl border border-edge bg-surface focus-within:border-indigo-500">
            {/* 移动端不拦截回车：软键盘/IME 的「换行」键走 textarea 原生行为插入换行
                （含拼音组合中确认候选词的回车，不会误发）；发送只走右侧按钮——
                手机上没有 shift+Enter，若拦截回车则多行输入无法换行。桌面端语义不受影响。 */}
            <AgentTextarea
              draftKey={draftKey}
              ref={inputRef}
              rows={1}
              maxHeight={inputMaxHeight}
              onPaste={attachments.handlePaste}
              placeholder={
                !canInteract
                  ? activeSession
                    ? (linuxIssue ? '当前仅可查看对话' : '重新连接后可继续发送…')
                    : '请先打开会话…'
                  : !ids
                    ? "请从连接列表重新连接…"
                    : isRunning
                      ? "任务进行中，可先排队，完成后自动发送…"
                      : "描述您想要做的事情，输入 / 可查看命令…"
              }
              disabled={!canInteract || !ids}
              className="w-full min-h-[2.5rem] resize-none overflow-y-auto bg-transparent px-3.5 pt-3 pb-1 text-body text-fg placeholder:text-fg-tertiary outline-none focus:outline-none focus-visible:outline-none disabled:opacity-50"
            />
            <div className="flex items-center px-1.5 pb-1.5">
              {/* 附件按钮：图片/文本文件导入 */}
              <button
                type="button"
                onClick={() => void attachments.handleAttach()}
                disabled={!canInteract || !ids}
                className="flex h-11 w-11 flex-shrink-0 items-center justify-center -ml-0.5 text-fg-secondary active:text-fg active:bg-state-soft rounded-full pressable disabled:opacity-40"
                title="添加图片或文本文件"
                aria-label="添加图片或文本文件"
              >
                <Plus className="h-[18px] w-[18px]" />
              </button>
              <div className="relative flex-shrink-0">
                <button
                  type="button"
                  onClick={() => setModeOpen((v) => !v)}
                  className={`flex items-center gap-1 rounded-full px-2 py-1.5 text-meta font-medium active:bg-state-soft pressable ${modePulse ? "bg-indigo-500/15 text-indigo-400" : "text-fg-secondary"}`}
                  title={currentModeInfo.description}
                >
                  {currentModeInfo.label}
                  <ChevronDown className="h-3 w-3" />
                </button>
              {modeOpen && (
                <div
                  className="fixed inset-0 z-20"
                  onClick={() => setModeOpen(false)}
                  aria-hidden
                />
              )}
              {modePresence.mounted && (
                <div
                  onAnimationEnd={modePresence.onAnimationEnd}
                  className={`absolute bottom-full left-0 z-30 mb-2 w-56 rounded-xl border border-edge bg-surface-raised py-1 shadow-overlay ${
                    modePresence.phase === "exit"
                      ? "mobile-popover-exit"
                      : "mobile-popover-enter"
                  }`}
                >
                  {AGENT_MODES.map((m) => {
                    const active = m.value === mode;
                    return (
                      <button
                        key={m.value}
                        type="button"
                        onClick={() => {
                          setMode(m.value as AgentMode);
                          setModeOpen(false);
                        }}
                        className={`w-full px-3 py-2 text-left text-body ${
                          active
                            ? "bg-indigo-600/20 text-indigo-200"
                            : "text-fg active:bg-state-mid"
                        }`}
                      >
                        <div className="font-semibold">
                          {m.label}
                        </div>
                        <div className="mt-0.5 text-caption text-fg-secondary">
                          {m.description}
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
            {/* 模型设置：模型切换与思考强度合并为一个紧凑入口。 */}
            {(() => {
              const effModel = effectiveModel(registry, activeConversation?.modelId);
              const declaredEfforts = modelReasoningEfforts(effModel);
              const efforts = declaredEfforts.length > 0
                ? declaredEfforts
                : forceReasoningEffortPicker
                  ? DEBUG_REASONING_EFFORTS
                  : [];
              return (
                <ReasoningEffortPicker
                  key={`${activeConversationId}:${effModel?.id}`}
                  value={activeConversation?.reasoningEffort}
                  efforts={efforts}
                  modelName={modelLabel(effModel)}
                  registry={registry}
                  modelId={activeConversation?.modelId}
                  onModelChange={(modelId) => {
                    if (!activeConversationId) return;
                    void setConversationModel(activeConversationId, modelId);
                  }}
                  onChange={(effort) => {
                    if (!activeConversationId) return;
                    return setConversationEffort(activeConversationId, effort);
                  }}
                  disabled={!canInteract || !ids || !activeConversationId}
                  compact
                />
              );
            })()}
            <div className="flex-1 min-w-2" />
            {/* 上下文占用环：与桌面端同一个组件（未配置窗口时不画弧）。
                放在输入框行、发送键左侧 —— 手机顶栏已经很挤，且这里拇指够得着。
                点开是底部面板，明细与桌面弹层共用同一份字段表。 */}
            <button
              type="button"
              onClick={() => setUsageSheetOpen(true)}
              className="mr-0.5 flex h-9 w-9 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary pressable active:bg-state-soft"
              title={
                meter.percent != null
                  ? `上下文占用 ${formatPercent(meter.percent)}%`
                  : meter.windowTokens === 0
                    ? 'Token 用量（未配置上下文窗口）'
                    : 'Token 用量'
              }
              aria-label="Token 用量"
            >
              <ContextMeterRing percent={meter.percent} size={18} />
            </button>
            {/* 三态（与桌面同款）：任务运行中 = 停止（红）；正在压缩上下文 =
                取消压缩（紫，压缩不能暂停，这是它唯一的出路）；否则 = 发送。 */}
            <AgentDraft draftKey={draftKey}>
              {(sendDraft) => (
              <>
            <button
              type="button"
              onClick={() =>
                isRunning
                  ? handleStop()
                  : isCompacting
                    ? handleCancelCompaction()
                    : void handleSend()
              }
              disabled={!isRunning && !isCompacting && (sending || !!attachments.sendBlockedReason || !(!!ids && canSendAgentPrompt(
                activeSession, conversationBusy, sendDraft, attachments.items.length > 0 || attachments.skills.length > 0,
              )))}
              className={`mr-0.5 flex h-9 w-9 flex-shrink-0 items-center justify-center rounded-lg text-white pressable disabled:opacity-40 ${
                isRunning
                  ? "bg-red-600 active:bg-red-500"
                  : isCompacting
                    ? "bg-violet-600 active:bg-violet-500"
                    : "bg-indigo-600 active:bg-indigo-500"
              }`}
              title={isRunning ? (isStopping ? "正在停止，点击可重试" : "停止") : isCompacting ? "取消压缩" : "发送"}
              aria-label={isRunning ? (isStopping ? "正在停止，点击可重试" : "停止") : isCompacting ? "取消压缩" : "发送"}
            >
              {isRunning ? (
                isStopping ? (
                  <Loader2 className="h-4 w-4 animate-spin motion-reduce:animate-none" />
                ) : (
                  <Square className="h-4 w-4 fill-current" />
                )
              ) : isCompacting ? (
                <X className="h-4 w-4" />
              ) : (
                <ArrowUp className="h-[18px] w-[18px]" />
              )}
            </button>
            {/* 运行中且已输入：停止键留在原处，右侧主位给「加入队列」（与桌面同款；
                停止在左、队列在右，误点队列无害、误点停止会中断长任务）。 */}
            {isRunning && !sending && !attachments.sendBlockedReason && !!ids && canSendAgentPrompt(
              activeSession, isCompacting, sendDraft, attachments.items.length > 0 || attachments.skills.length > 0,
            ) && (
              <button
                type="button"
                onClick={() => void handleSend()}
                className="mr-0.5 flex h-9 w-9 flex-shrink-0 items-center justify-center rounded-lg bg-indigo-600 text-white pressable active:bg-indigo-500"
                title="加入队列（当前任务完成后自动发送）"
                aria-label="加入队列"
              >
                <ArrowUp className="h-[18px] w-[18px]" />
              </button>
            )}
              </>
              )}
            </AgentDraft>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
