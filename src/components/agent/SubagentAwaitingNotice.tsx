import { useMemo } from 'react';
import { useConversationStore } from '@/stores/conversationStore';
import { backToParentThread } from '@/stores/subagentNav';
import { isAwaitingParent } from '@/lib/subagentThread';
import type { AgentMessage } from '@/lib/types';

/**
 * 子对话底部的细条：子 agent 把情况交回了主 agent，在等主 agent 续派。
 * 「回到主对话」打开父对话并落到这个子 agent 的时间线卡（走统一的 messageJumpStore 通路）。
 *
 * 只在「最后一轮以交回收尾、且这是个子对话」时出现；主 agent 一续派就开了新回合，
 * 这一条随之消失。桌面手机共用同一个组件，由 `AgentTranscript` 挂在消息流末尾。
 */
export default function SubagentAwaitingNotice({
  conversationId,
  messages,
  mobile = false,
}: {
  conversationId: string;
  messages: readonly AgentMessage[];
  mobile?: boolean;
}) {
  const parentId = useConversationStore((s) => s.conversations[conversationId]?.parentConversationId);
  const pending = useMemo(() => (parentId ? isAwaitingParent(messages) : false), [parentId, messages]);
  if (!parentId || !pending) return null;
  return (
    <div
      role="status"
      data-testid="subagent-awaiting-notice"
      className="my-1 flex min-w-0 items-center gap-2 rounded-lg border border-edge bg-surface-raised/50 px-3 py-1.5 text-meta text-fg-secondary"
    >
      <span className="h-1.5 w-1.5 flex-shrink-0 animate-pulse rounded-full bg-zinc-500 motion-reduce:animate-none" aria-hidden="true" />
      <span className="min-w-0 flex-1 truncate">已交回主 Agent，等待续派</span>
      <button
        type="button"
        onClick={() => void backToParentThread(parentId, conversationId)}
        className={`flex-shrink-0 rounded-md font-medium text-fg-secondary transition-colors ${
          mobile ? 'px-2 py-1.5 active:bg-state-mid' : 'px-2 py-0.5 hover:bg-state-mid hover:text-fg'
        }`}
      >
        回到主对话
      </button>
    </div>
  );
}
