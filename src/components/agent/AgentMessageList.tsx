import {
  Fragment, memo, useCallback, useContext, useEffect, useImperativeHandle, useMemo, useRef, useState,
  type ReactNode, type RefObject,
} from 'react';
import { Virtualizer, type VirtualizerHandle } from 'virtua';
import type { AgentMessage } from '@/lib/types';
import { PluginSlot } from '@/components/plugins/PluginSlot';
import { PluginUiRuntime } from '@/components/plugins/pluginUiRuntime';
import { MessagePluginContext, useMessagePluginHost } from '@/hooks/messagePluginState';
import {
  clearUserGesture, isGestureActive, isNearBottom, isUpwardScroll, markUserGesture,
} from '@/lib/agentScroll';
import { isTurnStart, segmentTurns } from '@/lib/agentTurnFold';
import { isAgentCaptureScroll, type CaptureAnchor } from '@/lib/agentScrollCapture';
import { messageMatchesId } from '@/lib/messageId';
import { isTaskBusy } from '@/lib/agentStatus';
import { retainRecent } from '@/lib/retainedViews';
import { turnFooters, type TurnFooter } from '@/lib/turnTranscript';
import { getErrorMessage } from '@/lib/errors';
import { useConversationStore } from '@/stores/conversationStore';
import { useConversationHistoryStore } from '@/stores/conversationHistoryManager';
import { useSettingsStore } from '@/stores/settingsStore';
import { useTaskStore } from '@/stores/taskStore';
import { useTurnFoldStore } from '@/stores/turnFoldStore';
import { useMemoryStore } from '@/stores/memoryStore';
import { placeReflectionNotes, type ReflectionNote } from '@/lib/memory';
import ReflectionNotes from './ReflectionNotes';
import { useIsomorphicLayoutEffect } from '@/hooks/useStickyFollow';
import { useAgentScrollIntent } from '@/hooks/useAgentScrollIntent';
import AgentMessageItem from './AgentMessage';
import ToolCallCard from './ToolCallCard';
import SubagentThreadCard, { SubagentContinuationRow } from './SubagentThreadCard';
import { deriveSubagentMessages } from '@/lib/subagentThread';
import TurnActions from './TurnActions';
import { getToolView, isRetainedToolView } from './toolViews';
import ExplorationGroup from './ExplorationGroup';
import { TurnFoldControl } from './TurnFoldGroup';
import { buildMessageRows, isRowPrepend, type MessageRow } from './agentMessageRows';
import { MarkdownVisibility } from './markdownVisibility';
import { useToolFoldTransition } from './useToolFoldTransition';
import ToolFoldRow from './ToolFoldRow';
import { ToolGroupReveal } from './toolGroupReveal';
import { virtualMessageSlots, type MessageSlot } from './virtualMessageSlots';
import { useFoldScrollAnchor } from '@/hooks/useFoldScrollAnchor';
import { useMessageJump } from './useMessageJump';
import {
  MessageViewCacheContext, MessageViewIdContext, type MessageViewCache, useMessageViewState,
} from '@/hooks/messageViewState';

export interface AgentMessageListHandle {
  scrollToBottom: (behavior?: ScrollBehavior) => void;
  followBottom: () => void;
  /**
   * 滚到某条消息并闪一下：id 按 `id`/`dbId` 任一匹配。会展开目标所在的折叠回合、扩大窗口。
   * 找不到消息返回 false。
   */
  jumpToMessage: (id: string) => boolean;
}
interface Props {
  messages: AgentMessage[];
  rollbackDisabled?: boolean;
  onRollback?: (message: AgentMessage) => void;
  onCopy?: (message: AgentMessage) => void;
  /**
   * 复制任意文本（任务收尾条的「复制最后一条回复 / 整个任务」用）。失败请抛出。
   * 不传 = 不显示任务收尾条（没有剪贴板能力的只读场景）。
   */
  onCopyText?: (text: string) => void | Promise<void>;
  /**
   * 从某个任务收尾处分叉出新会话（参数是该任务最后一条回复的消息 id）。失败请抛出。
   * 不传 = 收尾条不显示分叉按钮（只读历史浏览等没有会话可切的场景）。
   */
  onFork?: (messageId: string) => void | Promise<void>;
  messagesEndRef?: RefObject<HTMLDivElement>;
  highlightMessageId?: string | null;
  matchedMessageIds?: string[];
  searchKeyword?: string;
  alwaysShowActions?: boolean;
  conversationId?: string;
  foldTurns?: boolean;
  /** Standalone lists own following; live AgentTranscript explicitly opts out. */
  enableStickyFollow?: boolean;
  /** 系统长截图期间保留起点行，便于在行高修正后还原原来的阅读位置。 */
  capture?: (CaptureAnchor & { tailActive: boolean }) | null;
  onManualLayout?: () => void;
  listRef?: RefObject<AgentMessageListHandle | null>;
  /**
   * 逛过的专属 view（交互可视化 iframe）最多同时保持挂载几个，超出的按最久没看的卸载。
   * 不传 = 不限（桌面）。手机内存吃紧，由调用方传 `MOBILE_MAX_RETAINED_VIEWS`。
   */
  maxRetainedViews?: number;
}
const PAGE_SIZE = 50;
const TOP_MARGIN = 160;
const EMPTY_EXPANDED: Record<string, boolean> = {};
const NO_FOOTERS: ReadonlyMap<string, TurnFooter> = new Map();
const NO_NOTES: readonly ReflectionNote[] = [];

