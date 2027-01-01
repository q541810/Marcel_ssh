import { memo, useCallback, useContext, useEffect, useMemo, useRef, useState, type MutableRefObject, type ReactNode } from 'react';
import { ArrowDown } from 'lucide-react';
import { useConversationStore } from '@/stores/conversationStore';
import {
  clearUserGesture, isGestureActive, isNearBottom, isUpwardScroll, markUserGesture,
  shouldAutoScroll, shouldShowScrollToBottomFab,
} from '@/lib/agentScroll';
import { MOBILE_MAX_RETAINED_VIEWS } from '@/lib/retainedViews';
import type { AgentMessage } from '@/lib/types';
import AgentMessageList, { type AgentMessageListHandle } from './AgentMessageList';
import AgentRunStatus, { useConversationLoopRunning } from './AgentRunStatus';
import { MarkdownCapture, MarkdownVisibility } from './markdownVisibility';
import { useAgentScrollIntent } from '@/hooks/useAgentScrollIntent';
import { useIsomorphicLayoutEffect } from '@/hooks/useStickyFollow';
import { installAgentScrollCapture, isAgentCaptureScroll, type CaptureAnchor } from '@/lib/agentScrollCapture';
import { JUMP_TTL_MS, useMessageJumpStore } from '@/stores/messageJumpStore';
import { resolveJumpRequest } from '@/lib/jumpResolve';
import SubagentAwaitingNotice from './SubagentAwaitingNotice';
import { MessageJumpContext, type MessageJumpScope } from './messageJumpContext';
import { useSettingsStore } from '@/stores/settingsStore';
import { PERCH_RESERVE_PX } from '@/components/mascot/MascotPerch';
import MascotPlayground from '@/components/mascot/MascotPlayground';
import { PluginLayoutSlot, PluginSlot } from '@/components/plugins/PluginSlot';
import { MobileSurfaceVisible } from '@/mobile/ui/MobileSurfaceVisible';
import { AgentPluginContext } from './agentPluginContext';

const EMPTY_MESSAGES: AgentMessage[] = [];

/** 虚拟列表初次挂载时绑定最近的滚动容器，不能在未接入文档的部件里先行初始化。
 * 之后暂时隐藏时仍保留折叠和滚动状态。 */
function TimelineMessages({ visible, onAttached, children }: {
  visible: boolean; onAttached: (attached: boolean) => void; children: ReactNode;
}) {
  const attached = useContext(MobileSurfaceVisible);
  const initialized = useRef(false);
  useIsomorphicLayoutEffect(() => {
    if (attached) initialized.current = true;
    onAttached(attached);
  }, [attached, onAttached]);
  if (!attached && !initialized.current) return null;
  return <MarkdownVisibility.Provider value={visible && attached}>{children}</MarkdownVisibility.Provider>;
}

interface Props {
  canInteract: boolean;
  /** Keep the bound transcript available for reading when its session drops. */
  readOnly?: boolean;
  conversationId: string | null;
  rollbackDisabled: boolean;
  userJustSentRef: MutableRefObject<boolean>;
  onRollback: (message: AgentMessage) => void;
  onCopy: (message: AgentMessage) => void;
  /** 任务收尾条的「复制」写剪贴板用；失败请抛出。不传 = 不显示收尾条。 */
  onCopyText?: (text: string) => void | Promise<void>;
  /** 任务收尾条的「分叉」：从该任务收尾处分叉出新会话。不传 = 不显示分叉按钮。 */
  onFork?: (messageId: string) => void | Promise<void>;
  emptyState: ReactNode;
  mobile?: boolean;
  visible?: boolean;
  /** 手机缓存的主对话页面身份。仅供宿主稳定布局，不传给插件。 */
  retainedLayout?: string;
}

