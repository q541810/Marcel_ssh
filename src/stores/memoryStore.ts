import { create } from 'zustand';
import * as memoryApi from '@/lib/memoryApi';
import { getErrorMessage } from '@/lib/errors';
import { subscribeTauriEvent } from '@/lib/tauriEvent';
import {
  EVENT_MEMORY_CHANGED,
  EVENT_MEMORY_REFLECTION,
  type MemoryChangedEvent,
  type MemoryOpRecord,
  type MemoryOverview,
  type MemoryWriteOp,
  type ReflectionEvent,
  type ReflectionNote,
  type ScopeRef,
  type ScopeSummary,
} from '@/lib/memory';
import { useTaskStore } from './taskStore';

/**
 * 长期记忆的前端缓存：管理页的全量列表、各会话的复盘提示行、对话里记忆卡片对应
 * 那一批操作的当前状态（撤销过没有）。
 *
 * 真相在后端：任何写入之后都靠 `memory-changed` 事件统一重拉，前端不做乐观拼接 ——
 * 撤销、整理助手、agent、复盘都可能同时改同一条，自己拼必然漂。
 */
interface MemoryState {
  overview: MemoryOverview | null;
  overviewError: string | null;
  hostCounts: ReadonlyMap<string, number>;
  watchHostCounts: () => () => void;
  /** 每次后端说「记忆变了」就 +1：Agent 面板的「记忆 N」等据此重取。 */
  revision: number;
  /** 会话 → 复盘提示行（加载过的会话才有键）。 */
  notes: Record<string, ReflectionNote[]>;
  /** batch → 这一批的操作记录（对话里的记忆卡片据此显示「已撤销」）。 */
  batches: Record<string, MemoryOpRecord[]>;
  /**
   * 别处要求「打开记忆管理页并定位到某个作用域」（连接右键「这台机器的记忆」）。
   * 管理页挂载 / 收到后消费一次就清空；`undefined` = 没有待处理的跳转。
   */
  pendingFocus?: { scope?: ScopeRef; builtin: boolean };
  setPendingFocus: (focus: MemoryState['pendingFocus']) => void;

  init: () => void;
  /**
   * 别的设备改过记忆库之后（跨设备同步落地）从后端重读一遍。
   *
   * 与 `memory-changed` 事件的区别：那是**本机**改动，事件里还带着改的是哪个会话；
   * 同步落地不知道（也不该猜）本机界面上哪些地方要跟着变，所以统一走这条「全部重读」。
   * 没打开过记忆管理页（`overviewWanted` 为假）就不去付那份查询的钱。
   */
  refreshFromBackend: () => Promise<void>;
  loadOverview: () => Promise<void>;
  loadNotes: (conversationId: string) => Promise<void>;
  loadBatch: (batchId: string) => Promise<void>;
  apply: (ops: MemoryWriteOp[]) => Promise<MemoryOpRecord[]>;
  revertOp: (opId: number) => Promise<MemoryOpRecord>;
  revertBatch: (batchId: string) => Promise<MemoryOpRecord[]>;
  markSeen: (ids: string[]) => Promise<void>;
}

let subscribed = false;
let overviewWanted = false;
let hostCountWatchers = 0;
type OverviewRead = 'counts' | 'full';
let overviewInflight: Promise<void> | null = null;
let queuedRead: OverviewRead | null = null;

/** 列表只关心主机条数。编辑正文、标为已读、刷新空库都不必重画所有连接。 */
function hostCountsOf(previous: ReadonlyMap<string, number>, summaries: ScopeSummary[]) {
  const counts = new Map<string, number>();
  for (const entry of summaries) {
    if (entry.scope === 'host') counts.set(entry.key, entry.count);
  }
  if (previous.size !== counts.size) return counts;
  for (const [id, count] of counts) if (previous.get(id) !== count) return counts;
  return previous;
}

/** 两种读取串行合并。请求途中有写入要再读一轮，即使前一轮失败也不能漏掉管理页的全文请求。 */
function readOverview(kind: OverviewRead): Promise<void> {
  if (overviewInflight) {
    if (queuedRead !== 'full') queuedRead = kind;
    return overviewInflight;
  }
  overviewInflight = (async () => {
    try {
      do {
        queuedRead = null;
        try {
          const overview = kind === 'full' ? await memoryApi.memoryOverview() : null;
          const summaries = overview ? overview.summaries : await memoryApi.memorySummaries();
          useMemoryStore.setState((state) => {
            const hostCounts = hostCountsOf(state.hostCounts, summaries);
            if (overview) return { overview, overviewError: null, hostCounts };
            return hostCounts === state.hostCounts ? state : { hostCounts };
          });
        } catch (e) {
          // 计数失败保留上次的角标，重新打开列表或收到变更时重试，不影响管理页。
          if (kind === 'full') {
            useMemoryStore.setState({ overviewError: getErrorMessage(e) });
            if (hostCountWatchers && !queuedRead) queuedRead = 'counts';
          }
        }
        if (queuedRead) kind = queuedRead;
      } while (queuedRead);
    } finally {
      overviewInflight = null;
    }
  })();
  return overviewInflight;
}

