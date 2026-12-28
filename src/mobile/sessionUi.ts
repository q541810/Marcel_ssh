import type { LinuxEnvironment } from '@/lib/tauri';
import type { SavedConnection, Session, SessionStatus } from '@/lib/types';
import { formatSessionAddress, sessionHost } from '@/lib/privacy';

export type TerminalPanelMode =
  | 'list'
  | 'terminal'
  | 'connecting'
  | 'error'
  | 'disconnected';

export function shouldShowConnectionList(
  sessions: Record<string, Session>,
  activeSessionId: string | null,
): boolean {
  if (!activeSessionId) return true;
  return sessions[activeSessionId] == null;
}

export function resolveTerminalPanelMode(
  sessions: Record<string, Session>,
  activeSessionId: string | null,
): TerminalPanelMode {
  if (!activeSessionId) return 'list';
  const session = sessions[activeSessionId];
  if (!session) return 'list';
  switch (session.status) {
    case 'connected':
      return 'terminal';
    case 'connecting':
      return 'connecting';
    case 'error':
      return 'error';
    case 'disconnected':
      return 'disconnected';
    default:
      return 'list';
  }
}

/**
 * Keep inactive tab panels mounted for terminal buffer keep-alive.
 * Re-adding the animation class on activation replays the enter animation.
 */
export function panelVisibilityClass(active: boolean): string {
  return active ? 'mobile-panel-enter flex h-full min-h-0 flex-col' : 'hidden';
}

export function canReconnectSession(
  session: Session | null | undefined,
): boolean {
  if (!session?.configId) return false;
  return session.status === 'disconnected' || session.status === 'error';
}

export function sessionStatusLabel(status: SessionStatus): string {
  switch (status) {
    case 'connecting':
      return '连接中…';
    case 'connected':
      return '已连接';
    case 'disconnected':
      return '已断开';
    case 'error':
      return '连接失败';
    default:
      return status;
  }
}

/** 只有保存项仍指向当前目标时，才使用保存项的最新名称。 */
export function resolveSessionDisplayName(
  session: Session | null | undefined,
  connections: readonly SavedConnection[],
  privacyMode: boolean,
): string {
  if (!session) return '';
  return sessionHost(session, connections)?.name?.trim() || formatSessionAddress(session, privacyMode);
}

/** 标签按创建顺序编号；拖动和关闭其它标签不会改变已显示的编号。 */
export interface MobileTabInfo {
  ordinal: number;
  label?: string;
  page?: 'terminal' | 'agent' | 'files';
  dirtyFile?: string;
}
export type SessionDeck = { order: string[]; tabs: Record<string, MobileTabInfo> };

export function reconcileTabs(previous: SessionDeck, sessions: Record<string, Session>): SessionDeck {
  const ids = Object.keys(sessions);
  const replacements = new Map(ids.map((id) => [sessions[id].openingId, id]));
  const order = previous.order
    .map((id) => (sessions[id] ? id : replacements.get(id)))
    .filter((id): id is string => !!id);
  const tabs: SessionDeck['tabs'] = {};
  const taken = new Map<string, Set<number>>();
  const group = (id: string) => sessions[id].configId ?? sessions[id].connectionId;
  for (const id of order) {
    tabs[id] = previous.tabs[id] ?? previous.tabs[sessions[id].openingId ?? ''];
    const key = group(id);
    if (!taken.has(key)) taken.set(key, new Set());
    taken.get(key)!.add(tabs[id].ordinal);
  }
  if (
    order.length === previous.order.length &&
    order.length === ids.length &&
    order.every((id, i) => id === previous.order[i])
  )
    return previous;
  for (const id of ids) {
    if (tabs[id]) continue;
    const key = group(id);
    const numbers = taken.get(key) ?? new Set<number>();
    let ordinal = 1;
    while (numbers.has(ordinal)) ordinal++;
    numbers.add(ordinal);
    taken.set(key, numbers);
    order.push(id);
    tabs[id] = { ordinal };
  }
  return { order, tabs };
}

export function sessionTitle(
  session: Session,
  connections: readonly SavedConnection[],
  tab: MobileTabInfo | undefined,
  privacyMode: boolean,
) {
  if (tab?.label) return tab.label;
  const label = resolveSessionDisplayName(session, connections, privacyMode);
  return tab && tab.ordinal > 1 ? `${label} · ${tab.ordinal}` : label;
}

const labels: Record<LinuxEnvironment['phase'], string> = {
  stopped: '可启动',
  running: '运行中',
  creating: '正在配置 Debian…',
  restoring: '正在恢复…',
  backingUp: '正在导出备份…',
  deleting: '正在删除…',
  stopping: '正在停止…',
  interrupted: '上次运行中断',
  failed: '需要处理',
};
export function environmentStatus(env: LinuxEnvironment) {
  return labels[env.phase] ?? '请检查更新';
}
