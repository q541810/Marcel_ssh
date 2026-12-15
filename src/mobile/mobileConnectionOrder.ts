import { create } from 'zustand';
import {
  groupConnections,
  groupNameOf,
  groupValueOf,
  toOrderEntries,
  type ConnectionGroup,
} from '@/lib/connectionOrder';
import type { LinuxEnvironment } from '@/lib/tauri';
import type { SavedConnection } from '@/lib/types';
import { useConnectionStore } from '@/stores/connectionStore';

// 和折叠状态一样，只是本机的列表布局。只记环境 ID、组名和它排在哪台 SSH 之前。
// SSH 仍以同步回来的顺序为准，锚点消失或移到别组时，环境留在原组末尾。
const storageKey = 'marcel-mobile-linux-positions';
type Position = { id: string; group?: string; beforeId?: string };
export type MobileConnection = { id: string; group?: string } & (
  | { ssh: SavedConnection; env?: never }
  | { env: LinuxEnvironment; ssh?: never }
);
type Group = ConnectionGroup<MobileConnection>;

export function readLinuxPositions(): Position[] {
  try {
    const value = JSON.parse(localStorage.getItem(storageKey) ?? '[]');
    if (Array.isArray(value)) {
      return value.filter(
        (item) =>
          typeof item?.id === 'string' &&
          (item.group === undefined || typeof item.group === 'string') &&
          (item.beforeId === undefined || typeof item.beforeId === 'string'),
      );
    }
  } catch {
    // WebView 存储不可用时仍能在本次使用中调整布局。
  }
  return [];
}

export const useLinuxPositions = create<Position[]>(readLinuxPositions);

function savePositions(next: Position[]) {
  useLinuxPositions.setState(next, true);
  try {
    if (next.length) localStorage.setItem(storageKey, JSON.stringify(next));
    else localStorage.removeItem(storageKey);
  } catch {
    // 同分组折叠状态，保留内存中的调整。
  }
}

/** 只传握手成功后组件给出的完整列表，临时失联时不可清空布局。 */
export function pruneLinuxPositions(environments: LinuxEnvironment[]) {
  const ids = new Set(environments.map((env) => env.id));
  const prev = useLinuxPositions.getState();
  const next = prev.filter((p) => ids.has(p.id));
  if (prev.length !== next.length) savePositions(next);
}

export function setLinuxGroup(id: string, name: string) {
  const positions = useLinuxPositions.getState();
  const group = groupValueOf(groupNameOf({ group: name }));
  if (positions.find((p) => p.id === id)?.group === group) return;
  savePositions([...positions.filter((p) => p.id !== id), { id, group }]);
}

export function mobileConnectionGroups(
  connections: SavedConnection[],
  environments: LinuxEnvironment[],
  positions: Position[],
): Group[] {
  const rows: MobileConnection[] = connections.map((ssh) => ({
    id: ssh.id,
    group: ssh.group,
    ssh,
  }));
  const pending = new Map(environments.map((env) => [env.id, env]));
  const before = new Map<string, MobileConnection[]>();
  const hosts = new Map(connections.map((ssh) => [ssh.id, ssh]));
  for (const pos of positions) {
    const env = pending.get(pos.id);
    if (!env) continue;
    pending.delete(pos.id);
    const item = { id: `linux:${env.id}`, group: pos.group, env };
    const anchor = pos.beforeId && hosts.get(pos.beforeId);
    if (anchor && groupNameOf(anchor) === groupNameOf(item)) {
      const items = before.get(anchor.id) ?? [];
      items.push(item);
      before.set(anchor.id, items);
    } else {
      rows.push(item);
    }
  }
  for (const env of pending.values()) rows.push({ id: `linux:${env.id}`, env });
  return groupConnections(
    before.size ? rows.flatMap((r) => [...(before.get(r.id) ?? []), r]) : rows,
  );
}

function positionsFor(items: MobileConnection[], name: string) {
  const result: Position[] = [];
  let beforeId: string | undefined;
  for (let i = items.length - 1; i >= 0; i--) {
    const { ssh, env } = items[i];
    if (ssh) beforeId = ssh.id;
    else result.push({ id: env.id, group: groupValueOf(name), beforeId });
  }
  return result.reverse();
}

/** 同一组的本机布局随 SSH 乐观更新，写入失败时一起还原。 */
async function commitGroup(
  items: MobileConnection[],
  name: string,
  saveSSH?: () => Promise<boolean>,
) {
  const positions = positionsFor(items, name);
  const prev = useLinuxPositions.getState();
  const ids = new Set(positions.map((p) => p.id));
  // 保留纯本机分组在列表中的先后顺序，组内重排不该把整个组送到末尾。
  const first = prev.findIndex((p) => ids.has(p.id));
  const next = prev.filter((p) => !ids.has(p.id));
  next.splice(first < 0 ? next.length : first, 0, ...positions);
  if (positions.length) savePositions(next);
  if (saveSSH && !(await saveSSH())) {
    if (positions.length && useLinuxPositions.getState() === next) savePositions(prev);
    return false;
  }
  return true;
}

export function renameMobileGroup(group: Group, name: string) {
  const next = groupNameOf({ group: name });
  if (next === group.name) return;
  return commitGroup(
    group.items,
    next,
    group.items.some((item) => item.ssh)
      ? () => useConnectionStore.getState().renameGroup(group.name, groupValueOf(next) ?? '')
      : undefined,
  );
}

export function reorderMobileGroup(group: Group, orderedIds: string[]) {
  const byId = new Map(group.items.map((item) => [item.id, item]));
  const items = orderedIds.map((id) => byId.get(id)).filter((item) => item != null);
  // 长按期间环境可能被移除、服务器可能被同步替换。
  if (items.length !== group.items.length || items.length !== orderedIds.length) return;
  const hosts = items.flatMap((item) => (item.ssh ? [item.ssh] : []));
  const { connections, applyConnectionOrder } = useConnectionStore.getState();
  let index = 0;
  const reordered = connections.map((c) => (groupNameOf(c) === group.name ? hosts[index++] : c));
  if (index !== hosts.length) return;
  // 仅移动环境时不写 SSH 配置。即使原数组交错存放，也只替换当前组占用的槽位。
  const changed = reordered.some((c, i) => c.id !== connections[i].id);
  return commitGroup(
    items,
    group.name,
    changed ? () => applyConnectionOrder(toOrderEntries(reordered)) : undefined,
  );
}
