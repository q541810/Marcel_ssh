import { memo, useState } from 'react';
import { ArrowDown, ArrowDownUp, ArrowUp, Check, CircleAlert, Loader2, Terminal, X } from 'lucide-react';
import { save } from '@tauri-apps/plugin-dialog';
import { viewPhoneDocument, withForegroundKeepAlive } from '@/lib/mobileBridge';
import { getErrorMessage } from '@/lib/errors';
import { formatSize, isDialogCancelled } from '@/lib/sftp-helpers';
import { resolveTransferTarget } from '@/lib/transferStatus';
import { fileBaseName } from '@/lib/fileLink';
import { runFileAction } from '@/stores/fileNav';
import { useFileNavStore } from '@/stores/fileNavStore';
import { availableLinux, useLinuxReconnectIssue, useLinuxStore } from '@/stores/linuxStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useConnectionStore } from '@/stores/connectionStore';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { useTaskStore } from '@/stores/taskStore';
import { sessionConversationBindingManager } from '@/stores/sessionConversationBindingManager';
import {
  isFinished,
  selectBadgeCount,
  selectUnreadErrorCount,
  useTransferStore,
  type StoredTransferItem,
} from '@/stores/transferStore';
import { cancelTransfer, createTransferId, enqueueTransfer } from '@/stores/transferScheduler';
import { activateMobileSession, requestMobileReconnect, useMobileSessions } from './mobileSessions';
import { canReconnectSession, sessionTitle } from './sessionUi';
import { transferProgressPercent } from './filesUi';
import MobileSheet from './ui/MobileSheet';

export function TransferCenterButton({ hideIfEmpty = false }: { hideIfEmpty?: boolean }) {
  const count = useTransferStore(selectBadgeCount);
  const failures = useTransferStore(selectUnreadErrorCount);
  const empty = useTransferStore((s) => !s.order.length);
  if (hideIfEmpty && empty) return null;
  return (
    <button
      type="button"
      aria-label="传输中心"
      onClick={() => useTransferStore.getState().setOpen(true)}
      className="hit-area pressable flex items-center gap-1.5 rounded-lg bg-fill px-2.5 py-1.5 text-meta text-fg active:bg-state-mid"
    >
      <ArrowDownUp size={15} />
      传输
      {!!(failures || count) && (
        <span className={failures ? 'text-red-400' : 'text-indigo-400'}>{failures || count}</span>
      )}
    </button>
  );
}

function closeCenter() {
  useTransferStore.getState().setOpen(false);
}
const label = {
  active: '传输中',
  queued: '排队中',
  done: '已完成',
  error: '失败',
  cancelled: '已取消',
  cancelling: '取消中',
};
const action =
  'pressable hit-area rounded-lg px-2 py-1.5 text-meta font-medium text-indigo-400 active:bg-state-mid';

