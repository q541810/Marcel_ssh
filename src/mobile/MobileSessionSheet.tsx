import { useEffect, useState } from 'react';
import {
  Check,
  CopyPlus,
  GripVertical,
  MoreHorizontal,
  Pencil,
  Plus,
  RefreshCw,
  Server,
  Terminal,
  X,
} from 'lucide-react';
import { useSessionLifecycle } from '@/hooks/useSessionLifecycle';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { formatSessionAddress } from '@/lib/privacy';
import { isTaskBusy } from '@/lib/agentStatus';
import { isDebugSession } from '@/lib/debugServer';
import { requestMobileTab } from '@/lib/mobileTabs';
import { portForwardList } from '@/lib/tauri';
import { isFinished, transferSessionIds } from '@/lib/transferStatus';
import type { Session } from '@/lib/types';
import { useConnectionStore } from '@/stores/connectionStore';
import { useConversationStore } from '@/stores/conversationStore';
import { useAgentQueueStore } from '@/stores/agentQueueStore';
import { useJobStore } from '@/stores/jobStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useTaskStore } from '@/stores/taskStore';
import { useTransferStore } from '@/stores/transferStore';
import { getSessionAgentStatus } from '@/stores/agentStatusSelectors';
import { AgentStatusIndicator } from '@/components/agent/AgentStatusIndicator';
import MobileSheet from './ui/MobileSheet';
import { activateMobileSession, openConnectionList, selectMobileSession, useMobileSessions } from './mobileSessions';
import { canReconnectSession, sessionStatusLabel, sessionTitle } from './sessionUi';
import { useLongPressDrag } from './useLongPressDrag';
import {
  canOpenLinux,
  linuxReconnectIssue,
  useLinuxReconnectIssue,
  useLinuxStore,
} from '@/stores/linuxStore';
import { useMobileConnect } from './useMobileConnect';

function closeConsequences(id: string, forwards: number | null) {
  const tasks = Object.values(useTaskStore.getState().tasks).filter(
    (t) => t.sessionId === id && !t.parentTaskId && isTaskBusy(t.status),
  );
  const transfers = Object.values(useTransferStore.getState().items).filter(
    (t) => !isFinished(t.status) && transferSessionIds(t).includes(id),
  );
  const jobs = Object.values(useJobStore.getState().jobs).filter(
    (j) => j.sessionId === id && j.status === 'running',
  );
  const dirty = useMobileSessions.getState().deck.tabs[id]?.dirtyFile;
  const sessions = useSessionStore.getState().sessions;
  const key = sessions[id]?.configId;
  const last = !!key && !Object.values(sessions).some((s) => s.id !== id && s.configId === key);
  const conversations = useConversationStore.getState().conversations;
  // 没有其余同机标签时，连接的对话缓存将被卸载，发送队列随之清掉。
  const queued = Object.values(useAgentQueueStore.getState().items)
    .flat()
    .filter((m) =>
      last
        ? (m.connectionId ?? conversations[m.conversationId]?.connectionId) === key || m.sessionId === id
        : m.sessionId === id,
    ).length;
  return [
    dirty && `「${dirty}」有未保存的修改，关闭将丢弃这些修改`,
    tasks.length && `${tasks.length} 个 Agent 任务将停止`,
    queued && `${queued} 条排队消息将${last ? '被清除' : '暂停发送'}`,
    jobs.length && `${jobs.length} 个后台作业将停止跟踪，进程可能仍在运行`,
    transfers.length && `${transfers.length} 项文件传输将中断`,
    forwards === null
      ? '暂时无法检查端口转发，关闭将停止此会话的转发'
      : forwards && `${forwards} 条端口转发将停止`,
  ].filter(Boolean);
}

function Summary({ session, privacy }: { session: Session; privacy: boolean }) {
  const tasks = useTaskStore((s) => s.tasks);
  const linuxIssue = useLinuxReconnectIssue(session);
  const unread = useTaskStore((s) => s.unreadCompletedConversations);
  const state = getSessionAgentStatus(session.id, tasks, unread);
  const title = useConversationStore(
    (s) => s.conversations[s.activeConversationBySession[session.id]]?.title,
  );
  const detail =
    state === 'waiting_approval'
      ? '等待审批'
      : state === 'running'
        ? 'Agent 正在执行'
        : state === 'unread_completed'
          ? 'Agent 已完成'
          : title && title !== '新会话'
            ? title
            : session.linuxId
              ? 'Debian · PRoot'
              : formatSessionAddress(session, privacy);
  return (
    <span className="flex min-w-0 items-center gap-1 text-caption text-fg-tertiary">
      <AgentStatusIndicator status={state} size="xs" />
      <span className={session.status === 'connected' ? 'text-emerald-400' : 'text-amber-400'}>
        {linuxIssue ?? sessionStatusLabel(session.status)}
      </span>
      <span className="min-w-0 truncate">· {detail}</span>
    </span>
  );
}

