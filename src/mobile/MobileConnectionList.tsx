import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { ArrowLeft, Loader2, Plus, Smartphone, WifiOff } from 'lucide-react';
import { useConnectionStore } from '@/stores/connectionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { useCardReveal } from '@/hooks/useCardReveal';
import { isAndroidBridgeAvailable } from '@/lib/mobileBridge';
import {
  dismissKeepAliveTipPermanently,
  isKeepAliveTipDismissed,
} from '@/lib/keepAliveTip';
import MobileKeepAliveTipCard from './MobileKeepAliveTipCard';
import { formatConnLabel } from '@/lib/privacy';
import type { SavedConnection } from '@/lib/types';
import { useMemoryStore } from '@/stores/memoryStore';
import { useHostMemoryCount } from '@/components/memory/useHostMemoryCount';
import { useConnectionConversationCount } from '@/hooks/useConnectionConversationCount';
import { orphanRetentionNote } from '@/lib/orphanConversations';
import { groupNameOf } from '@/lib/connectionOrder';
import {
  loadCollapsedGroups,
  removeCollapsedGroup,
  saveCollapsedGroups,
  toggledCollapsedGroups,
} from '@/lib/connectionGroups';
import {
  mobileConnectionGroups,
  pruneLinuxPositions,
  renameMobileGroup,
  useLinuxPositions,
} from './mobileConnectionOrder';
import MobileConnectionCards from './MobileConnectionCards';
import MobileConnectionForm from './MobileConnectionForm';
import MobileSheet from './ui/MobileSheet';

