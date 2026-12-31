import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import * as memoryApi from '@/lib/memoryApi';
import { getErrorMessage } from '@/lib/errors';
import {
  buildScopeDirectory,
  effectiveInject,
  filterMatches,
  queryMatches,
  sameScope,
  sortForList,
  type MemoryFilter,
  type MemoryItem,
  type MemoryWriteOp,
  type ScopeEntry,
  type ScopeRef,
} from '@/lib/memory';
import { useConnectionStore } from '@/stores/connectionStore';
import { useMemoryStore } from '@/stores/memoryStore';
import { usePluginMemory, type ManagedPlugin } from './usePluginMemory';

const UNDO_VISIBLE_MS = 10_000;

export interface UndoOffer {
  text: string;
  batchId: string;
}

/**
 * 记忆管理页的共享逻辑（桌面 `MemorySection` 与手机 `MobileMemorySection` 共用）：
 * 作用域目录、筛选 + 搜索、删除 / 置顶 / 全文↔仅标题 / 清空作用域，以及删除后的「撤销」。
 *
 * 内置库删除可撤销。插件没有内置日志，删除前单独确认，不能清空内置作用域。
 */
export function useMemoryManager(managed?: ManagedPlugin) {
  const remote = usePluginMemory(managed);
  const { plugin } = remote;
  const builtin = useMemoryStore((s) => managed ? null : s.overview);
  const builtinError = useMemoryStore((s) => managed ? null : s.overviewError);
  const overview = managed ? remote.overview : builtin;
  const loadError = managed ? remote.error : builtinError;
  const pendingFocus = useMemoryStore((s) => s.pendingFocus);
  const connections = useConnectionStore((s) => s.connections);
  const [filter, setFilter] = useState<MemoryFilter>(() => pendingFocus?.scope
    ? { kind: 'scope', ref: pendingFocus.scope } : { kind: 'all' });
  const [query, setQuery] = useState('');
  const [undo, setUndo] = useState<UndoOffer | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<MemoryItem | null>(null);

  // 只有用户打开当前库的管理区后才会挂载。不能把内置概览当作插件读取失败的兜底。
  const requested = useRef(false);
  useEffect(() => {
    if (managed || requested.current) return;
    requested.current = true;
    void useMemoryStore.getState().loadOverview();
  }, [managed]);

  // 别处要求「打开并定位到某个作用域」（连接右键「这台机器的记忆」）：消费一次。
  useEffect(() => {
    if (pendingFocus === undefined) return;
    setFilter(pendingFocus.scope ? { kind: 'scope', ref: pendingFocus.scope } : { kind: 'all' });
    setQuery('');
  }, [pendingFocus]);

  const directory = useMemo(
    () => buildScopeDirectory(overview?.summaries ?? [], connections),
    [overview, connections],
  );

  const items = useMemo(
    () =>
      sortForList(
        (overview?.items ?? []).filter((m) => filterMatches(m, filter, directory) && queryMatches(m, query)),
      ),
    [overview, filter, directory, query],
  );

  // 「新」标记：这次打开看到过的，离开页面时清掉（看的时候还亮着，免得一眼没看清就没了）。
  const seen = useRef(new Set<string>());
  useEffect(() => {
    if (managed) return;
    for (const m of items) if (m.isNew) seen.current.add(m.id);
  }, [managed, items]);
  useEffect(
    () => () => {
      const ids = [...seen.current];
      if (ids.length > 0) void useMemoryStore.getState().markSeen(ids).catch(() => {});
    },
    [],
  );

  useEffect(() => {
    if (!undo) return;
    const timer = setTimeout(() => setUndo(null), UNDO_VISIBLE_MS);
    return () => clearTimeout(timer);
  }, [undo]);

  const run = useCallback(async (fn: () => Promise<void>) => {
    setActionError(null);
    try {
      await fn();
    } catch (e) {
      setActionError(getErrorMessage(e));
    }
  }, []);

  const write = useCallback(async (op: MemoryWriteOp, item: MemoryItem) => {
    if (!plugin) return useMemoryStore.getState().apply([op]);
    await plugin.apply(op, item);
    return [];
  }, [plugin]);

  const deleteItem = useCallback(
    (item: MemoryItem) =>
      run(async () => {
        const [rec] = await write({ op: 'delete', id: item.id, expectedVersion: item.version }, item);
        if (rec) setUndo({ text: `已删除「${item.title}」`, batchId: rec.batchId });
      }),
    [run, write],
  );

  const togglePin = useCallback(
    (item: MemoryItem) =>
      run(async () => {
        await write({ op: 'update', id: item.id, expectedVersion: item.version, pinned: !item.pinned }, item);
      }),
    [run, write],
  );

  /**
   * 全文 ↔ 仅标题：整条进每次请求，还是只带标题、细节由 Agent 按需取。
   * 置顶的和偏好锁死为全文，调用方不要给它们出入口（`injectLocked`）。
   */
  const toggleInject = useCallback(
    (item: MemoryItem) =>
      run(async () => {
        const next = effectiveInject(item) === 'title' ? 'full' : 'title';
        await write({ op: 'update', id: item.id, expectedVersion: item.version, inject: next }, item);
      }),
    [run, write],
  );

  const clearScope = useCallback(
    (entry: ScopeEntry) =>
      run(async () => {
        if (plugin) return;
        const r = await memoryApi.memoryDeleteScope(entry.ref);
        if (r.count > 0) setUndo({ text: `已清空 ${entry.label} 的 ${r.count} 条记忆`, batchId: r.batchId });
      }),
    [run, plugin],
  );

  const undoLast = useCallback(
    () =>
      run(async () => {
        if (!undo || plugin) return;
        await useMemoryStore.getState().revertBatch(undo.batchId);
        setUndo(null);
      }),
    [run, undo, plugin],
  );

  /** 当前筛选落在单个作用域上：整理助手据此「聚焦」、新增据此预选。 */
  const focus: ScopeRef | null = filter.kind === 'scope' ? filter.ref : null;

  /** 当前筛选对应的目录条目（标题 / 清空按钮用）。 */
  const selectedEntry: ScopeEntry | null = useMemo(() => {
    if (filter.kind !== 'scope') return null;
    const all = [directory.global, ...directory.groups, ...directory.hosts, ...directory.orphanHosts, ...directory.orphanGroups];
    return all.find((e) => sameScope(e.ref, filter.ref)) ?? null;
  }, [filter, directory]);

  const mcpCount = useMemo(
    () => (overview?.items ?? []).filter((item) => item.source === 'mcp').length,
    [overview],
  );
  const mcpNewCount = useMemo(
    () => (overview?.items ?? []).filter((item) => item.source === 'mcp' && item.isNew).length,
    [overview],
  );

  return {
    plugin,
    reloading: remote.busy,
    stopReading: remote.stopReading,
    reload: managed ? remote.reload : useMemoryStore.getState().loadOverview,
    loaded: overview !== null,
    loadError,
    directory,
    filter,
    setFilter,
    query,
    setQuery,
    items,
    focus,
    selectedEntry,
    mcpCount,
    mcpNewCount,
    remove: (item: MemoryItem) => plugin ? setDeleting(item) : deleteItem(item),
    deleting,
    cancelDelete: () => setDeleting(null),
    confirmDelete: () => {
      if (deleting && plugin) void deleteItem(deleting);
      setDeleting(null);
    },
    togglePin,
    toggleInject,
    clearScope,
    undo,
    undoLast,
    dismissUndo: () => setUndo(null),
    actionError,
    clearActionError: () => setActionError(null),
  };
}

export type MemoryManager = ReturnType<typeof useMemoryManager>;

export function filterKey(filter: MemoryFilter): string {
  return filter.kind === 'scope' ? `scope:${filter.ref.scope}:${filter.ref.key}` : filter.kind;
}
