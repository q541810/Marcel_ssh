import { create } from 'zustand';
import { isFinished, laneOf, type StoredTransferItem, type TransferItem, type TransferLane } from '@/lib/transferStatus';

export { isFinished, laneOf } from '@/lib/transferStatus';
export type { StoredTransferItem, TransferItem, TransferKind, TransferLane, TransferStatus } from '@/lib/transferStatus';

const MAX_FINISHED_ITEMS = 50;

interface TransferCenterState {
  items: Record<string, StoredTransferItem>;
  order: string[];

  open: boolean;
  setOpen: (open: boolean) => void;

  /**
   * 面板关闭期间新失败、尚未被用户在传输中心里看过的条目 id
   * （角标数字；对齐 taskStore.unreadCompletedConversations 的范式）。
   * 不变式：unreadErrorIds ⊆ 现存条目。
   */
  unreadErrorIds: string[];

  addItem: (item: TransferItem) => void;
  addItems: (items: readonly TransferItem[]) => StoredTransferItem[];
  failQueued: (ids: readonly string[], text: string, trimBefore?: string) => StoredTransferItem[];
  updateItem: (id: string, patch: Partial<StoredTransferItem>) => void;
  removeItem: (id: string) => void;
  clearFinished: () => void;
}

type QueueState = Pick<TransferCenterState, 'items' | 'order' | 'unreadErrorIds'>;

/** 入队时只保留最近的完成项。调用方已复制 items，可直接删除旧记录。 */
function trimFinished(queue: QueueState, before?: string): QueueState {
  const { items, order, unreadErrorIds } = queue;
  const finished = order.filter((id) => id !== before && isFinished(items[id].status));
  if (finished.length <= MAX_FINISHED_ITEMS) return queue;
  const dropped = new Set(finished.slice(0, finished.length - MAX_FINISHED_ITEMS));
  for (const id of dropped) delete items[id];
  return {
    items,
    order: order.filter((id) => !dropped.has(id)),
    unreadErrorIds: unreadErrorIds.filter((id) => !dropped.has(id)),
  };
}

export const useTransferStore = create<TransferCenterState>((set, get) => ({
  items: {},
  order: [],
  open: false,
  unreadErrorIds: [],

  // 展开传输中心即视为用户看过失败（焦点锁定），未读角标清零
  setOpen: (open) =>
    set((state) =>
      open && state.unreadErrorIds.length > 0
        ? { open, unreadErrorIds: [] }
        : { open },
    ),

  addItem: (item) => {
    get().addItems([item]);
  },

  addItems: (batch) => {
    const added: StoredTransferItem[] = [];
    set((state) => {
      const items = { ...state.items };
      const order = [...state.order];
      for (const item of batch) {
        if (items[item.id]) continue;
        const next: StoredTransferItem = { ...item, status: 'queued' };
        items[item.id] = next;
        order.push(item.id);
        added.push(next);
      }
      if (!added.length) return state;
      return trimFinished({ items, order, unreadErrorIds: state.unreadErrorIds });
    });
    return added;
  },

  // 断连一次处理所有受影响的排队项，保留每个终态供调度器逐条交回完成回调。
  failQueued: (ids, statusText, trimBefore) => {
    const failed: StoredTransferItem[] = [];
    if (!ids.length) return failed;
    set((state) => {
      const items = { ...state.items };
      const unreadErrorIds = state.open ? state.unreadErrorIds : [...state.unreadErrorIds];
      const finishedAt = Date.now();
      for (const id of ids) {
        if (items[id]?.status !== 'queued') continue;
        items[id] = { ...items[id], status: 'error', statusText, finishedAt };
        failed.push(items[id]);
        if (!state.open) unreadErrorIds.push(id);
      }
      if (!failed.length) return state;
      const queue = { items, order: state.order, unreadErrorIds };
      // 逐项入队时立即失败的前几项，在最后一项入队时也会参与裁剪。
      return trimBefore === undefined ? queue : trimFinished(queue, trimBefore);
    });
    return failed;
  },

  updateItem: (id, patch) =>
    set((state) => {
      const current = state.items[id];
      if (!current) return state;
      // 终态不可回退到进行中
      if (
        isFinished(current.status) &&
        patch.status !== undefined &&
        !isFinished(patch.status)
      ) {
        return state;
      }
      const items = { ...state.items, [id]: { ...current, ...patch } };
      // 面板关闭时新落终态的失败计入未读角标（幂等）；面板开着视为用户已见
      if (
        patch.status === 'error' &&
        current.status !== 'error' &&
        !state.open &&
        !state.unreadErrorIds.includes(id)
      ) {
        return { items, unreadErrorIds: [...state.unreadErrorIds, id] };
      }
      return { items };
    }),

  removeItem: (id) =>
    set((state) => {
      if (!state.items[id]) return state;
      const items = { ...state.items };
      delete items[id];
      if (!state.unreadErrorIds.includes(id)) {
        return { items, order: state.order.filter((x) => x !== id) };
      }
      return {
        items,
        order: state.order.filter((x) => x !== id),
        unreadErrorIds: state.unreadErrorIds.filter((x) => x !== id),
      };
    }),

  clearFinished: () =>
    set((state) => {
      const order = state.order.filter((id) => !isFinished(state.items[id].status));
      if (order.length === state.order.length) return state;
      const kept = new Set(order);
      return {
        order,
        items: Object.fromEntries(order.map((id) => [id, state.items[id]])),
        unreadErrorIds: state.unreadErrorIds.filter((id) => kept.has(id)),
      };
    }),
}));

// ---------------------------------------------------------------------------
// Selectors（纯函数，可单测）
// ---------------------------------------------------------------------------

type TransferSnapshot = Pick<TransferCenterState, 'items' | 'order' | 'unreadErrorIds'>;

export function selectByLane(state: TransferSnapshot, lane: TransferLane): StoredTransferItem[] {
  return state.order
    .map((id) => state.items[id])
    .filter((item) => laneOf(item.kind) === lane);
}

/** user 来源的条目（前端双道调度只处理 user；agent 条目由后端互斥调度）。 */
export function selectUserItems(state: TransferSnapshot): StoredTransferItem[] {
  return state.order
    .map((id) => state.items[id])
    .filter((item) => item.source !== 'agent');
}

export function selectActiveOf(state: TransferSnapshot, lane: TransferLane): StoredTransferItem | null {
  return (
    // 只调度 user 条目：agent 条目由后端互斥调度，不占 user lane，
    // 否则会挡住用户面板的传输启动（selectActiveOf 被 pump 用于 lane 占用判断）。
    selectUserItems(state)
      .filter((item) => laneOf(item.kind) === lane)
      .find(
        (item) =>
          (item.status === 'active' || item.status === 'cancelling') &&
          // sysopen 项由后端 sftp-sysopen-state 事件驱动状态，不进 pump 调度，
          // 不能占用 lane（否则会挡住普通 upload/download 任务启动）。
          !item.id.startsWith('sysopen-'),
      ) ?? null
  );
}

export function selectQueuedOf(state: TransferSnapshot, lane: TransferLane): StoredTransferItem[] {
  return selectUserItems(state)
    .filter((item) => laneOf(item.kind) === lane)
    .filter((item) => item.status === 'queued');
}

export function selectBadgeCount(state: TransferSnapshot): number {
  return state.order.filter((id) => !isFinished(state.items[id].status)).length;
}

/** 传输中心入口的未读失败数（红色角标；面板展开即清零） */
export function selectUnreadErrorCount(state: TransferSnapshot): number {
  return state.unreadErrorIds.length;
}