/** The transcript alone subscribes to message frames; hidden mobile pages keep their last view. */
export default memo(function AgentTranscript({
  canInteract, readOnly = false, conversationId, rollbackDisabled, userJustSentRef,
  onRollback, onCopy, onCopyText, onFork, emptyState, mobile = false, visible = true, retainedLayout,
}: Props) {
  const [attached, setAttached] = useState(true);
  const reading = visible && attached;
  const snapshot = useRef({ conversationId, messages: EMPTY_MESSAGES });
  const [session, setSession] = useState<(CaptureAnchor & { conversationId: string | null; tailActive: boolean }) | null>(null);
  const capture = session?.conversationId === conversationId ? session : null;
  const messages = useConversationStore((s) =>
    reading && !capture ? (conversationId ? s.messages[conversationId] ?? EMPTY_MESSAGES : EMPTY_MESSAGES)
      : snapshot.current.conversationId === conversationId ? snapshot.current.messages : EMPTY_MESSAGES,
  );
  snapshot.current = { conversationId, messages };
  // 纯插件视图只监听需要恢复原文的提示，不把每一帧输出推给隐藏列表。
  const alert = useConversationStore((s) => {
    if (!conversationId || !visible || capture) return false;
    const rows = s.messages[conversationId];
    const last = rows?.[rows.length - 1];
    return (last?.role === 'system' || last?.toolResult?.success === false) && last.id;
  });
  // 隐藏页不挂运行条，切回来直接读最新计数，避免后台持续刷新和重播数字动画。
  const running = useConversationLoopRunning(visible ? conversationId : null);
  const loopRunning = capture?.tailActive ?? running;
  const runningRef = useRef(running);
  runningRef.current = running;
  const containerRef = useRef<HTMLDivElement>(null);
  const intent = useAgentScrollIntent(containerRef, reading);
  const contentRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<AgentMessageListHandle | null>(null);
  const nearBottomRef = useRef(true);
  const lastScroll = useRef({ top: 0, height: 0 });
  const [nearBottom, setNearBottom] = useState(true);
  const previousConversation = useRef(conversationId);
  const parkedScroll = useRef<{ id: string | null; top: number }>();
  const onAttached = useCallback((next: boolean) => {
    // 切到纯插件视图时，浏览器会把原来的滚动位置夹到新内容的高度。只对同一对话恢复。
    if (!next && !nearBottomRef.current) {
      parkedScroll.current = { id: previousConversation.current, top: lastScroll.current.top };
    } else if (next && parkedScroll.current) {
      if (parkedScroll.current.id === conversationId && containerRef.current) {
        containerRef.current.scrollTop = parkedScroll.current.top;
      }
      parkedScroll.current = undefined;
    }
    setAttached(next);
  }, [conversationId]);
  const lastMessage = messages[messages.length - 1];
  const targets = useContext(AgentPluginContext);
  const host = targets?.conversationId === conversationId ? targets.input : undefined;
  const showMascot = useSettingsStore((s) => s.settings.showMascot ?? true);
  // 有消息时玛瑟尔坐在消息区右下角；空白页（没消息 / 用不了助手）由 emptyState 里的大图负责
  const readable = canInteract || (readOnly && !!conversationId);
  const perched = showMascot && reading && canInteract && !!conversationId && messages.length > 0;
  const capturable = mobile && reading && readable && !!conversationId && messages.length > 0;
  useIsomorphicLayoutEffect(() => {
    if (!capturable || !containerRef.current) return;
    return installAgentScrollCapture(containerRef.current, (anchor) => {
      setSession(anchor && { ...anchor, conversationId, tailActive: runningRef.current });
    });
  }, [capturable, conversationId]);

  // 跳转请求的执行方：请求属于本对话、本面板可见时，解析目标消息并交给列表句柄。
  // 对话还没切过来 / 消息还没载入时请求留在 store 里，messages 变化时重试；过期丢弃。
  const jumpRequest = useMessageJumpStore((s) => s.request);
  useEffect(() => {
    if (!jumpRequest || !reading || !readable || capture) return;
    if (jumpRequest.conversationId !== conversationId) return;
    const settle = () => useMessageJumpStore.getState().settle(jumpRequest.seq);
    if (Date.now() - jumpRequest.requestedAt > JUMP_TTL_MS) { settle(); return; }
    const target = resolveJumpRequest(messages, jumpRequest);
    if (!target) {
      // 消息可能还在载入：到期前不放弃
      const timer = setTimeout(settle, Math.max(0, JUMP_TTL_MS - (Date.now() - jumpRequest.requestedAt)));
      return () => clearTimeout(timer);
    }
    if (listRef.current?.jumpToMessage(target.id)) settle();
  }, [jumpRequest, reading, readable, conversationId, messages, capture]);

  const jumpScope = useMemo<MessageJumpScope | null>(
    () => (conversationId ? { conversationId } : null),
    [conversationId],
  );
  const onManualLayout = useCallback(() => {
    // A disclosure is a reading action. Its header owns the viewport until the next scroll.
    nearBottomRef.current = false;
    clearUserGesture(intent);
    setNearBottom(false);
  }, [intent]);

  /**
   * 流式跟随：只在用户没接管时贴底，且手势窗口内让路 —— 脚本写 scrollTop 会掐死
   * 浏览器正在进行的滚轮 / 惯性动画，不让路就是「我往上滑、它往回拽」。
   * 它也**不替用户认领「在底部」**：贴底状态只由用户自己滑回去或显式要求来恢复。
   */
  const follow = useCallback(() => {
    if (isGestureActive(intent) || containerRef.current?.hasAttribute('data-agent-capture')) return;
    if (listRef.current) listRef.current.followBottom();
    else if (containerRef.current) containerRef.current.scrollTop = containerRef.current.scrollHeight;
  }, [intent]);

  /** 用户显式要求回到底部（点「回到底部」）：接管被清掉，跟随恢复。 */
  const scrollToBottom = useCallback((behavior: ScrollBehavior = 'auto') => {
    const container = containerRef.current;
    if (!container) return;
    clearUserGesture(intent);
    if (listRef.current) listRef.current.scrollToBottom(behavior);
    else if (behavior === 'smooth') container.scrollTo({ top: container.scrollHeight, behavior });
    else container.scrollTop = container.scrollHeight;
    nearBottomRef.current = true;
    setNearBottom(true);
  }, [intent]);

  useEffect(() => {
    if (!reading) return;
    if (previousConversation.current !== conversationId) {
      previousConversation.current = conversationId;
      nearBottomRef.current = true;
      clearUserGesture(intent);
    }
    if (!readable || !lastMessage) return;
    const justSent = userJustSentRef.current;
    if (!shouldAutoScroll(nearBottomRef.current, justSent)) return;
    if (justSent) {
      // 自己发了消息：就是要跟着看新回复，接管作废。
      userJustSentRef.current = false;
      clearUserGesture(intent);
      nearBottomRef.current = true;
    }
    follow();
  }, [reading, conversationId, readable, lastMessage, follow, userJustSentRef, intent]);

  // Async Markdown, images, IME and composer growth all feed the same follow owner.
  useEffect(() => {
    if (!reading || typeof ResizeObserver === 'undefined') return;
    // 回调内同步贴底：ResizeObserver 在布局之后、绘制之前触发，此刻写 scrollTop 用户看不到
    // 中间帧；若再套一层 rAF，每次内容变高/变矮（折叠动画、流式、拖宽）都会先画出一帧
    // 偏离底部的画面，下一帧再拉回，表现为上下抖动。
    const observer = new ResizeObserver(() => {
      if (containerRef.current?.hasAttribute('data-agent-capture')) return;
      if (nearBottomRef.current) follow();
      else if (containerRef.current) {
        const node = containerRef.current;
        setNearBottom(isNearBottom(node.scrollTop, node.clientHeight, node.scrollHeight));
      }
    });
    if (containerRef.current) observer.observe(containerRef.current);
    if (contentRef.current) observer.observe(contentRef.current);
    return () => observer.disconnect();
  }, [reading, follow]);

  const status = canInteract && loopRunning && conversationId && <AgentRunStatus conversationId={conversationId} />;
  // 跳转来自搜索、任务和子对话。目标所在的原生列表必须留下，不能在消费请求后马上藏回去。
  const revealTimeline = !!jumpRequest && visible && jumpRequest.conversationId === conversationId;
  const timeline = (
    <TimelineMessages key={conversationId} visible={visible} onAttached={onAttached}>
      {(!readable || messages.length === 0) && (
        canInteract && !readOnly && visible
          ? <PluginSlot key={conversationId} name="agent.empty" className="min-w-0 wrap-anywhere">{emptyState}</PluginSlot>
          : emptyState
      )}
      {readable && (
        <MarkdownCapture.Provider value={!!capture}>
          <MessageJumpContext.Provider value={jumpScope}>
            <AgentMessageList
              listRef={listRef}
              messages={messages}
              conversationId={conversationId ?? undefined}
              rollbackDisabled={!canInteract || rollbackDisabled}
              onRollback={onRollback}
              onCopy={onCopy}
              onCopyText={onCopyText}
              onFork={canInteract ? onFork : undefined}
              alwaysShowActions={mobile}
              maxRetainedViews={mobile ? MOBILE_MAX_RETAINED_VIEWS : undefined}
              enableStickyFollow={false}
              capture={capture}
              onManualLayout={onManualLayout}
            />
          </MessageJumpContext.Provider>
        </MarkdownCapture.Provider>
      )}
    </TimelineMessages>
  );
  return (
    <div className="relative flex-1 min-h-0 min-w-0">
      <div
        ref={containerRef}
        className={`h-full min-h-0 overflow-y-auto overflow-x-hidden p-3 [container-type:inline-size] ${mobile ? 'overscroll-contain' : ''}`}
        onScroll={() => {
          const node = containerRef.current;
          if (!node || !reading || isAgentCaptureScroll(node)) return;
          let near = isNearBottom(node.scrollTop, node.clientHeight, node.scrollHeight);
          const movedUp = isUpwardScroll(node.scrollTop, node.scrollHeight, lastScroll.current);
          lastScroll.current = { top: node.scrollTop, height: node.scrollHeight };
          // 用户没动过滚动：这次 scroll 是我们自己的贴底 / 虚拟列表的尺寸修正，别改跟随状态。
          if (!intent.current) { setNearBottom(near); return; }
          // 用户亲手上滑（内容没缩短）时立刻脱离贴底：否则离底 80px 内的小幅上滑
          // 仍算"在底部"，流式增高会把视口拽回去，表现为反复抽搐，必须拉出阈值才停。
          if (movedUp) { markUserGesture(intent); near = false; }
          nearBottomRef.current = near;
          // 用户自己滑回底部：接管结束，之后的程序化修正不再被当成「用户上滑」。
          if (near) clearUserGesture(intent);
          setNearBottom(near);
        }}
      >
        <div ref={contentRef} className={`${mobile ? '' : 'space-y-1'} agent-content-column`}>
          <PluginLayoutSlot
            name="agent.timeline"
            host={host}
            disabled={!canInteract || readOnly || (!retainedLayout && (!visible || !host))}
            hidden={!!retainedLayout && !visible}
            retainedKey={retainedLayout}
            revealOriginal={revealTimeline ? jumpRequest.seq : alert}
            revealPart="messages"
            className="wrap-anywhere [&>[data-plugin-layout-toggle]]:sticky [&>[data-plugin-layout-toggle]]:top-0 [&>[data-plugin-layout-toggle]]:z-10"
            parts={{ messages: timeline, status }}
            afterCustom={(parts, markers) => !parts.has('status') && markers.status}
          />
          {canInteract && conversationId && (
            <SubagentAwaitingNotice conversationId={conversationId} messages={messages} mobile={mobile} />
          )}
          {perched && <div aria-hidden="true" style={{ height: PERCH_RESERVE_PX }} />}
        </div>
      </div>
      {mobile && perched && conversationId && (
        <MascotPlayground conversationId={conversationId} visible={visible} />
      )}
      {reading && mobile && shouldShowScrollToBottomFab(nearBottom, messages.length > 0) && (
        <button
          type="button"
          onClick={() => scrollToBottom('smooth')}
          title="回到底部"
          aria-label="回到底部"
          className="absolute bottom-3 left-1/2 z-10 -translate-x-1/2 rounded-full border border-edge-strong bg-surface-raised/95 px-3 py-1.5 text-meta font-medium text-fg shadow-raised backdrop-blur-sm active:bg-state-mid"
        >
          回到底部
        </button>
      )}
      {reading && !mobile && (perched || shouldShowScrollToBottomFab(nearBottom, messages.length > 0)) && (
        // 贴内容列而非面板右缘；玛瑟尔的活动区与「回到底部」共用一行，按钮出现时自动让位。
        <MascotPlayground
          conversationId={conversationId ?? ''}
          visible={visible}
          accessory={shouldShowScrollToBottomFab(nearBottom, messages.length > 0) && (
            <button
              type="button"
              onClick={() => scrollToBottom('smooth')}
              title="回到底部"
              aria-label="回到底部"
              className="pointer-events-auto mb-3 flex h-8 w-8 shrink-0 items-center justify-center rounded-full border border-edge-strong bg-surface-raised/95 text-fg shadow-raised backdrop-blur-sm transition-colors hover:bg-fill-strong"
            >
              <ArrowDown className="h-4 w-4" />
            </button>
          )}
        />
      )}
    </div>
  );
});
