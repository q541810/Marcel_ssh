import { useState } from "react";
import {
  ChevronDown,
  CornerDownLeft,
  ListOrdered,
  LoaderCircle,
  Paperclip,
  PauseCircle,
  Pencil,
  Undo2,
  X,
  Zap,
} from "lucide-react";
import {
  EMPTY_QUEUE,
  queuePauseText,
  useAgentQueueStore,
  type QueuedMessage,
} from "@/stores/agentQueueStore";

interface Props {
  conversationId: string | null;
  mobile?: boolean;
  onPulledBack?: () => void;
}

function previewOf(message: QueuedMessage): string {
  const text = message.draft.text.trim().replace(/\s+/g, " ");
  if (text) return text;
  const skill = message.draft.skills[0]?.name;
  if (skill) return `使用 Skill：${skill}`;
  return message.draft.textAttachments[0]?.name ?? message.draft.images[0]?.name ?? "（空消息）";
}

function Preview({ message }: { message: QueuedMessage }) {
  const { draft } = message;
  const extra = draft.images.length + draft.textAttachments.length;
  return (
    <>
      <span
        className="min-w-0 flex-1 break-words text-balance text-body text-fg line-clamp-2"
        title={draft.text || undefined}
      >
        {draft.userInput.imagePathsOnlyThisTurn && "图片仅发路径 · "}
        {previewOf(message)}
      </span>
      {extra > 0 && (
        <span className="flex shrink-0 items-center gap-0.5 text-caption text-fg-secondary">
          <Paperclip aria-hidden className="size-3" />
          {extra}
        </span>
      )}
    </>
  );
}

const action =
  "pressable inline-flex shrink-0 items-center justify-center gap-1 rounded-full text-meta font-medium transition-colors duration-120";
const neutral = "text-fg-secondary hover:bg-fill-soft hover:text-fg active:bg-fill";
const warning = "text-red-300";
const statusLabels = {
  preparing: "正在准备插话…",
  waiting: "当前操作完成后发送，强制插入会中断任务",
  reserved: "已为插话留出下一步，无法撤回",
  withdrawing: "正在撤销插话…",
  forcing: "正在中断当前任务…",
  forced: "正在发送…",
};

function PendingRow({
  entry,
  mobile,
  stopping,
}: {
  entry: QueuedMessage;
  mobile: boolean;
  stopping: boolean;
}) {
  const { conversationId, id, interjection } = entry;
  if (!interjection) return null;
  const waiting = interjection.phase === "waiting";
  const button = mobile ? "hit-area h-8 px-2.5" : "h-7 px-2.5";
  const { changeInsert } = useAgentQueueStore.getState();
  return (
    <div className="card-reveal px-3.5 py-2.5">
      <div className="flex min-w-0 items-center gap-2">
        <LoaderCircle
          aria-hidden
          className="size-4 shrink-0 animate-spin text-fg-secondary motion-reduce:animate-none"
        />
        <Preview message={entry} />
      </div>
      <div className="mt-1 flex flex-wrap items-center gap-x-1 gap-y-1">
        <span className="mr-auto pl-6 text-balance text-meta text-fg-secondary" role="status">
          {stopping ? "尚未确认撤回，消息仍可能送达" : statusLabels[interjection.phase]}
        </span>
        {(waiting || interjection.phase === "reserved") && (
          <div className={`ml-auto flex items-center gap-1 ${mobile ? "py-1" : ""}`}>
            {waiting && (
              <button
                type="button"
                onClick={() => void changeInsert(conversationId, id, false)}
                className={`${action} ${button} ${neutral}`}
              >
                <Undo2 className="size-3.5" aria-hidden />
                改回排队
              </button>
            )}
            {!stopping && (
              <button
                type="button"
                onClick={() => void changeInsert(conversationId, id, true)}
                title="中断当前任务及其子任务，立即发送这条消息"
                className={`${action} ${button} ${warning} bg-red-500/10 hover:bg-red-500/15 active:bg-red-500/20`}
              >
                <Zap className="size-3.5" aria-hidden />
                强制插入
              </button>
            )}
          </div>
        )}
      </div>
      {entry.insertError && (
        <p role="alert" className={`mt-1 break-words text-meta ${warning}`}>
          {entry.insertError}
        </p>
      )}
    </div>
  );
}

