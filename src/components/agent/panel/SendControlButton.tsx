import { ArrowUp, Loader2, Square, X } from 'lucide-react';
import { QueueSendActions } from '../QueueSendActions';

type SendControlButtonProps = {
  isRunning: boolean;
  isStopping?: boolean;
  isCompacting: boolean;
  disabled: boolean;
  /** 任务运行中且有输入时，在停止键旁显示插入和排队。 */
  canQueue?: boolean;
  onSend: () => void;
  onInsert?: () => void;
  conversationId?: string | null;
  onStop: () => void;
  onCancelCompaction: () => void;
};

/** 发送 / 停止 / 取消压缩 三态按钮（右下角）。
 *  三态：任务运行中 = 停止；正在压缩上下文 = 取消压缩（紫，
 *  压缩不能暂停，这是它唯一的出路）；否则 = 发送。
 *  压缩时发送键不能只是「禁用」：那会让用户干等几十秒。
 *
 *  运行中打了字：停止键**留在原处**（不能被「发送」顶掉——用户打字的同时想停掉任务是常事，
 *  让停止键消失就得先清空输入），右侧的主位置给「加入队列」。停止在左、队列在右：
 *  误点队列只是多排一条，误点停止会中断长任务，破坏性大的不放在顺手的主位。 */
export function SendControlButton({
  isRunning,
  isStopping = false,
  isCompacting,
  disabled,
  canQueue = false,
  onSend,
  onInsert,
  conversationId,
  onStop,
  onCancelCompaction,
}: SendControlButtonProps) {
  return (
    <>
    <button
      type="button"
      onClick={
        isRunning
          ? onStop
          : isCompacting
            ? onCancelCompaction
            : onSend
      }
      disabled={disabled}
      className={`
              flex-shrink-0 w-8 h-8 mr-0.5 flex items-center justify-center rounded-lg transition-colors duration-120 pressable
              ${
                isRunning
                  ? "!rounded-full bg-fill-soft text-fg hover:bg-fill"
                  : isCompacting
                    ? "bg-violet-600 hover:bg-violet-500 text-white"
                    : "bg-indigo-600 hover:bg-indigo-500 text-white disabled:bg-state-mid disabled:text-fg-tertiary disabled:cursor-not-allowed"
              }
            `}
      title={isRunning ? (isStopping ? "正在停止，点击可重试" : "停止") : isCompacting ? "取消压缩" : "发送"}
      aria-label={isRunning ? (isStopping ? "正在停止，点击可重试" : "停止") : isCompacting ? "取消压缩" : "发送"}
    >
      {isRunning ? (
        isStopping ? (
          <Loader2 size={16} className="animate-spin motion-reduce:animate-none" />
        ) : (
          <Square size={13} className="fill-current" />
        )
      ) : isCompacting ? (
        <X size={16} strokeWidth={1.5} />
      ) : (
        <ArrowUp size={18} strokeWidth={1.5} />
      )}
    </button>
    {isRunning && canQueue && (
      <QueueSendActions
        conversationId={conversationId}
        onSend={onSend}
        onInsert={isStopping ? undefined : onInsert}
      />
    )}
    </>
  );
}
