import { Bookmark, Ellipsis, Loader2, Pencil, Server, Smartphone, Trash2 } from 'lucide-react';
import RemotePlatformBadge from '@/components/connection/RemotePlatformBadge';
import type { CardReveal } from '@/hooks/useCardReveal';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import type { ConnectionGroup } from '@/lib/connectionOrder';
import { isDebugConnection } from '@/lib/debugServer';
import { formatConnLabel } from '@/lib/privacy';
import type { LinuxEnvironment } from '@/lib/tauri';
import type { SavedConnection } from '@/lib/types';
import { useLinuxStore } from '@/stores/linuxStore';
import { openMemorySettings } from '@/stores/memoryNav';
import { useSessionStore } from '@/stores/sessionStore';
import { reorderMobileGroup, type MobileConnection } from './mobileConnectionOrder';
import { useMobileSessions } from './mobileSessions';
import { environmentStatus } from './sessionUi';
import { useLongPressDrag } from './useLongPressDrag';

interface Props {
  group: ConnectionGroup<MobileConnection>;
  collapsed: boolean;
  offset: number;
  revealOf: (id: string, index: number) => CardReveal;
  connectingId: string | null;
  openLinux: (env: LinuxEnvironment) => void;
  connect: (conn: SavedConnection) => void;
  edit: (conn: SavedConnection) => void;
  remove: (conn: SavedConnection) => void;
  hostMemoryCount: (id: string) => number;
}

const action =
  'pressable flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-soft';

export default function MobileConnectionCards({
  group,
  collapsed,
  offset,
  revealOf,
  connectingId,
  openLinux,
  connect,
  edit,
  remove,
  hostMemoryCount,
}: Props) {
  const privacyMode = usePrivacyMode();
  const sessions = useSessionStore((s) => s.sessions);
  const show = useMobileSessions((s) => s.show);
  const manage = useLinuxStore((s) => s.show);
  const linuxReady = useLinuxStore((s) => s.runtime?.state === 'ready' && !!s.runtime.environments);
  // 每组只量自己的卡片，折叠的其他分组不会占用拖动槽位。
  const drag = useLongPressDrag({
    orderedIds: group.items.map((item) => item.id),
    onCommit: (ids) => void reorderMobileGroup(group, ids),
  });

  return (
    <ul
      className={`flex flex-col gap-2 transition-[transform,opacity] duration-200 ${collapsed ? '-translate-y-1 opacity-0' : 'translate-y-0 opacity-100'}`}
      style={{
        transitionTimingFunction: 'cubic-bezier(0.32, 0.72, 0, 1)',
        transitionDelay: collapsed ? '0ms' : '50ms',
      }}
    >
      {group.items.map(({ id, ssh, env }, index) => {
        const dragging = drag.draggingId === id;
        const reveal = revealOf(id, offset + index);
        const Icon = connectingId === id ? Loader2 : env ? Smartphone : Server;
        const address = ssh && formatConnLabel(ssh.username, ssh.host, ssh.port, privacyMode);
        const openCount = Object.values(sessions ?? {}).filter((session) =>
          env ? session.linuxId === env.id : session.configId === id,
        ).length;
        const memories = ssh ? hostMemoryCount(id) : 0;
        return (
          <li
            key={id}
            id={env ? `mobile-linux-${env.id}` : undefined}
            ref={drag.registerItem(id)}
            onTouchStart={drag.onTouchStart(id)}
            onTouchMove={drag.onTouchMovePending}
            onTouchEnd={drag.onTouchEndPending}
            onTouchCancel={drag.onTouchEndPending}
            style={{ transform: drag.translateFor(id), ...reveal.style }}
            className={`${dragging ? 'relative z-10 shadow-raised shadow-black/40' : `transition-transform ${drag.isDragging ? 'duration-150' : ''}`} ${reveal.className}`}
          >
            <div className="mono-connection-row flex w-full items-center rounded-xl border border-edge-subtle bg-surface pr-1">
              <button
                type="button"
                disabled={connectingId != null}
                onClick={() => {
                  if (drag.shouldSuppressClick()) return;
                  if (env) openLinux(env);
                  else if (openCount && !isDebugConnection(id)) show({ connection: id });
                  else connect(ssh);
                }}
                className="pressable flex min-w-0 flex-1 items-center gap-3 rounded-l-xl px-3 py-3 text-left disabled:opacity-60"
              >
                <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-surface-raised text-indigo-400">
                  <Icon size={20} className={connectingId === id ? 'animate-spin' : undefined} />
                </div>
                <div className="min-w-0 flex-1">
                  <div className="flex min-w-0 items-center gap-1.5">
                    <div className="min-w-0 flex-1 truncate text-body font-medium text-fg">
                      {env ? env.name : ssh.name || address}
                    </div>
                    {openCount > 0 && (
                      <span className="shrink-0 text-caption text-indigo-400">
                        已打开 {openCount}
                      </span>
                    )}
                    {ssh && <RemotePlatformBadge compact platform={ssh.remotePlatform} />}
                  </div>
                  <div className="truncate text-meta text-fg-tertiary">
                    {env ? `本机 Linux · ${linuxReady ? (env.phase === 'stopped' ? '已停止 · 点击启动' : environmentStatus(env)) : '组件未连接'}` : address}
                  </div>
                </div>
              </button>
              {env ? (
                <button
                  type="button"
                  data-nodrag
                  className={`hit-area mr-1 ${action}`}
                  aria-label={`管理 ${env.name}`}
                  onClick={() => manage(true, env.id)}
                >
                  <Ellipsis size={18} />
                </button>
              ) : (
                <>
                  {memories > 0 && (
                    <button
                      type="button"
                      data-nodrag
                      className={action}
                      onClick={() => openMemorySettings({ scope: 'host', key: id }, 'builtin')}
                      aria-label={`${ssh.name} 的内置记忆（${memories} 条）`}
                    >
                      <Bookmark size={16} />
                    </button>
                  )}
                  {!isDebugConnection(id) && (
                    <button
                      type="button"
                      data-nodrag
                      className={action}
                      onClick={() => edit(ssh)}
                      aria-label={`编辑 ${ssh.name}`}
                    >
                      <Pencil size={16} />
                    </button>
                  )}
                  <button
                    type="button"
                    data-nodrag
                    className="pressable flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-fg-tertiary active:bg-state-soft active:text-red-400"
                    onClick={() => remove(ssh)}
                    aria-label={`删除 ${ssh.name}`}
                  >
                    <Trash2 size={16} />
                  </button>
                </>
              )}
            </div>
          </li>
        );
      })}
    </ul>
  );
}
