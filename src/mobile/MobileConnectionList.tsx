import { useEffect, useState } from 'react';
import {
  ArrowLeft,
  Bookmark,
  Loader2,
  Pencil,
  Plus,
  Server,
  Trash2,
  WifiOff,
} from 'lucide-react';
import { useConnectionStore } from '@/stores/connectionStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useSessionLifecycle } from '@/hooks/useSessionLifecycle';
import { useConnectWithPassword } from '@/components/connection/useConnectWithPassword';
import { useHostKeyMismatch } from '@/components/connection/useHostKeyMismatch';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { useCardReveal } from '@/hooks/useCardReveal';
import { isAndroidBridgeAvailable } from '@/lib/mobileBridge';
import {
  dismissKeepAliveTipPermanently,
  isKeepAliveTipDismissed,
} from '@/lib/keepAliveTip';
import MobileKeepAliveTipCard from './MobileKeepAliveTipCard';
import { getErrorMessage } from '@/lib/errors';
import { isDebugConnection } from '@/lib/debugServer';
import { formatConnLabel } from '@/lib/privacy';
import RemotePlatformBadge from '@/components/connection/RemotePlatformBadge';
import type { SavedConnection } from '@/lib/types';
import { openMemorySettings } from '@/stores/memoryNav';
import { useMemoryStore } from '@/stores/memoryStore';
import { useHostMemoryCount } from '@/components/memory/useHostMemoryCount';
import { useConnectionConversationCount } from '@/hooks/useConnectionConversationCount';
import { orphanRetentionNote } from '@/lib/orphanConversations';
import {
  loadCollapsedGroups,
  removeCollapsedGroup,
  saveCollapsedGroups,
  toggledCollapsedGroups,
} from '@/lib/connectionGroups';
import { createConnectFlow } from '@/lib/connectFlow';
import {
  groupConnections,
  toOrderEntries,
} from '@/lib/connectionOrder';
import { useLongPressDrag } from './useLongPressDrag';
import { listSessionsToDisconnectBeforeNewConnect } from './sessionUi';
import MobileConnectionForm from './MobileConnectionForm';
import MobileSheet from './ui/MobileSheet';

interface MobileConnectionListProps {
  onBack?: () => void;
  backLabel?: string;
}