export default function MobileSessionSheet({ onReconnect }: { onReconnect: (id: string) => void }) {
  const { panel, show, deck, reorder, update } = useMobileSessions();
  const sessions = useSessionStore((s) => s.sessions);
  const active = useSessionStore((s) => s.activeSessionId);
  const connections = useConnectionStore((s) => s.connections);
  const privacy = usePrivacyMode();
  const { onDisconnected } = useSessionLifecycle();
  const [options, setOptions] = useState<string>();
  const [rename, setRename] = useState<string>();
  const [draft, setDraft] = useState('');
  const [confirm, setConfirm] = useState<{
    id: string;
    reasons: ReturnType<typeof closeConsequences>;
  }>();
  const close = () => show(null);
  const runtime = useLinuxStore((s) => s.runtime);
  const { openLinux, handleConnect, localError, setLocalError, connectingId, passwordPrompt, mismatch } =
    useMobileConnect(() => {
      close();
      window.dispatchEvent(new Event('mobile:leave-connections'));
    });
  const name = (s: Session) => sessionTitle(s, connections, deck.tabs[s.id], privacy);
  const filter = panel?.connection;
  const shown = deck.order.filter((id) => sessions[id] && (!filter || sessions[id].configId === filter));
  const drag = useLongPressDrag({ orderedIds: deck.order, onCommit: reorder });

  useEffect(() => {
    setOptions(undefined);
    setRename(undefined);
    setLocalError(null);
  }, [panel, setLocalError]);

  function remove(id: string) {
    const { sessions: live, activeSessionId, disconnect } = useSessionStore.getState();
    const session = live[id];
    setConfirm(undefined);
    if (!session) return;
    const order = useMobileSessions.getState().deck.order;
    const index = order.indexOf(id);
    const next = order[index + 1] ?? order[index - 1];
    if (activeSessionId === id) {
      if (next) activateMobileSession(next);
      else requestMobileTab('terminal');
    }
    void disconnect(id).then(() => {
      if (session.configId) onDisconnected(session.configId, id);
    });
    close();
  }

  // 只在真正关闭时读取正在占用的资源。端口转发在远端掉线后仍可存在。
  const closing = panel?.close;
  useEffect(() => {
    if (!closing) return;
    let cancelled = false;
    const inspect = async () => {
      const session = useSessionStore.getState().sessions[closing];
      if (!session) return close();
      const count =
        isDebugSession(closing) || session.status === 'connecting'
          ? 0
          : await portForwardList(closing).then(
              (items) => items.length,
              () => null,
            );
      if (cancelled) return;
      const reasons = closeConsequences(closing, count);
      if (!reasons.length) remove(closing);
      else setConfirm({ id: closing, reasons });
    };
    void inspect();
    return () => {
      cancelled = true;
    };
    // 关闭请求只跟随目标 ID，状态更新不重复弹窗。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [closing]);

  const duplicate = (config?: string) => {
    const local = runtime?.environments?.find((e) => `linux:${e.id}` === config);
    if (local) {
      setOptions(undefined);
      void openLinux(local, true);
      return;
    }
    const saved = connections.find((c) => c.id === config);
    if (!saved || connectingId) return;
    setOptions(undefined);
    void handleConnect(saved);
  };
  const selected = options ? sessions[options] : null;
  const canDuplicate =
    selected &&
    !isDebugSession(selected.id) &&
    (selected.linuxId
      ? runtime?.environments?.some((e) => e.id === selected.linuxId && canOpenLinux(e))
      : connections.some((c) => c.id === selected.configId));
  const action =
    'pressable flex w-full items-center gap-3 rounded-lg px-3 py-3 text-body active:bg-state-mid';
  return (
    <>
      <MobileSheet
        open={!!panel && !closing}
        onClose={close}
        title={filter ? '已打开此连接' : `已打开的会话 · ${shown.length}`}
        footer={
          <button
            type="button"
            className="pressable flex w-full items-center justify-center gap-1.5 rounded-xl bg-indigo-600 py-2.5 text-body font-medium text-white"
            disabled={!!connectingId}
            onClick={() => (filter ? duplicate(filter) : openConnectionList())}
          >
            <Plus size={17} />
            {filter ? '再开一个会话' : '打开其他连接'}
          </button>
        }
      >
        <div className="space-y-1 px-2 pb-3">
          {localError && (
            <p role="alert" className="px-3 py-1 text-meta text-red-400">
              {localError}
            </p>
          )}
          {shown.map((id) => {
            const session = sessions[id];
            return (
              <div
                key={id}
                ref={drag.registerItem(id)}
                onTouchStart={filter ? undefined : drag.onTouchStart(id)}
                onTouchMove={drag.onTouchMovePending}
                onTouchEnd={drag.onTouchEndPending}
                onTouchCancel={drag.onTouchEndPending}
                style={{ transform: drag.translateFor(id) }}
                className={`relative flex items-center gap-1 rounded-xl px-2 ${
                  drag.draggingId === id
                    ? 'z-10 bg-surface-raised shadow-raised'
                    : id === active
                      ? 'bg-indigo-500/10'
                      : 'transition-transform duration-150'
                }`}
              >
                {!filter && <GripVertical size={15} className="shrink-0 text-fg-disabled" />}
                <button
                  type="button"
                  className="flex min-w-0 flex-1 items-center gap-2 py-3 text-left"
                  onClick={() => {
                    if (!drag.shouldSuppressClick()) selectMobileSession(id);
                  }}
                >
                  {session.linuxId ? (
                    <Terminal size={17} className="shrink-0 text-indigo-400" />
                  ) : (
                    <Server size={17} className="shrink-0 text-indigo-400" />
                  )}
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-body font-medium text-fg">{name(session)}</span>
                    <Summary session={session} privacy={privacy} />
                  </span>
                  {session.linuxId && <span className="text-caption text-fg-tertiary">本机</span>}
                  {id === active && <Check size={16} className="shrink-0 text-indigo-400" />}
                </button>
                {!linuxReconnectIssue(session, runtime) && canReconnectSession(session) && (
                  <button
                    data-no-drag
                    type="button"
                    aria-label={`重连 ${name(session)}`}
                    className="hit-area pressable mx-1 rounded-lg p-2 text-emerald-400"
                    onClick={() => {
                      activateMobileSession(id, 'terminal');
                      onReconnect(id);
                    }}
                  >
                    <RefreshCw size={16} />
                  </button>
                )}
                <button
                  data-no-drag
                  type="button"
                  aria-label={`管理 ${name(session)}`}
                  className="hit-area pressable mx-1 rounded-lg p-2 text-fg-secondary"
                  onClick={() => setOptions(id)}
                >
                  <MoreHorizontal size={18} />
                </button>
              </div>
            );
          })}
        </div>
      </MobileSheet>
      <MobileSheet
        open={!!selected}
        onClose={() => setOptions(undefined)}
        title={selected && name(selected)}
      >
        {selected && (
          <div className="px-3 pb-4">
            {canDuplicate && (
              <button className={action} onClick={() => duplicate(selected.configId)}>
                <CopyPlus size={17} />
                再开一个会话
              </button>
            )}
            <button
              className={action}
              onClick={() => {
                setDraft(name(selected));
                setRename(selected.id);
                setOptions(undefined);
              }}
            >
              <Pencil size={17} />
              重命名标签
            </button>
            <button
              className={`${action} text-red-400`}
              onClick={() => {
                setOptions(undefined);
                show({ close: selected.id });
              }}
            >
              <X size={17} />
              关闭会话
            </button>
          </div>
        )}
      </MobileSheet>
      <MobileSheet open={!!rename} onClose={() => setRename(undefined)} title="重命名标签">
        <form
          className="flex gap-2 px-4 pb-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (rename) update(rename, { label: draft.trim() || undefined });
            setRename(undefined);
          }}
        >
          <input
            value={draft}
            className="field h-9 min-w-0 flex-1 px-3 text-body"
            onChange={(event) => setDraft(event.target.value)}
            placeholder="留空恢复默认名称"
            aria-label="标签名称"
          />
          <button className="pressable rounded-lg bg-indigo-600 px-3 text-body text-white">完成</button>
        </form>
      </MobileSheet>
      <MobileSheet
        open={!!confirm}
        onClose={() => {
          setConfirm(undefined);
          close();
        }}
        title={confirm && sessions[confirm.id] && `关闭「${name(sessions[confirm.id])}」？`}
      >
        <div className="space-y-2 px-4 pb-4">
          {confirm?.reasons.map((reason) => (
            <p key={String(reason)} className="text-body text-fg-secondary">
              {reason}
            </p>
          ))}
          <div className="flex gap-3 pt-2">
            <button
              className="pressable flex-1 rounded-lg bg-fill py-2 text-body"
              onClick={() => {
                setConfirm(undefined);
                close();
              }}
            >
              保留会话
            </button>
            <button
              className="pressable flex-1 rounded-lg bg-red-500/15 py-2 text-body text-red-400"
              onClick={() => confirm && remove(confirm.id)}
            >
              仍然关闭
            </button>
          </div>
        </div>
      </MobileSheet>
      {passwordPrompt}
      {mismatch}
    </>
  );
}