import { linuxInventory, useLinuxStore, visibleLinuxEnvironments } from '@/stores/linuxStore';
import { NewConnectionMenu } from './MobileLinuxEntry';
import { useMobileConnect } from './useMobileConnect';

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
  const [newMenu, setNewMenu] = useState(false);
  const environments = useLinuxStore(visibleLinuxEnvironments);
  const runtime = useLinuxStore((s) => s.runtime);
  const linuxBusy = useLinuxStore((s) => s.busy);
  const recoverLinux = runtime?.state === 'unreachable' && environments.length === 0;
  const positions = useLinuxPositions();
  const groups = mobileConnectionGroups(connections, environments, positions);
  useEffect(() => {
    const inventory = linuxInventory(runtime);
    if (inventory) pruneLinuxPositions(inventory);
  }, [runtime]);
  const { openLinux, connectingId, localError, setLocalError, handleConnect, passwordPrompt, mismatch } = useMobileConnect(onBack);
  const privacyMode = usePrivacyMode();
  // 卡片入场：冷启动时「转圈 → 卡片」依次浮现；判定细则见 hooks/useCardReveal
  const revealOf = useCardReveal(loaded);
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
  const list = useRef<HTMLDivElement>(null);
  const previousPositions = useRef(positions);
  // 主动换组后让人能找到刚移动的卡片。重开列表、刷新环境和组内排序不改变折叠状态。
  useLayoutEffect(() => {
    const previous = previousPositions.current;
    previousPositions.current = positions;
    if (previous === positions) return;
    const oldGroups = new Map(previous.map((p) => [p.id, p.group]));
    const moved = positions.find((p) => p.group !== oldGroups.get(p.id));
    if (!moved) return;
    const name = groupNameOf(moved);
    setCollapsedGroups((current) => {
      if (!current.has(name)) return current;
      const expanded = removeCollapsedGroup(current, name);
      saveCollapsedGroups(expanded);
      return expanded;
    });
    // 折叠时容器还没有目标行的高度。等展开动画结束再定位，避免长列表滚不到底。
    const frame = requestAnimationFrame(async () => {
      const card = document.getElementById(`mobile-linux-${moved.id}`);
      if (!card) return;
      const group = card.closest('[data-connection-group]');
      const animations = group?.getAnimations?.() ?? [];
      await Promise.allSettled(animations.map((animation) => animation.finished));
      const container = list.current;
      if (!container?.clientHeight || !card.isConnected || previousPositions.current !== positions) return;
      const bounds = container.getBoundingClientRect();
      const rect = card.getBoundingClientRect();
      if (rect.top < bounds.top || rect.bottom > bounds.bottom) {
        card.scrollIntoView({ block: 'center' });
      }
    });
    return () => cancelAnimationFrame(frame);
  }, [positions]);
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

  const openNewForm = () => {
    setEditingConnection(undefined);
    setFormOpen(true);
  };

  const openEditForm = (conn: SavedConnection) => {
    setEditingConnection(conn);
    setFormOpen(true);
  };

  const closeForm = () => {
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
      const group = groups.find((g) => g.name === renamingGroup);
      if (group) await renameMobileGroup(group, trimmed);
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
      className="mono-phone-connections flex h-full min-h-0 flex-col bg-surface-sunken"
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
          <h1 className="text-title font-semibold text-fg">连接</h1>
          <button
            type="button"
            onClick={() => setNewMenu(true)}
            aria-haspopup="dialog"
            className="flex flex-shrink-0 items-center gap-1 rounded-lg bg-indigo-600 px-3 py-1.5 text-caption font-medium text-white active:bg-indigo-500 hit-area"
          >
            <Plus className="h-3.5 w-3.5" />
            新建
          </button>
        </div>
      </header>

      <div ref={list} className="min-h-0 flex-1 overflow-y-auto px-3 py-3">
        {recoverLinux && (
          <button
            type="button"
            className="pressable mb-3 flex w-full items-center gap-3 rounded-xl border border-edge-subtle bg-surface px-3 py-3 text-left disabled:opacity-60"
            disabled={linuxBusy}
            onClick={async () => {
              const store = useLinuxStore.getState();
              if (runtime.canActivate) {
                const status = await store.control({ action: 'activate' });
                if (status?.state === 'ready' && status.environments?.length) return;
              }
              store.show(true);
            }}
          >
            <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-surface-raised text-indigo-400">
              {linuxBusy ? <Loader2 size={20} className="animate-spin" /> : <Smartphone size={20} />}
            </span>
            <span className="min-w-0 flex-1">
              <span className="block text-body font-medium text-fg">本机 Linux</span>
              <span className="block text-meta text-fg-tertiary">{linuxBusy ? '正在连接组件…' : '组件未连接，点击恢复环境列表'}</span>
            </span>
          </button>
        )}
        {/*
          空态与加载态以 `loaded`（是否读回过后端真值）为界，而不是 `loading`：
          启动首帧 store 还是占位的空数组，`loading` 也还没被置真，按 `loading`
          判断会先闪一下「暂无已保存的连接」再跳出真实列表。读回之后的再次刷新
          （列表重新挂载、增删后重拉）不回到转圈，否则零连接的用户每次回到这页
          都会看到空态与转圈来回切。
        */}
        {!loaded && groups.length === 0 && !recoverLinux && !displayError && (
          <div className="load-indicator-delayed flex flex-col items-center justify-center gap-2 py-16 text-fg-tertiary">
            <Loader2 className="h-6 w-6 animate-spin" />
            <span className="text-body">加载连接列表…</span>
          </div>
        )}

        {loaded && groups.length === 0 && !recoverLinux && !displayError && (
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

        {groups.map((group) => {
          const offset = revealSeq;
          revealSeq += group.items.length;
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
                  aria-label={`${isCollapsed ? '展开' : '折叠'} ${group.name}`}
                  aria-expanded={!isCollapsed}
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
                    onClick={() => toggleGroupCollapse(group.name)}
                    aria-expanded={!isCollapsed}
                    className="flex min-w-0 flex-1 items-center gap-2 text-left"
                  >
                    <span className="truncate text-meta font-semibold uppercase tracking-wider text-fg-tertiary">
                      {group.name}
                    </span>
                    <span className="text-meta text-fg-disabled">({group.items.length})</span>
                  </button>
                )}
              </div>

              <div
                data-connection-group
                className={`grid transition-[grid-template-rows] duration-320 ${
                  isCollapsed ? 'grid-rows-[0fr]' : 'grid-rows-[1fr]'
                }`}
                style={{ transitionTimingFunction: 'cubic-bezier(0.32, 0.72, 0, 1)' }}
              >
                <div className="overflow-hidden">
                  <MobileConnectionCards
                    group={group}
                    collapsed={isCollapsed}
                    offset={offset}
                    revealOf={revealOf}
                    connectingId={connectingId}
                    openLinux={openLinux}
                    connect={handleConnect}
                    edit={openEditForm}
                    remove={(conn) => {
                      setDeleteMemories(false);
                      setDeleteConversations(false);
                      setDeleteTarget(conn);
                    }}
                    hostMemoryCount={hostMemoryCount}
                  />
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

      <NewConnectionMenu open={newMenu} close={() => setNewMenu(false)} onSSH={openNewForm} />
      {/* Create / edit connection sheet */}
      <MobileConnectionForm
        open={formOpen}
        connection={editingConnection}
        onSave={addConnection}
        onSaved={() => {
          setLocalError(null);
          closeForm();
        }}
        onCancel={closeForm}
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

      {passwordPrompt}
      {mismatch}
    </div>
  );
}
