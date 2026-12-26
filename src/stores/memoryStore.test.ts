import { beforeEach, expect, it, vi } from 'vitest';
import { EVENT_MEMORY_CHANGED } from '@/lib/memory';

const { invoke, listeners } = vi.hoisted(() => ({
  invoke: vi.fn(),
  listeners: new Map<string, (event: { source: string }) => void>(),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@/lib/tauriEvent', () => ({
  subscribeTauriEvent: (name: string, fn: (event: { source: string }) => void) => listeners.set(name, fn),
}));
vi.mock('./taskStore', () => ({}));

const counts = (count: number) => ({
  summaries: [{ scope: 'host', key: 'a', count, newCount: 0 }],
});
const full = { ...counts(1), items: [{ id: 'first', content: '完整正文' }] };
const change = () => listeners.get(EVENT_MEMORY_CHANGED)!({ source: 'user' });

beforeEach(() => {
  vi.resetModules();
  invoke.mockReset();
  listeners.clear();
});

it('计数仅在列表挂载时刷新，条数没变保留引用，不把空 items 当成管理页数据', async () => {
  const { useMemoryStore: store } = await import('./memoryStore');
  invoke.mockResolvedValue({ ...counts(2), items: [] });
  const off = store.getState().watchHostCounts();
  const offSecond = store.getState().watchHostCounts();
  await vi.waitFor(() => expect(store.getState().hostCounts.get('a')).toBe(2));
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(invoke).toHaveBeenCalledWith('memory_overview', { summariesOnly: true });
  const prev = store.getState().hostCounts;
  offSecond();
  await store.getState().refreshFromBackend();
  expect(store.getState().hostCounts).toBe(prev);
  expect(store.getState().overview).toBeNull();
  invoke.mockResolvedValue(counts(3));
  change();
  await vi.waitFor(() => expect(store.getState().hostCounts.get('a')).toBe(3));
  off();
  change();
  await store.getState().refreshFromBackend();
  expect(invoke).toHaveBeenCalledTimes(3);
});

it('计数请求失败也要继续排队的全量加载，同步与本机变更合并且等待到最新正文', async () => {
  const { useMemoryStore: store } = await import('./memoryStore');
  let fail!: (error: Error) => void;
  invoke.mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }))
    .mockResolvedValueOnce(full);
  const off = store.getState().watchHostCounts();
  change();
  const editing = store.getState().loadOverview();
  const sync = store.getState().refreshFromBackend();
  expect(invoke).toHaveBeenCalledTimes(1);
  fail(new Error('首次读取失败'));
  await Promise.all([editing, sync]);
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(invoke).toHaveBeenLastCalledWith('memory_overview');
  expect(store.getState().overview).toEqual(full);
  expect(store.getState().overviewError).toBeNull();
  expect(store.getState().hostCounts.get('a')).toBe(1);
  off();
});

it('计数读取失败保留已有角标，下一次同步重试，最后一条被删后清除角标', async () => {
  const { useMemoryStore: store } = await import('./memoryStore');
  invoke.mockResolvedValueOnce(counts(1))
    .mockRejectedValueOnce(new Error('计数暂时不可用'))
    .mockResolvedValueOnce({ summaries: [] });
  const off = store.getState().watchHostCounts();
  await vi.waitFor(() => expect(store.getState().hostCounts.get('a')).toBe(1));
  await store.getState().refreshFromBackend();
  expect(store.getState().hostCounts.get('a')).toBe(1);
  expect(store.getState().overviewError).toBeNull();
  await store.getState().refreshFromBackend();
  expect(store.getState().hostCounts.size).toBe(0);
  expect(invoke).toHaveBeenCalledTimes(3);
  off();
});

it('管理页请求给新挂载的列表提供计数，重开列表只取计数，不覆盖管理页正文', async () => {
  const { useMemoryStore: store } = await import('./memoryStore');
  invoke.mockResolvedValueOnce(full).mockResolvedValueOnce(counts(2));
  const loading = store.getState().loadOverview();
  const off = store.getState().watchHostCounts();
  await loading;
  expect(invoke).toHaveBeenCalledTimes(1);
  off();
  const leave = store.getState().watchHostCounts();
  await vi.waitFor(() => expect(store.getState().hostCounts.get('a')).toBe(2));
  expect(invoke).toHaveBeenLastCalledWith('memory_overview', { summariesOnly: true });
  expect(store.getState().overview).toEqual(full);
  leave();
});

it('正文失败不阻断列表计数，计数成功不清除管理页的错误，再次加载能恢复', async () => {
  const { useMemoryStore: store } = await import('./memoryStore');
  invoke.mockRejectedValueOnce({ kind: 'Other', message: '正文不可用' })
    .mockResolvedValueOnce(counts(1)).mockResolvedValueOnce(full);
  const loading = store.getState().loadOverview();
  const off = store.getState().watchHostCounts();
  await loading;
  expect(store.getState().hostCounts.get('a')).toBe(1);
  expect(store.getState().overview).toBeNull();
  expect(store.getState().overviewError).toBe('正文不可用');
  await store.getState().loadOverview();
  expect(store.getState().overview).toEqual(full);
  expect(store.getState().overviewError).toBeNull();
  off();
});
