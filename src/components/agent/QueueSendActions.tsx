import { CornerDownLeft, ListPlus } from "lucide-react";
import { useAgentQueueStore } from "@/stores/agentQueueStore";

interface Props {
  conversationId?: string | null;
  mobile?: boolean;
  onSend: () => void;
  onInsert?: () => void;
}

/** 普通发送仍是主位和回车的行为。强制操作只在选定了具体消息后出现。 */
export function QueueSendActions({ conversationId, mobile, onSend, onInsert }: Props) {
  const canInsert = useAgentQueueStore(
    (s) =>
      !!conversationId &&
      !s.paused[conversationId] &&
      !s.items[conversationId]?.some((m) => m.interjection),
  );
  const button = `pressable flex shrink-0 items-center justify-center rounded-full font-medium transition-colors duration-120 ${
    mobile ? "hit-area h-8 px-2.5 text-meta" : "h-8 gap-1 px-2.5 text-meta"
  }`;
  return (
    <div data-queue-actions className="ml-1 flex shrink-0 items-center gap-1">
      {canInsert && onInsert && (
        <button
          type="button"
          className={`${button} bg-fill-soft text-fg hover:bg-fill active:bg-fill-strong`}
          onClick={onInsert}
          title="当前操作完成后立即插入，不中断正在执行的操作"
          aria-label="插入"
        >
          {!mobile && <CornerDownLeft className="hidden size-3.5 @[480px]:block" aria-hidden />}
          插入
        </button>
      )}
      <button
        type="button"
        className={`${button} bg-fg text-surface hover:opacity-85`}
        onClick={onSend}
        title="加入队列（当前任务完成后自动发送）"
        aria-label="加入队列"
      >
        {!mobile && <ListPlus className="hidden size-4 @[480px]:block" aria-hidden />}
        排队
      </button>
    </div>
  );
}