export default function MobileConnectionList({
  onBack,
  backLabel = '返回会话',
}: MobileConnectionListProps = {}) {
  const connections = useConnectionStore((s) => s.connections);
  const loaded = useConnectionStore((s) => s.loaded);
  const error = useConnectionStore((s) => s.error);
  const fetchConnections = useConnectionStore((s) => s.fetchConnections);
  const addConnection = useConnectionStore((s) => s.addConnection);
  const removeConnection = useConnectionStore((s) => s.removeConnection);
  const renameGroup = useConnectionStore((s) => s.renameGroup);
  const connect = useSessionStore((s) => s.connect);
  const connectWithSavedPassword = useSessionStore(
    (s) => s.connectWithSavedPassword,
  );
  const connectWithSavedPassphrase = useSessionStore(
    (s) => s.connectWithSavedPassphrase,
  );
  const disconnect = useSessionStore((s) => s.disconnect);
  const { onConnected, onDisconnected } = useSessionLifecycle();
  const { prompt: promptPassword, Prompt: PasswordPromptEl } =
    useConnectWithPassword();
  const mismatch = useHostKeyMismatch();
  const privacyMode = usePrivacyMode();
  // 卡片入场：冷启动时「转圈 → 卡片」依次浮现；判定细则见 hooks/useCardReveal
  const revealOf = useCardReveal(loaded);
  const applyConnectionOrder = useConnectionStore((s) => s.applyConnectionOrder);
  const [connectingId, setConnectingId] = useState<string | null>(null);
  // 长按拖拽排序（移动端列表是平铺的，拖动即全局顺序；分组仍由编辑表单设置）
  const drag = useLongPressDrag({
    orderedIds: connections.map((c) => c.id),
    onCommit: (orderedIds) => {
      const byId = new Map(connections.map((c) => [c.id, c]));
      const next = orderedIds
        .map((id) => byId.get(id))
        .filter((c): c is SavedConnection => c != null);
      if (next.length !== connections.length) return;
      void applyConnectionOrder(toOrderEntries(next));
    },
  });
  const [localError, setLocalError] = useState<string | null>(null);
  const [formOpen, setFormOpen] = useState(false);
  const [editingConnection, setEditingConnection] = useState<
    SavedConnection | undefined
  >(undefined);
  const [deleteTarget, setDeleteTarget] = useState<SavedConnection | null>(
    null,
  );
  const [deleteMemories, setDeleteMemories] = useState(false);
  const [deleteConversations, setDeleteConversations] = useState(false);
  const deleteTargetMemoryCount = useHostMemoryCount(deleteTarget?.id ?? null);
  const deleteTargetConversationCount = useConnectionConversationCount(deleteTarget?.id ?? null);
  const archiveRetentionDays = useSettingsStore((s) => s.settings.archiveRetentionDays ?? 30);
  // 各台机器有几条记忆：有的才给「这台机器的记忆」入口（行尾空间有限，没有就不占位）。
  const memorySummaries = useMemoryStore((s) => s.overview?.summaries);
  useEffect(() => {
    void useMemoryStore.getState().loadOverview();
  }, []);
  const hostMemoryCount = (id: string) =>
    memorySummaries?.find((x) => x.scope === 'host' && x.key === id)?.count ?? 0;
  const [renamingGroup, setRenamingGroup] = useState<string | null>(null);
  const [renameInput, setRenameInput] = useState('');
  // 折叠状态（key = 分组名）。读写与 key 常量统一走 lib/connectionGroups。
  const [collapsedGroups, setCollapsedGroups] =
    useState<Set<string>>(loadCollapsedGroups);
  // 后台保活提示：仅在连接列表页（未连上）显示
  const keepAliveEnabled = useSettingsStore(
    (s) => s.settings.mobileBackgroundSettings.keepAliveEnabled,
  );
  const settingsLoaded = useSettingsStore((s) => s.loaded);
  const [keepAliveDismissedSession, setKeepAliveDismissedSession] =
    useState(false);
  const [keepAliveDismissedForever, setKeepAliveDismissedForever] = useState(
    () => isKeepAliveTipDismissed(),
  );

  // 开启保活后重置"忽略"状态：若用户又关闭保活，应再次提示（除非点了不再显示）
  useEffect(() => {
    if (keepAliveEnabled) setKeepAliveDismissedSession(false);
  }, [keepAliveEnabled]);

  const showKeepAliveTip =
    settingsLoaded &&
    !keepAliveEnabled &&
    !keepAliveDismissedSession &&
    !keepAliveDismissedForever &&
    isAndroidBridgeAvailable();

  const handleKeepAliveJump = () => {
    window.dispatchEvent(
      new CustomEvent('mobile:open-settings', {
        detail: { category: 'notification' },
      }),
    );
  };

  const handleKeepAliveIgnore = () => {
    setKeepAliveDismissedSession(true);
  };

  const handleKeepAliveNeverShow = () => {
    dismissKeepAliveTipPermanently();
    setKeepAliveDismissedForever(true);
  };

  /** 切换分组的折叠状态（点击标题时）。 */
  const toggleGroupCollapse = (groupName: string) => {
    setCollapsedGroups((prev) => {
      const next = toggledCollapsedGroups(prev, groupName);
      saveCollapsedGroups(next);
      return next;
    });
  };

  useEffect(() => {
    void fetchConnections();
  }, [fetchConnections]);

  const clearOtherSessions = async () => {
    const { sessions } = useSessionStore.getState();
    const ids = listSessionsToDisconnectBeforeNewConnect(sessions);
    for (const id of ids) {
      const configId = sessions[id]?.configId;
      try {
        await disconnect(id);
      } catch {
        /* best-effort; continue so new connect can proceed */
      }
      if (configId) onDisconnected(configId, id);
    }
  };

  // 连接发起的判定树在 lib/connectFlow.ts（与桌面共用）。移动端与桌面的差异全部
  // 走注入回调：连接前断开其他会话（clearOtherSessions）、行内转圈（connectingId）、
  // 失败上红条；「查密钥链有没有存过」的失败保持静默退到追问（桌面此时只写 console）。
  const { handleConnect } = createConnectFlow({
    connect,
    connectWithSavedPassword,
    connectWithSavedPassphrase,
    promptPassword,
    promptMismatch: mismatch.prompt,
    onSessionEstablished: (connId, sessionId) => {
      if (connId) void onConnected(connId, sessionId).catch(() => {});
    },
    setLocalError,
    privacyMode,
    beforeAttempt: (connId, { clearLocalError }) => {
      setConnectingId(connId);
      if (clearLocalError) setLocalError(null);
    },
    beforeSessionConnect: clearOtherSessions,
    afterAttempt: () => setConnectingId(null),
    reportFailure: (err, site) => {
      if (site === 'checkPassword' || site === 'checkPassphrase') return;
      setLocalError(getErrorMessage(err));
    },
    onDebugConnect: (conn) => {
      useSessionStore.getState().connectDebugServer();
      useConnectionStore.getState().setActiveConnection(conn.id);
      onBack?.();
    },
  });

  const openNewForm = () => {
    setEditingConnection(undefined);
    setFormOpen(true);
  };

  const openEditForm = (conn: SavedConnection) => {
    setEditingConnection(conn);
    setFormOpen(true);
  };

  const handleSaveConnection = async (saved: SavedConnection) => {
    setLocalError(null);
    await addConnection(saved);
    setFormOpen(false);
    setEditingConnection(undefined);
  };

  const handleDeleteConnection = async () => {
    if (!deleteTarget) return;
    setLocalError(null);
    await removeConnection(
      deleteTarget.id,
      deleteMemories && deleteTargetMemoryCount > 0,
      deleteConversations && deleteTargetConversationCount > 0,
    );
    setDeleteTarget(null);
    setDeleteMemories(false);
    setDeleteConversations(false);
  };

  const handleStartRenameGroup = (groupName: string) => {
    setRenamingGroup(groupName);
    setRenameInput(groupName);
  };

  const handleConfirmRenameGroup = async () => {
    if (!renamingGroup) return;
    const trimmed = renameInput.trim();
    if (trimmed !== renamingGroup) {
      setLocalError(null);
      await renameGroup(renamingGroup, trimmed);
      // 重命名后更新折叠状态的 key（旧名字的折叠状态丢弃）
      setCollapsedGroups((prev) => removeCollapsedGroup(prev, renamingGroup));
    }
    setRenamingGroup(null);
    setRenameInput('');
  };

  const handleCancelRenameGroup = () => {
    setRenamingGroup(null);
    setRenameInput('');
  };

  const displayError = localError ?? error;

  // 入场错开的序号：跨分组连续计数（分组是视觉上的分栏，不该让每组各自从 0 重来）
  let revealSeq = 0;

  /** 删除确认里的连接称谓：名字优先，没名字就退到脱敏口径的 user@host:port。 */
  const deleteTargetLabel = deleteTarget
    ? deleteTarget.name ||
      formatConnLabel(deleteTarget.username, deleteTarget.host, deleteTarget.port, privacyMode)
    : '';

  return (
    <div
      className="flex h-full min-h-0 flex-col bg-surface-sunken"
      style={{ paddingTop: 'env(safe-area-inset-top, 0px)' }}
    >
      <header className="flex-shrink-0 border-b border-edge-subtle px-4 py-3">
        {onBack && (
          <button
            type="button"
            onClick={onBack}
            className="mb-2 flex items-center gap-1 text-meta text-indigo-400 active:text-indigo-300"
          >
            <ArrowLeft className="h-3.5 w-3.5" />
            {backLabel}
          </button>
        )}
        <div className="flex items-center justify-between gap-2">
          <div className="min-w-0">
            <h1 className="text-title font-semibold text-fg">连接</h1>
            <p className="mt-0.5 text-meta text-fg-tertiary">
              选择已保存的 SSH 连接
            </p>
          </div>
          <button
            type="button"
            onClick={openNewForm}
            className="flex flex-shrink-0 items-center gap-1 rounded-lg bg-indigo-600 px-3 py-1.5 text-caption font-medium text-white active:bg-indigo-500 hit-area"
          >
            <Plus className="h-3.5 w-3.5" />
            新建
          </button>
        </div>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-3 py-3">
        {/*
          空态与加载态以 `loaded`（是否读回过后端真值）为界，而不是 `loading`：
          启动首帧 store 还是占位的空数组，`loading` 也还没被置真，按 `loading`
          判断会先闪一下「暂无已保存的连接」再跳出真实列表。读回之后的再次刷新
          （列表重新挂载、增删后重拉）不回到转圈，否则零连接的用户每次回到这页
          都会看到空态与转圈来回切。
        */}
        {!loaded && connections.length === 0 && !displayError && (
          <div className="load-indicator-delayed flex flex-col items-center justify-center gap-2 py-16 text-fg-tertiary">
            <Loader2 className="h-6 w-6 animate-spin" />
            <span className="text-body">加载连接列表…</span>
          </div>
        )}

        {loaded && connections.length === 0 && !displayError && (
          <div
            className={`flex flex-col items-center justify-center gap-3 px-4 py-16 text-center ${revealOf('__empty__', 0).className}`}
            style={revealOf('__empty__', 0).style}
          >
            <WifiOff className="h-10 w-10 text-fg-disabled" />
            <p className="text-body text-fg-secondary">暂无已保存的连接</p>
            <button
              type="button"
              onClick={openNewForm}
              className="flex items-center gap-1.5 rounded-xl bg-indigo-600 px-4 py-2.5 text-body font-medium text-white active:bg-indigo-500"
            >
              <Plus className="h-4 w-4" />
              新建连接
            </button>
            <p className="max-w-xs text-meta leading-relaxed text-fg-disabled">
              保存的连接会安全存于本机密钥链与配置中。
            </p>
          </div>
        )}

        {displayError && (
          <div className="mb-3 rounded-lg border border-red-900/50 bg-red-950/40 px-3 py-2 text-meta text-red-300">
            {displayError}
          </div>
        )}

        {groupConnections(connections).map((group) => {
          const isCollapsed = collapsedGroups.has(group.name);
          return (
            <div key={group.name} className="mb-4">
              <div
                className="mb-2 flex w-full items-center gap-2 px-1 py-1"
                onContextMenu={(e) => {
                  e.preventDefault();
                  handleStartRenameGroup(group.name);
                }}
              >
                <button
                  type="button"
                  onClick={() => toggleGroupCollapse(group.name)}
                  className="flex items-center gap-2 active:opacity-70"
                >
                  <svg
                    className={`h-4 w-4 flex-shrink-0 text-fg-tertiary transition-transform duration-[280ms] ${isCollapsed ? '' : 'rotate-90'}`}
                    style={{ transitionTimingFunction: 'cubic-bezier(0.32, 0.72, 0, 1)' }}
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 5l7 7-7 7" />
                  </svg>
                </button>
                {renamingGroup === group.name ? (
                  <input
                    type="text"
                    value={renameInput}
                    onChange={(e) => setRenameInput(e.target.value)}
                    onBlur={handleConfirmRenameGroup}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        void handleConfirmRenameGroup();
                      } else if (e.key === 'Escape') {
                        handleCancelRenameGroup();
                      }
                    }}
                    autoFocus
                    className="flex-1 field text-fg px-2 py-1 rounded text-body"
                  />
                ) : (
                  <button
                    type="button"
                    onContextMenu={(e) => {
                      e.preventDefault();
                      handleStartRenameGroup(group.name);
                    }}
                    className="flex flex-1 items-center gap-2 text-left"
                  >
                    <span className="text-meta font-semibold uppercase tracking-wider text-fg-tertiary">
                      {group.name}
                    </span>
                    <span className="text-meta text-fg-disabled">({group.items.length})</span>
                  </button>
                )}
              </div>

              <div
                className={`grid transition-[grid-template-rows] duration-320 ${
                  isCollapsed ? 'grid-rows-[0fr]' : 'grid-rows-[1fr]'
                }`}
                style={{ transitionTimingFunction: 'cubic-bezier(0.32, 0.72, 0, 1)' }}
              >
                <div className="overflow-hidden">
                  <ul
                    className={`flex flex-col gap-2 transition-[transform,opacity] duration-200 ${
                      isCollapsed ? '-translate-y-1 opacity-0' : 'translate-y-0 opacity-100'
                    }`}
                    style={{
                      transitionTimingFunction: 'cubic-bezier(0.32, 0.72, 0, 1)',
                      transitionDelay: isCollapsed ? '0ms' : '50ms'
                    }}
                  >
                    {group.items.map((conn) => {
                    const busy = connectingId === conn.id;
                    const dragging = drag.draggingId === conn.id;
                    const reveal = revealOf(conn.id, revealSeq++);
                    return (
                      <li
                        key={conn.id}
                        ref={drag.registerItem(conn.id)}
                        onTouchStart={drag.onTouchStart(conn.id)}
                        onTouchMove={drag.onTouchMovePending}
                        onTouchEnd={drag.onTouchEndPending}
                        onTouchCancel={drag.onTouchEndPending}
                        style={{ transform: drag.translateFor(conn.id), ...reveal.style }}
                        className={`${
                          // 被拖的行必须零过渡（跟手 1:1）；其余行保留过渡，拖拽时才有让位动画
                          dragging
                            ? 'relative z-10 shadow-raised shadow-black/40'
                            : `transition-transform ${drag.isDragging ? 'duration-150' : ''}`
                        } ${reveal.className}`}
                      >
                        <div className="flex w-full items-center rounded-xl border border-edge-subtle bg-surface pr-1">
                          <button
                            type="button"
                            disabled={busy || connectingId != null}
                            onClick={() => {
                              // 长按拖拽松手后的合成点击要忽略，否则一拖就顺带连上了
                              if (drag.shouldSuppressClick()) return;
                              void handleConnect(conn);
                            }}
                            className="pressable flex min-w-0 flex-1 items-center gap-3 rounded-l-xl px-3 py-3 text-left disabled:opacity-60"
                          >
                            <div className="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-lg bg-surface-raised text-indigo-400">
                              {busy ? (
                                <Loader2 className="h-5 w-5 animate-spin" />
                              ) : (
                                <Server className="h-5 w-5" />
                              )}
                            </div>
                            <div className="min-w-0 flex-1">
                              <div className="flex min-w-0 items-center gap-1.5">
                                <div className="min-w-0 flex-1 truncate text-body font-medium text-fg">
                                  {conn.name || formatConnLabel(conn.username, conn.host, conn.port, privacyMode)}
                                </div>
                                <RemotePlatformBadge compact platform={conn.remotePlatform} />
                              </div>
                              <div className="truncate text-meta text-fg-tertiary">
                                {formatConnLabel(conn.username, conn.host, conn.port, privacyMode)}
                              </div>
                            </div>
                          </button>
                          {hostMemoryCount(conn.id) > 0 && <button
                            type="button"
                            data-nodrag
                            onClick={() => openMemorySettings({ scope: 'host', key: conn.id })}
                            className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft"
                            aria-label={`${conn.name} 的记忆（${hostMemoryCount(conn.id)} 条）`}
                          >
                            <Bookmark className="h-4 w-4" />
                          </button>}
                          {!isDebugConnection(conn.id) && <button
                            type="button"
                            data-nodrag
                            onClick={() => openEditForm(conn)}
                            className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft"
                            aria-label={`编辑 ${conn.name}`}
                          >
                            <Pencil className="h-4 w-4" />
                          </button>}
                          <button
                            type="button"
                            data-nodrag
                            onClick={() => {
                              setDeleteMemories(false);
                              setDeleteConversations(false);
                              setDeleteTarget(conn);
                            }}
                            className="flex h-8 w-8 flex-shrink-0 items-center justify-center rounded-lg text-fg-tertiary active:bg-state-soft active:text-red-400"
                            aria-label={`删除 ${conn.name}`}
                          >
                            <Trash2 className="h-4 w-4" />
                          </button>
                        </div>
                      </li>
                    );
                  })}
                  </ul>
                </div>
              </div>
            </div>
          );
        })}
      </div>

      {showKeepAliveTip && (
        <MobileKeepAliveTipCard
          onJump={handleKeepAliveJump}
          onIgnore={handleKeepAliveIgnore}
          onNeverShow={handleKeepAliveNeverShow}
        />
      )}

      {/* Create / edit connection sheet */}
      <MobileConnectionForm
        open={formOpen}
        connection={editingConnection}
        onSave={handleSaveConnection}
        onCancel={() => {
          setFormOpen(false);
          setEditingConnection(undefined);
        }}
        // 浮层保存后即关闭，它自己那条提示活不到用户看见；交给本页这条既有红条说。
        onSecretSaveError={setLocalError}
      />

      {/* Delete confirm sheet */}
      <MobileSheet
        open={deleteTarget != null}
        onClose={() => setDeleteTarget(null)}
        title="确认删除"
      >
        <div className="flex flex-col gap-2 px-4 pb-4">
          <p className="pb-1 text-body text-fg-secondary">
            删除连接「{deleteTargetLabel}」？此操作不可撤销。
          </p>
          {deleteTargetConversationCount > 0 && (
            <label className="mb-1 flex items-start gap-3 rounded-xl border border-edge-subtle bg-surface px-3 py-3 text-body text-fg">
              <input
                type="checkbox"
                checked={deleteConversations}
                onChange={(e) => setDeleteConversations(e.target.checked)}
                className="mt-0.5 h-5 w-5 flex-shrink-0 accent-red-500"
              />
              <span>
                同时彻底删除这台机器的 {deleteTargetConversationCount} 条对话
                <span className="mt-0.5 block text-meta text-fg-tertiary">
                  不删的话会留在「聊天历史 → 已删除的服务器」里，
                  {orphanRetentionNote(archiveRetentionDays)}
                </span>
              </span>
            </label>
          )}
          {deleteTargetMemoryCount > 0 && (
            <label className="mb-1 flex items-start gap-3 rounded-xl border border-edge-subtle bg-surface px-3 py-3 text-body text-fg">
              <input
                type="checkbox"
                checked={deleteMemories}
                onChange={(e) => setDeleteMemories(e.target.checked)}
                className="mt-0.5 h-5 w-5 flex-shrink-0 accent-red-500"
              />
              <span>
                同时删除这台机器的 {deleteTargetMemoryCount} 条记忆
                <span className="mt-0.5 block text-meta text-fg-tertiary">
                  不删的话会留在「设置 → 记忆 → 已删除的连接」里
                </span>
              </span>
            </label>
          )}
          <button
            type="button"
            onClick={() => void handleDeleteConnection()}
            className="rounded-xl bg-red-600 px-4 py-3 text-body font-medium text-white active:bg-red-500"
          >
            删除
          </button>
          <button
            type="button"
            onClick={() => setDeleteTarget(null)}
            className="rounded-xl px-4 py-3 text-body text-fg-secondary active:bg-state-soft"
          >
            取消
          </button>
        </div>
      </MobileSheet>

      {PasswordPromptEl}
      {mismatch.Modal}
    </div>
  );
}