/** 一行代表哪些消息（复盘提示行据此找挂靠位置）。 */
function rowMessageIds(row: MessageRow): string[] {
  if (row.kind === 'message') return [row.message.id];
  if (row.kind === 'group') return row.messages.map((m) => m.id);
  return row.open ? [] : row.segment.foldMembers.map((m) => m.id);
}

export function alignedWindowStart(messages: readonly AgentMessage[], count: number): number {
  const start = Math.max(0, messages.length - count);
  if (!start || isTurnStart(messages[start])) return start;
  let i = start - 1;
  while (i >= 0 && !isTurnStart(messages[i])) i--;
  return i >= 0 ? i : start;
}

function MessageBody({ message, grouped, ...props }: {
  message: AgentMessage; grouped?: boolean;
} & Pick<Props, 'onRollback' | 'onCopy' | 'rollbackDisabled' | 'alwaysShowActions' | 'searchKeyword'>) {
  const [expanded, setExpanded] = useMessageViewState('tool-width-expanded', false);
  const onExpand = useCallback((_id: string, open: boolean) => setExpanded(open), [setExpanded]);
  if (message.subagentContinuation) return <SubagentContinuationRow message={message} thread={message.subagentContinuation} grouped={grouped} />;
  if (message.subagentThread) return <SubagentThreadCard message={message} thread={message.subagentThread} grouped={grouped} />;
  const ToolView = message.toolResult && getToolView(message.toolResult.toolName);
  if (ToolView) return <ToolView message={message} grouped={grouped} />;
  if (message.toolResult || (message.role === 'assistant' && message.toolCall)) {
    return <div className={`flex min-w-0 justify-start ${grouped ? 'pl-3' : ''}`}>
      <div className={`min-w-0 ${expanded ? 'w-full' : 'max-w-[85%]'}`}>
        <ToolCallCard message={message} autoExpand={!!props.searchKeyword}
          searchKeyword={props.searchKeyword} onExpandChange={onExpand} />
      </div>
    </div>;
  }
  return <AgentMessageItem message={message} grouped={grouped} {...props} />;
}
const MemoMessageBody = memo(MessageBody);

// 统一放在结果行之后，专有视图（记忆、提问、子任务等）也能追加入口。
// 不把插件按钮放进卡片的折叠按钮，收起卡片仍能使用。
const ToolAfter = memo(function ToolAfter({ tool, grouped }: { tool: string; grouped?: boolean }) {
  return (
    <PluginSlot
      name="agent.tool.after"
      slotKey={tool}
      context={{ tool }}
      className={`flex min-w-0 max-w-full flex-wrap items-center gap-1.5 py-1 ${grouped ? 'pl-3' : ''}`}
    />
  );
});

// Register only committed views, outside ref/layout updates that can recurse during measurement.
function DedicatedViewRetention({
  rowKey, onVisit,
}: {
  rowKey: string;
  onVisit: (rowKey: string) => void;
}) {
  useEffect(() => {
    onVisit(rowKey);
  }, [onVisit, rowKey]);
  return null;
}