// 其他文件的进度不影响本行。会话、Linux 可用性变化仍由行内订阅直接更新。
const Item = memo(function Item({ item }: { item: StoredTransferItem }) {
  const session = useSessionStore((s) => resolveTransferTarget(item, s.sessions, s.activeSessionId));
  const title = useMobileSessions((s) => session && s.deck.tabs[session.id]);
  const targetIssue = useLinuxReconnectIssue(session);
  const sourceId = item.originSessionId || item.sessionId;
  const source = useSessionStore((s) => s.sessions[sourceId]);
  const connections = useConnectionStore((s) => s.connections);
  const privacyMode = usePrivacyMode();
  const active = session?.status === 'connected';
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const server =
    item.targetHostLabel || (session ? sessionTitle(session, connections, title, privacyMode) : '会话已关闭');
  const linux = useLinuxStore(
    (s) => item.linux && availableLinux(s.runtime).find((e) => e.id === item.linux?.linuxId),
  );
  const peer = useSessionStore((s) => item.peer && s.sessions[item.peer.peerId]);
  const device = linux?.name || item.linux?.linuxName || item.peer?.peerName || item.phoneFolder || '手机文件';
  const down = item.kind === 'download';
  const complete = item.status === 'done';
  const failed = item.status === 'error';
  const pending = !isFinished(item.status);
  const finishedPath = down ? item.localPath : item.remotePath;
  const mobileDoc = down && !item.linux && !item.peer;
  const peerOffline = !!item.peer && peer?.status !== 'connected';
  const unavailable = (!!item.linux && !linux) || peerOffline;
  const canView = complete && (down ? !unavailable : active);
  const progress = transferProgressPercent(item.written, item.total);
  const icon = complete
    ? Check
    : failed
      ? CircleAlert
      : item.status === 'cancelled'
        ? X
        : down
          ? ArrowDown
          : ArrowUp;
  const Icon = icon;
  async function retry() {
    if (!active || !session || busy || unavailable) return;
    setBusy(true);
    setError('');
    try {
      let localPath = item.localPath;
      if (mobileDoc) {
        const keep = useSettingsStore.getState().settings.mobileBackgroundSettings.keepAliveEnabled;
        const target = await withForegroundKeepAlive(keep, () =>
          save({ title: '重新选择保存位置', defaultPath: item.fileName }),
        );
        if (!target) return;
        localPath = target;
      }
      enqueueTransfer({
        id: createTransferId(),
        kind: item.kind,
        sessionId: session.id,
        originSessionId: sourceId,
        targetConnectionId: item.targetConnectionId,
        taskId: item.taskId,
        fromPicker: item.fromPicker,
        fileName: item.fileName,
        localPath,
        remotePath: item.remotePath,
        linux: item.linux,
        peer: item.peer,
        phoneFolder: mobileDoc ? undefined : item.phoneFolder,
        targetHostLabel: item.targetHostLabel,
        total: item.total,
        written: 0,
        createdAt: Date.now(),
        statusText: '排队中',
      });
      useTransferStore.getState().removeItem(item.id);
    } catch (e) {
      if (!isDialogCancelled(e)) setError(getErrorMessage(e));
    } finally {
      setBusy(false);
    }
  }
  function locate() {
    if (mobileDoc) {
      if (!viewPhoneDocument(finishedPath))
        setError('系统查看权限已失效，请在手机的文件管理中查找这个文件。');
      return;
    }
    closeCenter();
    void runFileAction(
      'reveal',
      { side: down && !item.peer ? 'local' : 'remote', host: null, path: finishedPath, linuxId: item.linux?.linuxId },
      { sessionId: down && item.peer ? item.peer.peerId : session?.id ?? item.sessionId },
    );
  }
  function origin() {
    closeCenter();
    activateMobileSession(sourceId, item.taskId ? 'agent' : 'files');
    const task = item.taskId && useTaskStore.getState().tasks[item.taskId];
    if (task && task.conversationId)
      void sessionConversationBindingManager
        .openConversation(task.conversationId)
        .catch((e) => useFileNavStore.getState().notify(getErrorMessage(e)));
  }
  return (
    <li className="flex items-start gap-3 border-b border-edge-subtle px-4 py-3 last:border-0">
      <div
        className={`mt-1 flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-state-soft ${complete ? 'text-emerald-400' : failed ? 'text-red-400' : 'text-indigo-400'}`}
      >
        <Icon size={17} />
      </div>
      <div className="min-w-0 flex-1">
        <div className="flex items-baseline gap-2">
          <span className="min-w-0 flex-1 truncate text-body font-medium">
            {complete && !mobileDoc ? fileBaseName(finishedPath) : item.fileName}
          </span>
          <span className={`shrink-0 text-caption ${failed ? 'text-red-400' : 'text-fg-tertiary'}`}>
            {label[item.status]}
          </span>
        </div>
        <p className="mt-1 break-all text-meta text-fg-secondary">
          {item.taskId ? 'Agent · ' : ''}
          {down ? `${server} → ${device}` : `${device} → ${server}`}
        </p>
        <p className="mt-0.5 break-all text-caption text-fg-tertiary">
          {mobileDoc ? item.fileName : finishedPath}
        </p>
        {pending && (
          <div
            className="mt-2 h-1 overflow-hidden rounded-full bg-state-mid"
            role="progressbar"
            aria-label={item.fileName}
            aria-valuenow={progress ?? undefined}
          >
            <div
              className={`h-full rounded-full bg-indigo-500 ${item.total ? '' : 'motion-safe:animate-pulse'}`}
              style={{ width: item.total ? `${progress}%` : '35%' }}
            />
          </div>
        )}
        {!pending && !session && item.targetHostLabel && (!complete || !down) && (
          <p className="mt-1 text-caption text-fg-tertiary">
            打开「{item.targetHostLabel}」的会话后可{complete ? '查看位置' : '重试'}
          </p>
        )}
        {(error || failed) && (
          <p className="mt-1 break-all text-meta text-red-400" role="alert">
            {error || item.statusText}
          </p>
        )}
        <div className="mt-2 flex flex-wrap items-center gap-x-2">
          <span className="mr-auto text-caption tabular-nums text-fg-tertiary">
            {pending && item.written > 0 ? formatSize(item.written) : ''}
            {pending && item.written > 0 && item.total > 0 ? ' / ' : ''}
            {item.total > 0 ? formatSize(item.total) : ''}
          </span>
          {source && (
            <button type="button" onClick={origin} className={action}>
              回到会话
            </button>
          )}
          {canView && (
            <button type="button" onClick={locate} className={action}>
              {mobileDoc ? '打开文件' : '查看位置'}
            </button>
          )}
          {pending && item.status !== 'cancelling' && (
            <button type="button" onClick={() => cancelTransfer(item.id)} className={action}>
              取消传输
            </button>
          )}
          {!pending &&
            (((!complete || down) && item.linux && !linux) || ((!complete || !down) && targetIssue)) && (
              <button
                type="button"
                className={action}
                onClick={() => {
                  closeCenter();
                  useLinuxStore.getState().show(true);
                }}
              >
                检查本机 Linux
              </button>
            )}
          {!pending &&
            (!complete || !down) &&
            session &&
            !targetIssue &&
            canReconnectSession(session) && (
              <button
                type="button"
                className={action}
                onClick={() => {
                  closeCenter();
                  activateMobileSession(session.id, 'files');
                  requestMobileReconnect(session.id);
                }}
              >
                重连 {server}
              </button>
            )}
          {!pending && (!complete || down) && peerOffline && (
            peer && canReconnectSession(peer) ?
              <button type="button" className={action} onClick={() => {
                closeCenter();
                activateMobileSession(peer.id, 'files');
                requestMobileReconnect(peer.id);
              }}>重连 {device}</button> :
              <span className="text-caption text-fg-tertiary">{device} 的原会话已关闭</span>
          )}
          {!pending && !complete && active && !unavailable && (
            <button type="button" disabled={busy} onClick={() => void retry()} className={action}>
              {busy ? <Loader2 size={15} className="animate-spin" /> : '重试'}
            </button>
          )}
        </div>
      </div>
    </li>
  );
});