function refreshOverview() {
  if (overviewWanted) return readOverview('full');
  if (hostCountWatchers > 0 || overviewInflight) return readOverview('counts');
}

function refreshAfterChange(get: () => MemoryState, conversationId: string | null) {
  const state = get();
  void refreshOverview();
  // 撤销会改提示行里的「已撤销」状态；只重拉加载过的会话。
  const convs = conversationId ? [conversationId] : Object.keys(state.notes);
  for (const id of convs) if (state.notes[id]) void state.loadNotes(id);
  for (const batchId of Object.keys(state.batches)) void state.loadBatch(batchId);
}

export const useMemoryStore = create<MemoryState>((set, get) => ({
  overview: null,
  overviewError: null,
  hostCounts: new Map(),
  watchHostCounts: () => {
    get().init();
    hostCountWatchers++;
    // 已经在读的完整概览也会填充计数。StrictMode 重挂载不多排一轮。
    if (hostCountWatchers === 1 && !overviewInflight) void readOverview('counts');
    return () => { hostCountWatchers--; };
  },
  revision: 0,
  notes: {},
  batches: {},
  pendingFocus: undefined,
  setPendingFocus: (focus) => set({ pendingFocus: focus }),

  init: () => {
    if (subscribed) return;
    subscribed = true;
    subscribeTauriEvent<MemoryChangedEvent>(EVENT_MEMORY_CHANGED, (ev) => {
      set((s) => ({ revision: s.revision + 1 }));
      // 撤销 / 管理页的改动可能动到任何会话的提示行，conversationId 只在 agent / 复盘
      // 写入时有值；用户发起的一律全量刷新加载过的会话。
      refreshAfterChange(get, ev.source === 'agent' || ev.source === 'reflection' ? ev.conversationId : null);
    });
    subscribeTauriEvent<ReflectionEvent>(EVENT_MEMORY_REFLECTION, (ev) => {
      const note = ev.note;
      if (note) {
        set((s) => {
          const list = s.notes[ev.conversationId] ?? [];
          if (list.some((n) => n.id === note.id)) return s;
          return { notes: { ...s.notes, [ev.conversationId]: [...list, note] } };
        });
      }
      // 复盘花掉的 token 已记进会话用量：把新读数交给用量面板（后端口径，前端不累加）。
      if (ev.usage) useTaskStore.getState().applySideUsage(ev.conversationId, ev.usage);
    });
  },

  refreshFromBackend: async () => {
    // revision +1：对话头部的「记忆 N」、注入记忆清单都靠它重取（与 memory-changed 同一口径）。
    set((s) => ({ revision: s.revision + 1 }));
    const state = get();
    const pending: Promise<void>[] = [];
    const refresh = refreshOverview();
    if (refresh) pending.push(refresh);
    // 只重拉已经加载过的会话提示行，不替没打开过的会话预取。
    for (const id of Object.keys(state.notes)) pending.push(state.loadNotes(id));
    for (const batchId of Object.keys(state.batches)) pending.push(state.loadBatch(batchId));
    await Promise.all(pending);
  },

  loadOverview: async () => {
    get().init();
    overviewWanted = true;
    return readOverview('full');
  },

  loadNotes: async (conversationId) => {
    get().init();
    try {
      const notes = await memoryApi.memoryReflectionNotes(conversationId);
      set((s) => ({ notes: { ...s.notes, [conversationId]: notes } }));
    } catch {
      // 提示行只是附加信息：取不到就不显示，不打断对话。
      set((s) => (s.notes[conversationId] ? s : { notes: { ...s.notes, [conversationId]: [] } }));
    }
  },

  loadBatch: async (batchId) => {
    get().init();
    try {
      const ops = await memoryApi.memoryBatchOps(batchId);
      set((s) => ({ batches: { ...s.batches, [batchId]: ops } }));
    } catch {
      /* 卡片退回「不知道撤销过没有」：照常显示撤销按钮，后端会拒绝重复撤销 */
    }
  },

  apply: async (ops) => {
    get().init();
    return memoryApi.memoryApply(ops);
  },

  revertOp: async (opId) => {
    get().init();
    return memoryApi.memoryRevertOp(opId);
  },

  revertBatch: async (batchId) => {
    get().init();
    return memoryApi.memoryRevertBatch(batchId);
  },

  markSeen: async (ids) => {
    if (ids.length === 0) return;
    await memoryApi.memoryMarkSeen(ids);
    set((s) => {
      if (!s.overview) return s;
      const seen = new Set(ids);
      const items = s.overview.items.map((m) => (seen.has(m.id) ? { ...m, isNew: false } : m));
      const fresh = new Map<string, number>();
      for (const m of items) {
        if (!m.isNew) continue;
        const k = `${m.scope}:${m.scopeKey}`;
        fresh.set(k, (fresh.get(k) ?? 0) + 1);
      }
      const summaries = s.overview.summaries.map((sum) => ({
        ...sum,
        newCount: fresh.get(`${sum.scope}:${sum.key}`) ?? 0,
      }));
      return { overview: { items, summaries } };
    });
  },
}));