function MessageList({
  messages: sourceMessages, conversationId = '', rollbackDisabled = false, onRollback, onCopy, onCopyText, onFork, messagesEndRef,
  highlightMessageId = null, matchedMessageIds, searchKeyword, alwaysShowActions = false,
  foldTurns: foldTurnsProp, enableStickyFollow = true, listRef, onManualLayout, maxRetainedViews, capture,
}: Props) {
  const visible = useContext(MarkdownVisibility);
  const tailActive = useTaskStore((s) => capture?.tailActive ?? Object.values(s.tasks).some(
    (t) => t.conversationId === conversationId && !!t.sessionId && isTaskBusy(t.status),
  ));
  // 首次派发处汇总时间线，每次续派保留自己的行和消息 id。
  const { messages } = useMemo(() => deriveSubagentMessages(sourceMessages, { tailActive }), [sourceMessages, tailActive]);
  const viewCache = useRef<MessageViewCache>(new Map());
  const { registry } = useContext(PluginUiRuntime);
  const { views: pluginViews, running: pluginRuns } = useMessagePluginHost(viewCache.current);
  useIsomorphicLayoutEffect(() => pluginViews.prune(registry.byToken), [pluginViews, registry]);
  const [visibleCount, setVisibleCount] = useState(() => {
    const target = highlightMessageId ? messages.findIndex((m) => m.id === highlightMessageId) : -1;
    return target < 0 ? PAGE_SIZE : Math.min(messages.length, messages.length - target + PAGE_SIZE);
  });
  const previousMessages = useRef(messages);
  useEffect(() => {
    if (!highlightMessageId) return;
    const index = messages.findIndex((m) => m.id === highlightMessageId);
    if (index >= 0) setVisibleCount((n) => Math.max(n, Math.min(messages.length, messages.length - index + PAGE_SIZE)));
  }, [highlightMessageId, messages]);
  // 新消息到达，到下方 effect 扩大分页窗口之间的这一帧也不能卸载正在运行的插件。
  const firstRunning = pluginRuns.size ? messages.findIndex((m) => pluginRuns.has(m.id)) : -1;
  const start = alignedWindowStart(messages, Math.max(
    PAGE_SIZE, visibleCount, firstRunning < 0 ? 0 : messages.length - firstRunning,
  ));
  const previousStart = useRef(start);
  useEffect(() => {
    const added = messages.length - previousMessages.current.length;
    const shown = previousMessages.current.length - previousStart.current;
    previousMessages.current = messages;
    previousStart.current = start;
    if (added > 0) setVisibleCount((n) => Math.max(n, shown) + added);
  }, [messages, start]);
  const sliced = useMemo(() => start ? messages.slice(start) : messages, [messages, start]);
  const settingsFold = useSettingsStore((s) => s.settings.foldCompletedTurns ?? true);
  const readOnlySelected = useConversationHistoryStore((s) => s.selectedConvId === conversationId && s.messages === sourceMessages);
  const readOnlyEarlier = useConversationHistoryStore((s) => readOnlySelected && s.hasEarlierMessages);
  const readOnlyLater = useConversationHistoryStore((s) => readOnlySelected && s.hasLaterMessages);
  const readOnlyLoading = useConversationHistoryStore((s) => readOnlySelected && !!s.pagingDirection);
  const loadReadOnlyEarlier = useConversationHistoryStore((s) => s.loadEarlier);
  const loadReadOnlyLater = useConversationHistoryStore((s) => s.loadLater);
  const hideThinkingDisplay = useSettingsStore((s) => s.settings.hideThinkingDisplay ?? false);
  const expandedTurns = useTurnFoldStore((s) => s.expanded[conversationId] ?? EMPTY_EXPANDED);
  // 已结束的任务在「模型说的最后一段话」下面挂收尾条（复制 + 用时）。只依赖消息与
  // 运行态，不依赖折叠状态：折叠/展开过程不改变哪条消息是最后一段话。
  const canCopyText = !!onCopyText;
  const footers = useMemo(
    () => (canCopyText ? turnFooters(sliced, { tailActive }) : NO_FOOTERS),
    [canCopyText, sliced, tailActive],
  );
  const [expandedGroups, setExpandedGroups] = useState<Set<string>>(() => new Set());
  const mountedRows = useRef(new Set<string>());
  const onRowMountChange = useCallback((key: string, mounted: boolean) => {
    if (mounted) mountedRows.current.add(key); else mountedRows.current.delete(key);
  }, []);
  const matched = useMemo(() => new Set([
    ...(matchedMessageIds ?? []), ...(highlightMessageId ? [highlightMessageId] : []),
  ]), [matchedMessageIds, highlightMessageId]);
  const model = useMemo(() => buildMessageRows(sliced, {
    foldTurns: foldTurnsProp ?? settingsFold, tailActive, expandedTurns, expandedGroups, matchedIds: matched, hideThinkingDisplay,
  }), [sliced, foldTurnsProp, settingsFold, tailActive, expandedTurns, expandedGroups, matched, hideThinkingDisplay]);
  const { rows, exiting, entering, entryGroups, exitGroups, onExitComplete, onEnterComplete } = useToolFoldTransition(model.rows, mountedRows.current);
  const reveal = useMemo(() => new ToolGroupReveal(), []);
  useEffect(() => () => reveal.dispose(), [reveal]);
  const slots = useMemo(() => virtualMessageSlots(sliced, rows, { hideThinkingDisplay }), [sliced, rows, hideThinkingDisplay]);
  // 后台复盘的提示行：挂在被复盘那段最后一条消息（或折叠了它的那一行）后面。
  const reflectionNotes = useMemoryStore((s) => (conversationId ? s.notes[conversationId] : undefined) ?? NO_NOTES);
  useEffect(() => {
    if (conversationId) void useMemoryStore.getState().loadNotes(conversationId);
  }, [conversationId]);
  const notesByRow = useMemo(() => placeReflectionNotes(
    sliced,
    rows.map((row) => ({ key: row.key, messageIds: rowMessageIds(row) })),
    reflectionNotes,
  ), [sliced, rows, reflectionNotes]);
  // Search expansions survive clearing the query, like the existing turn controls.
  useEffect(() => {
    if (!readOnlySelected) model.forcedTurns.forEach((key) => useTurnFoldStore.getState().expandTurn(conversationId, key));
    if (model.forcedGroups.some((key) => !expandedGroups.has(key))) {
      setExpandedGroups((old) => new Set([...old, ...model.forcedGroups]));
    }
  }, [model, conversationId, expandedGroups, readOnlySelected]);

  const root = useRef<HTMLDivElement>(null);
  const listStart = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLElement | null>(null);
  const { capture: captureFoldAnchor, cancel: cancelFoldAnchor, anchorKey: foldAnchorKey } = useFoldScrollAnchor(root, scrollRef, rows, visible);
  const intent = useAgentScrollIntent(scrollRef, visible);
  const lastScroll = useRef({ top: 0, height: 0 });
  const virtualizer = useRef<VirtualizerHandle>(null);
  const virtual = typeof ResizeObserver !== 'undefined';
  const [margin, setMargin] = useState(0);
  const pinned = useRef(!highlightMessageId);
  const [retained, setRetained] = useState<ReadonlySet<string>>(() => new Set());
  const retainDedicatedView = useCallback((rowKey: string) => {
    setRetained((old) => retainRecent(old, rowKey, maxRetainedViews));
  }, [maxRetainedViews]);
  const [held, setHeld] = useState<Set<string>>(() => new Set());
  const previousRows = useRef(slots);
  const slotsRef = useRef(slots);
  slotsRef.current = slots;
  const shift = isRowPrepend(previousRows.current, slots);
  useIsomorphicLayoutEffect(() => { previousRows.current = slots; }, [slots]);
  const snapshot = useRef<{ top: number; height: number } | null>(null);
  const hasArchive = useConversationStore((s) =>
    s.messages[conversationId] === sourceMessages && (s.hasEarlierMessages[conversationId] ?? false),
  );
  const { start: startJump, locatingMatch } = useMessageJump({ root, scrollRef, virtualizer, slots });
  const canLoad = start > 0 || hasArchive || readOnlyEarlier;
  const loading = useRef(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const loadErrorRef = useRef<string | null>(null);
  const loadEarlier = useCallback(async () => {
    if (!visible || locatingMatch || !canLoad || loading.current || loadErrorRef.current ||
      scrollRef.current?.hasAttribute('data-agent-capture')) return;
    if (start > 0) {
      const node = scrollRef.current;
      if (!virtual && node) snapshot.current = { top: node.scrollTop, height: node.scrollHeight };
      setVisibleCount((n) => n + PAGE_SIZE);
      return;
    }
    if (readOnlySelected) {
      if (readOnlyLoading || !readOnlyEarlier) return;
      const node = scrollRef.current;
      if (node) snapshot.current = { top: node.scrollTop, height: node.scrollHeight };
      loading.current = true;
      void loadReadOnlyEarlier().finally(() => { loading.current = false; });
      return;
    }
    loading.current = true;
    const before = useConversationStore.getState().messages[conversationId];
    try {
      await useConversationStore.getState().loadEarlierHistory(conversationId);
      const after = useConversationStore.getState();
      if (after.messages[conversationId] === before && after.hasEarlierMessages[conversationId]) {
        loadErrorRef.current = '历史消息暂未加载，请重试';
        setLoadError(loadErrorRef.current);
      }
    } catch (error) {
      loadErrorRef.current = getErrorMessage(error);
      setLoadError(loadErrorRef.current);
    } finally { loading.current = false; }
  }, [
    visible, locatingMatch, canLoad, start, virtual, conversationId, readOnlySelected, readOnlyLoading,
    readOnlyEarlier, loadReadOnlyEarlier,
  ]);
  const latestLoad = useRef(loadEarlier);
  latestLoad.current = loadEarlier;

  const followBottom = useCallback(() => {
    // Continuous follow is a single write, not a persistent imperative scroll target.
    // Otherwise subsequent measurements can undo a user's wheel/touch scroll.
    cancelFoldAnchor();
    // 用户手势进行中（滚轮 / 惯性）让路：脚本写 scrollTop 会掐死浏览器正在跑的滚动
    // 动画，不让路就是「我往上滑、它往回拽」。也不替用户认领贴底状态。
    if (isGestureActive(intent)) return;
    pinned.current = true;
    if (scrollRef.current) scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
  }, [intent, cancelFoldAnchor]);
  const [bottomRequest, setBottomRequest] = useState<{ behavior: ScrollBehavior }>();
  const scrollToBottom = useCallback((behavior: ScrollBehavior = 'auto') => {
    cancelFoldAnchor();
    pinned.current = true;
    clearUserGesture(intent);
    setBottomRequest({ behavior });
  }, [intent, cancelFoldAnchor]);
  // 同一轮先聚焦、再跳到末尾时，先让虚拟列表收到本次焦点对应的 keepMounted。
  // 直接在事件里滚动会先卸载这一行，焦点掉回 body 后再挂回来也无法复原。
  useIsomorphicLayoutEffect(() => {
    if (!bottomRequest) return;
    const count = slotsRef.current.length;
    if (virtualizer.current && count) {
      // Jump over large histories; don't mount every intermediate row for an animation.
      const nearby = virtualizer.current.scrollSize - virtualizer.current.scrollOffset
        < virtualizer.current.viewportSize * 2;
      const reduceMotion = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
      virtualizer.current.scrollToIndex(count - 1, {
        align: 'end', smooth: bottomRequest.behavior === 'smooth' && nearby && !reduceMotion,
      });
    } else if (scrollRef.current) scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
  }, [bottomRequest]);
  const jumpToMessage = useCallback((id: string) => {
    const index = messages.findIndex((m) => messageMatchesId(m, id));
    if (index < 0) return false;
    const target = messages[index];
    // 目标在窗口之外 / 折叠的已完成回合里：先让它进入渲染，执行器再等它出现
    if (index < start) setVisibleCount(messages.length - index);
    for (const segment of segmentTurns(messages, { tailActive })) {
      if (segment.foldMembers.includes(target)) {
        useTurnFoldStore.getState().expandTurn(conversationId, segment.key);
      }
    }
    cancelFoldAnchor();
    pinned.current = false;
    clearUserGesture(intent);
    onManualLayout?.();
    startJump(target.id);
    return true;
  }, [messages, start, tailActive, conversationId, cancelFoldAnchor, intent, onManualLayout, startJump]);
  useImperativeHandle(listRef, () => ({ scrollToBottom, followBottom, jumpToMessage }), [scrollToBottom, followBottom, jumpToMessage]);

  useIsomorphicLayoutEffect(() => {
    const node = root.current?.closest<HTMLElement>('.overflow-y-auto') ?? root.current?.parentElement;
    if (!node) return;
    scrollRef.current = node;
    const oldAnchor = node.style.overflowAnchor;
    if (virtual) node.style.overflowAnchor = 'none';
    const measure = () => {
      if (listStart.current && node.clientHeight > 0) {
        // 手机详情入场会缩放整页。屏幕坐标已经缩放，直接加未缩放的 scrollTop
        // 会把几千像素的偏移误算成列表上边距，导致命中行被虚拟列表卸载。
        const start = listStart.current;
        setMargin(start.offsetParent === node ? start.offsetTop :
          start.getBoundingClientRect().top - node.getBoundingClientRect().top + node.scrollTop - node.clientTop);
      }
    };
    measure();
    const observer = virtual ? new ResizeObserver(measure) : null;
    observer?.observe(node);
    // 插件可在消息前放表单。输入或展开结果只改变内容高度，不一定改变滚动容器大小。
    const layout = root.current?.closest<HTMLElement>('[data-plugin-layout="agent.timeline"]');
    if (layout) observer?.observe(layout);
    const onScroll = () => {
      if (!visible || isAgentCaptureScroll(node)) return;
      const movedUp = isUpwardScroll(node.scrollTop, node.scrollHeight, lastScroll.current);
      lastScroll.current = { top: node.scrollTop, height: node.scrollHeight };
      // 用户没动过滚动：这次 scroll 是我们自己的贴底 / 虚拟列表的尺寸修正，别改跟随状态。
      if (intent.current) {
        if (movedUp) markUserGesture(intent);
        pinned.current = !movedUp && isNearBottom(node.scrollTop, node.clientHeight, node.scrollHeight);
        // 用户自己滑回底部：接管结束，之后虚拟列表的尺寸修正不再被当成「用户上滑」。
        if (pinned.current) clearUserGesture(intent);
      }
      if (node.scrollTop <= TOP_MARGIN && !loadError) void latestLoad.current();
    };
    node.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      node.style.overflowAnchor = oldAnchor;
      observer?.disconnect();
      node.removeEventListener('scroll', onScroll);
    };
  }, [virtual, visible, canLoad, loadError, intent, registry]);

  useIsomorphicLayoutEffect(() => {
    if (snapshot.current && scrollRef.current) {
      const node = scrollRef.current;
      node.scrollTop = snapshot.current.top + node.scrollHeight - snapshot.current.height;
      snapshot.current = null;
    }
  }, [rows]);
  const initialized = useRef(false);
  useIsomorphicLayoutEffect(() => {
    if (!visible || !rows.length || highlightMessageId) return;
    if (!initialized.current || (enableStickyFollow && pinned.current)) followBottom();
    initialized.current = true;
  }, [visible, rows, highlightMessageId, enableStickyFollow, followBottom]);
  useEffect(() => {
    if (!enableStickyFollow || !visible || !virtual || !root.current) return;
    let frame: number | null = null;
    const observer = new ResizeObserver(() => {
      if (frame !== null) return;
      frame = requestAnimationFrame(() => {
        frame = null;
        if (pinned.current && !highlightMessageId) followBottom();
      });
    });
    observer.observe(root.current);
    return () => {
      observer.disconnect();
      if (frame !== null) cancelAnimationFrame(frame);
    };
  }, [enableStickyFollow, visible, virtual, highlightMessageId, followBottom]);
  // Continue loading short/folded pages while the actual top remains in view.
  useEffect(() => {
    if (!visible || locatingMatch || !canLoad || loadError) return;
    const node = scrollRef.current;
    if (!node) return;
    let frame = requestAnimationFrame(() => {
      frame = 0;
      const header = root.current?.firstElementChild;
      if (header && header.getBoundingClientRect().bottom >= node.getBoundingClientRect().top - TOP_MARGIN
        && (!virtual || node.scrollTop <= TOP_MARGIN)) void latestLoad.current();
    });
    const observer = typeof IntersectionObserver === 'undefined' ? null : new IntersectionObserver(
      (entries) => { if (entries[0]?.isIntersecting) void latestLoad.current(); },
      { root: node, rootMargin: `${TOP_MARGIN}px 0px 0px 0px` },
    );
    if (root.current?.firstElementChild) observer?.observe(root.current.firstElementChild);
    return () => { if (frame) cancelAnimationFrame(frame); observer?.disconnect(); };
  }, [rows, visible, locatingMatch, canLoad, virtual, loadError]);

  // A focused control/selection and already-mounted dedicated views must not be destroyed by scrolling.
  useEffect(() => {
    const updateHeld = () => {
      const next = new Set<string>();
      const add = (node: Node | null) => {
        const element = node instanceof Element ? node : node?.parentElement;
        const row = element?.closest<HTMLElement>('[data-virtual-row-key]');
        if (row && root.current?.contains(row)) next.add(row.dataset.virtualRowKey!);
      };
      add(document.activeElement);
      const selection = document.getSelection();
      if (selection && !selection.isCollapsed) {
        root.current?.querySelectorAll<HTMLElement>('[data-virtual-row-key]').forEach((row) => {
          if (selection.containsNode(row, true)) next.add(row.dataset.virtualRowKey!);
        });
      }
      setHeld((old) => old.size === next.size && [...next].every((id) => old.has(id)) ? old : next);
    };
    document.addEventListener('selectionchange', updateHeld);
    document.addEventListener('focusin', updateHeld);
    return () => {
      document.removeEventListener('selectionchange', updateHeld);
      document.removeEventListener('focusin', updateHeld);
    };
  }, []);
  useEffect(() => {
    // A temporarily unloaded snapshot is not evidence of a rollback/deletion.
    if (!messages.length) return;
    const ids = new Set(messages.map((m) => m.id));
    const cache = viewCache.current;
    const size = cache.size;
    for (const id of cache.keys()) if (!ids.has(id)) cache.delete(id);
    if (size !== cache.size) pluginViews.prune(registry.byToken);
    const keys = new Set(rows.map((r) => r.key));
    setRetained((old) => [...old].every((key) => keys.has(key)) ? old
      : new Set([...old].filter((key) => keys.has(key))));
  }, [messages, rows, pluginViews, registry]);
  // New/just-hidden zero slots must be measured once. Otherwise the virtualizer
  // assigns its default estimate to an offscreen empty slot and invents scroll space.
  const [, measuredEmptySlots] = useState(0);
  const pendingHidden = virtual ? slots.flatMap(({ row }, index) =>
    !row && virtualizer.current?.getItemSize(index) !== 0 ? [index] : []) : [];
  useEffect(() => {
    if (!visible || !pendingHidden.length) return;
    const frame = requestAnimationFrame(() => measuredEmptySlots((n) => n + 1));
    return () => cancelAnimationFrame(frame);
  });
  // While minimized/occluded the browser pauses ResizeObserver delivery, but streaming
  // keeps collapsing rows; the owed size correction can be lost on restore, leaving
  // phantom heights on the book (a blank band) and invisible rows. On becoming visible,
  // audit every mounted slot: book size vs actual DOM — remount only the mismatched
  // ones (fresh initial measurement), leaving healthy views like retained iframes alone.
  // 每个槽位独立记重挂次数。修复别处的行高时，不能让上次修过且正在运行插件的行重新挂载。
  const [repair, setRepair] = useState<ReadonlyMap<string, number>>(() => new Map());
  useEffect(() => {
    if (!virtual) return;
    let frame = 0;
    const audit = () => {
      if (!visible || document.visibilityState !== 'visible') return;
      const container = virtualizer.current;
      const listNode = listStart.current?.firstElementChild;
      if (!container || !listNode || !root.current) return;
      const keys: string[] = [];
      slotsRef.current.forEach((slot, index) => {
        if (slot.rows?.some((row) => row.kind === 'message' && pluginRuns.has(row.message.id))) return;
        const inner = root.current?.querySelector<HTMLElement>(`[data-virtual-row-key="${CSS.escape(slot.key)}"]`);
        if (!inner?.isConnected) return;
        let wrapper: HTMLElement = inner;
        while (wrapper.parentElement && wrapper.parentElement !== listNode) wrapper = wrapper.parentElement;
        // 带 iframe 的保留视图（render_html 等）重挂 = 整页重新加载，恢复时表现为长时间黑屏；
        // 它们不重挂，交给 virtua 的 ResizeObserver 自行重量。
        if (wrapper.querySelector('iframe')) return;
        const cached = container.getItemSize(index);
        if (!Number.isFinite(cached)) return;
        if (Math.abs(cached - wrapper.getBoundingClientRect().height) > 1) keys.push(slot.key);
      });
      if (keys.length) setRepair((old) => {
        const next = new Map(old);
        for (const key of keys) next.set(key, (next.get(key) ?? 0) + 1);
        return next;
      });
    };
    // 窗口刚恢复的瞬间布局还没稳定（容器可能是 0 尺寸、行高是过渡值），此时比对会把几乎所有行
    // 判成「账实不符」而整批重挂（子对话里一大堆工具卡/iframe → 黑屏）。
    // 等到容器有真实尺寸，且 ResizeObserver 已经有一帧机会把健康行的账面追平，再审计。
    const onVisibility = () => {
      cancelAnimationFrame(frame);
      if (!visible || document.visibilityState !== 'visible') return;
      let waited = 0;
      const step = () => {
        const scroll = scrollRef.current;
        const sized = !scroll || (scroll.clientHeight > 0 && scroll.clientWidth > 0);
        if (!sized && ++waited < 30) { frame = requestAnimationFrame(step); return; }
        if (waited >= 30) return;
        audit();
      };
      // 双 rAF：第一帧让 RO 派发，第二帧账面已追平再审计。
      frame = requestAnimationFrame(() => { frame = requestAnimationFrame(step); });
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => { cancelAnimationFrame(frame); document.removeEventListener('visibilitychange', onVisibility); };
  }, [virtual, visible, pluginRuns]);
  // ssrCount 让首帧在测量前就有内容，但 virtua 的 store 会一直停在「SSR 窗口」
  // （只渲染前 ssrCount 个槽位），直到第一次有效滚动才退出。内容不足一屏的会话滚不动，
  // 第 12 个槽位之后的行（新会话第一轮的后续工具卡、回复）就只剩 active 时露一下面。
  // 装得下就说明所有槽位本来都在视口里：全部保持挂载，正是正常虚拟化应有的结果；
  // 一旦超出视口，跟随到底会产生真实滚动，virtua 自然退出 SSR 窗口。
  const handleNow = virtualizer.current;
  const fitsViewport = virtual && !!handleNow && handleNow.viewportSize > 0
    && handleNow.scrollSize <= handleNow.viewportSize;
  const keepMounted = [...pendingHidden, ...(fitsViewport ? slots.map((_, index) => index) : []), ...slots.flatMap((slot, index) => {
    if (!slot.rows) return [];
    return slot.rows.some((row) => {
    const active = row.kind === 'message' && (
      row.message.isExecuting || row.message.isThinking || row.message.isLoading || row.message.isRetrying
      || row.message.compaction?.status === 'running' || pluginRuns.has(row.message.id)
    );
    return held.has(row.key) || retained.has(row.key) || active || exiting.has(row.key) || entering.has(row.key)
      || foldAnchorKey === row.key || capture?.row === row.key;
    }) ? [index] : [];
  })];
  const lastHighlight = useRef<string | null>(null);
  const [flash, setFlash] = useState<string | null>(null);
  useIsomorphicLayoutEffect(() => {
    if (!highlightMessageId) { lastHighlight.current = null; return; }
    if (lastHighlight.current === highlightMessageId) return;
    const index = slots.findIndex((slot) => slot.rows?.some((row) => row.kind === 'message' && row.message.id === highlightMessageId));
    if (index < 0) return;
    lastHighlight.current = highlightMessageId;
    cancelFoldAnchor();
    pinned.current = false;
    clearUserGesture(intent);
    startJump(highlightMessageId, 'match');
    setFlash(highlightMessageId);
  }, [highlightMessageId, slots, cancelFoldAnchor, startJump, intent]);
  useEffect(() => {
    if (!flash) return;
    const timer = setTimeout(() => setFlash(null), 2000);
    return () => clearTimeout(timer);
  }, [flash]);

  const renderRow = (row: MessageRow): ReactNode => {
    const notes = notesByRow.get(row.key);
    const notesView = notes && <ReflectionNotes notes={notes} mobile={alwaysShowActions} />;
    if (row.kind === 'turn') return <>
      <TurnFoldControl segment={row.segment} open={row.open}
        onToggle={() => useTurnFoldStore.getState().toggleTurn(conversationId, row.segment.key)} />
      {notesView}
    </>;
    if (row.kind === 'group') return <>
      <ExplorationGroup kind={row.group} messages={row.messages}
        headerOnly expanded={row.open} onToggle={() => setExpandedGroups((old) => {
          const next = new Set(old);
          if (next.has(row.key)) next.delete(row.key); else next.add(row.key);
          return next;
        })} />
      {notesView}
    </>;
    const message = row.message;
    const footer = onCopyText ? footers.get(message.id) : undefined;
    return <MessageViewIdContext.Provider value={message.id}>
      <div data-message-id={message.id}
        className={`relative min-w-0 rounded-lg ${footer ? 'group/turn' : ''} ${matched.has(message.id) ? 'border-l-2 border-indigo-400 pl-2' : ''}
          ${flash === message.id ? 'bg-indigo-500/20 ring-1 ring-indigo-400/30' : ''}`}>
        <MemoMessageBody message={message} grouped={row.grouped} rollbackDisabled={rollbackDisabled}
          onRollback={onRollback} onCopy={onCopy} searchKeyword={matched.has(message.id) ? searchKeyword : undefined} alwaysShowActions={alwaysShowActions} />
        {message.toolResult && !message.isExecuting && message.modelApproval?.status !== 'checking' && (
          <ToolAfter tool={message.toolResult.toolName} grouped={row.grouped} />
        )}
        {footer && onCopyText && <TurnActions footer={footer} onCopyText={onCopyText} onFork={onFork} mobile={alwaysShowActions} />}
        {notesView}
      </div>
    </MessageViewIdContext.Provider>;
  };
  const rowElement = (row: MessageRow) => {
    const dedicated = row.kind === 'message'
      && !!row.message.toolResult
      && isRetainedToolView(row.message.toolResult.toolName);
    return <ToolFoldRow key={row.key} rowKey={row.key} exiting={exiting.has(row.key)}
      entering={entering.has(row.key)} onExitComplete={onExitComplete} onEnterComplete={onEnterComplete}
      reveal={reveal} revealGroup={exiting.has(row.key) ? exitGroups.get(row.key) : entryGroups.get(row.key)} compact={row.kind === 'group' || (row.kind === 'message' && (row.message.role === 'tool' || !!row.grouped))}
      onMountChange={onRowMountChange}>
      {dedicated && <DedicatedViewRetention rowKey={row.key} onVisit={retainDedicatedView} />}
      {renderRow(row)}
    </ToolFoldRow>;
  };
  const slotElement = ({ key, rows: members }: MessageSlot) => <Fragment key={repair.has(key) ? `${key}#${repair.get(key)}` : key}>
    {members?.length ? (members[0].kind === 'message' ? rowElement(members[0])
      : <div data-virtual-row-collection className="min-w-0 flow-root">{members.map(rowElement)}</div>)
      : <div data-virtual-row-key={key} data-virtual-row-hidden="true" aria-hidden="true" style={{ height: 0, overflow: 'hidden' }} />}
  </Fragment>;

  return <MessageViewCacheContext.Provider value={viewCache.current}>
    <div ref={root} className="min-w-0 w-full" data-agent-message-list data-virtualized={virtual}
      onClickCapture={(event) => {
        const button = (event.target as Element).closest('button[aria-expanded]');
        if (!button) return;
        pinned.current = false;
        clearUserGesture(intent);
        onManualLayout?.();
        captureFoldAnchor(button);
      }}>
      {canLoad && <div className="flex items-center justify-center py-2 text-meta text-fg-tertiary">
        {loadError ? <button type="button" onClick={() => {
          loadErrorRef.current = null;
          setLoadError(null);
          void loadEarlier();
        }}>
          {loadError} · 重试
        </button> : readOnlyLoading ? '正在加载…' : '加载更早消息...'}
      </div>}
      <div ref={listStart}>
        <MessagePluginContext.Provider value={pluginViews}>
          {virtual ? <Virtualizer ref={virtualizer} scrollRef={scrollRef} startMargin={margin}
            data={slots} shift={shift} bufferSize={600} ssrCount={12} keepMounted={keepMounted}>
            {slotElement}
          </Virtualizer> : rows.map(rowElement)}
        </MessagePluginContext.Provider>
      </div>
      {messagesEndRef && <div ref={messagesEndRef} />}
      {readOnlyLater && <div className="flex items-center justify-center py-2 text-meta text-fg-tertiary">
        <button type="button" className="hover:text-fg disabled:opacity-40"
          disabled={readOnlyLoading}
          onClick={() => {
            pinned.current = false;
            clearUserGesture(intent);
            void loadReadOnlyLater();
          }}>
          {readOnlyLoading ? '正在加载…' : '加载更新消息...'}
        </button>
      </div>}
    </div>
  </MessageViewCacheContext.Provider>;
}

export default memo(function AgentMessageList(props: Props) {
  const activeId = useConversationStore((s) => s.activeConversationId);
  const id = props.conversationId ?? activeId ?? '';
  return <MessageList key={id || 'unbound'} {...props} conversationId={id} />;
});