function TransferList() {
  const { items, order, clearFinished } = useTransferStore();
  const recent = order
    .slice()
    .reverse()
    .map((id) => items[id]);
  const pending = recent.filter((item) => !isFinished(item.status));
  const finished = recent.filter((item) => isFinished(item.status));
  return (
    <div className="pb-3">
      {recent.length === 0 && (
        <p className="px-6 py-10 text-center text-meta text-fg-tertiary">
          从文件页或 Agent 发起的传输会显示在这里
        </p>
      )}
      <ul>
        {pending.map((item) => (
          <Item key={item.id} item={item} />
        ))}
      </ul>
      {!!finished.length && (
        <>
          <div className="flex items-center justify-between px-4 py-1">
            <span className="text-meta text-fg-tertiary">最近传输</span>
            <button type="button" className={action} onClick={clearFinished}>
              清除记录
            </button>
          </div>
          <ul>
            {finished.map((item) => (
              <Item key={item.id} item={item} />
            ))}
          </ul>
        </>
      )}
    </div>
  );
}

function ChooseLinuxFile() {
  const choice = useFileNavStore((s) => s.chooseLinux);
  const runtime = useLinuxStore((s) => s.runtime);
  const close = () => useFileNavStore.setState({ chooseLinux: undefined });
  return (
    <MobileSheet open={!!choice} onClose={close} title="在哪个环境中打开？">
      {choice && (
        <div className="px-4 pb-3">
          <p className="break-all pb-2 text-meta text-fg-secondary">{choice.ref.path}</p>
          {availableLinux(runtime).map((env) => (
            <button
              key={env.id}
              type="button"
              className="pressable flex w-full items-center gap-3 py-3 text-left text-body"
              onClick={() => {
                close();
                void runFileAction(
                  choice.action,
                  { ...choice.ref, linuxId: env.id },
                  { conversationId: choice.conversationId },
                );
              }}
            >
              <Terminal size={17} className="text-indigo-400" />
              {env.name}
            </button>
          ))}
        </div>
      )}
    </MobileSheet>
  );
}

export default function MobileTransferCenter() {
  const open = useTransferStore((s) => s.open);
  return (
    <>
      <MobileSheet open={open} onClose={closeCenter} title="传输中心">
        <TransferList />
      </MobileSheet>
      <ChooseLinuxFile />
    </>
  );
}