/** 插话单独置顶，始终可见。长队列只滚动消息列表，给输入框和对话留空间。 */
export default function AgentQueueTray({ conversationId, mobile = false, onPulledBack }: Props) {
  const items = useAgentQueueStore((s) =>
    conversationId ? (s.items[conversationId] ?? EMPTY_QUEUE) : EMPTY_QUEUE,
  );
  const paused = useAgentQueueStore((s) => (conversationId ? s.paused[conversationId] : undefined));
  const [collapsedFor, setCollapsedFor] = useState<string | null>(null);
  if (!conversationId || items.length === 0) return null;

  const store = useAgentQueueStore.getState();
  const pending = items.find((m) => m.interjection);
  const queued = pending ? items.filter((m) => m !== pending) : items;
  const collapsed = collapsedFor === conversationId && !paused;
  const iconButton = `${action} ${neutral} ${mobile ? "hit-area size-8" : "size-7"}`;
  const textButton = `${action} ${mobile ? "hit-area h-8 px-2.5" : "h-7 px-2.5"}`;

  return (
    <section
      aria-label="待发送队列"
      className="mb-2 min-w-0 rounded-2xl bg-fill-soft [&:has(+.agent-input)]:-mb-5 [&:has(+.agent-input)]:pb-5"
    >
      {pending && <PendingRow entry={pending} mobile={mobile} stopping={!!paused} />}
      {paused ? (
        <div
          role="status"
          className="flex flex-wrap items-center gap-x-1 gap-y-1 border-b border-field-edge px-3 py-2"
        >
          <PauseCircle aria-hidden className="mr-1 size-4 shrink-0 text-fg-secondary" />
          <span className="mr-auto min-w-0 flex-1 basis-32 break-words text-meta text-fg-secondary">
            {queuePauseText(paused)}
          </span>
          {!pending && (
            <div className="ml-auto flex gap-1">
              <button
                type="button"
                onClick={() => store.resume(conversationId)}
                className={`${textButton} bg-fg text-surface`}
              >
                继续发送
              </button>
              <button
                type="button"
                onClick={() => store.clear(conversationId)}
                className={`${textButton} ${neutral}`}
              >
                清空
              </button>
            </div>
          )}
        </div>
      ) : (
        queued.length > 0 && (
          <button
            type="button"
            aria-expanded={!collapsed}
            onClick={() => setCollapsedFor(collapsed ? null : conversationId)}
            className={`flex w-full items-center gap-2 px-3.5 text-meta text-fg-secondary hover:text-fg ${pending ? "border-t border-field-edge" : ""} ${mobile ? "py-3" : "py-2.5"}`}
          >
            <ListOrdered className="size-4 shrink-0" aria-hidden />
            <span className="shrink-0 font-medium text-fg">
              待发送{" "}
              <span className="inline-flex min-w-4 justify-center rounded-full bg-fill px-1 text-caption tabular-nums">
                {queued.length}
              </span>{" "}
              <span className="sr-only">条</span>
            </span>
            <span className="min-w-0 truncate text-caption">当前任务完成后依次发出</span>
            <ChevronDown
              aria-hidden
              className={`ml-auto size-4 shrink-0 motion-safe:transition-transform ${collapsed ? "-rotate-90" : ""}`}
            />
          </button>
        )
      )}
      {!collapsed && queued.length > 0 && (
        <ul className="mx-3 max-h-[min(24dvh,12rem)] overflow-y-auto overscroll-contain border-t border-field-edge py-1">
          {queued.map((message, index) => (
            <li key={message.id} className="card-reveal">
              <div className={`flex min-w-0 items-center gap-2 ${mobile ? "py-1.5" : "py-1"}`}>
                <span
                  aria-hidden
                  className="w-4 shrink-0 text-center text-meta tabular-nums text-fg-tertiary"
                >
                  {index + 1}
                </span>
                <Preview message={message} />
                <div className={`flex shrink-0 items-center ${mobile ? "gap-3" : "gap-0.5"}`}>
                  {!paused && !pending && (
                    <button
                      type="button"
                      aria-label={`插入第 ${index + 1} 条`}
                      title="当前操作完成后立即插入"
                      onClick={() => void store.insert(conversationId, message.id)}
                      className={`${textButton} bg-surface text-fg shadow-xs hover:bg-surface-raised active:bg-fill-strong`}
                    >
                      <CornerDownLeft className="size-3.5" aria-hidden />
                      插入
                    </button>
                  )}
                  <button
                    type="button"
                    aria-label={`取回第 ${index + 1} 条到输入框编辑`}
                    title="取回到输入框编辑"
                    onClick={() => {
                      if (store.pullBack(conversationId, message.id)) onPulledBack?.();
                    }}
                    className={iconButton}
                  >
                    <Pencil aria-hidden className="size-3.5" />
                  </button>
                  <button
                    type="button"
                    aria-label={`移除第 ${index + 1} 条`}
                    title="移除"
                    onClick={() => store.remove(conversationId, message.id)}
                    className={iconButton}
                  >
                    <X aria-hidden className="size-4" />
                  </button>
                </div>
              </div>
              {message.insertError && (
                <p role="alert" className={`pb-2 pl-6 text-meta ${warning}`}>
                  未插入，仍在队列中。{message.insertError}
                </p>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
