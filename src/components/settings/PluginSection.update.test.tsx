// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { PluginInstallProgress, PluginInstallResult } from '@/lib/types';
import { PluginSection } from './PluginSection';

const api = vi.hoisted(() => ({
  update: vi.fn(),
  cancel: vi.fn(),
  subscribe: vi.fn(),
  unsubscribe: vi.fn(),
  patch: vi.fn(),
}));

vi.mock('@/lib/tauri', () => ({
  getPluginDir: async () => 'plugins',
  pluginUpdate: api.update,
  pluginInstallCancel: api.cancel,
}));
vi.mock('@/lib/tauriEvent', () => ({ subscribeTauriEventReady: api.subscribe }));
vi.mock('@/hooks/SettingsActionsContext', () => ({ useSettingsActions: () => ({ settings: {} }) }));
vi.mock('@/hooks/useAppVersion', () => ({ useAppVersion: () => '1.0.0' }));
vi.mock('@/plugins/injection', () => ({ getInjectionStatuses: () => [], onStatusChange: () => () => {} }));
vi.mock('@/stores/settingsStore', () => ({ useSettingsStore: {} }));
vi.mock('@/stores/marketPageStore', () => ({ useMarketPageStore: () => vi.fn() }));
vi.mock('@/stores/marketStore', () => ({
  useMarketStore: (select: (state: unknown) => unknown) => select({
    plugins: [{ id: 'sample', version: '2.0.0', repoUrl: 'sample-repo' }],
    sourceUrl: 'mirror',
    fetch: vi.fn(),
  }),
}));
vi.mock('@/stores/pluginStore', async () => {
  const { create } = await import('zustand');
  const item = { id: 'sample', name: 'Sample', version: '1.0.0', views: [], agentTools: [], capabilities: [], injections: [] };
  return {
    usePluginStore: create((set) => ({
      manifests: [item],
      patchManifest: (id: string, patch: { version: string }) => {
        api.patch(id, patch);
        set({ manifests: [{ ...item, ...patch }] });
      },
    })),
  };
});
vi.mock('./PluginConfigModal', () => ({ default: () => null }));
vi.mock('./helpers', () => ({
  Card: ({ children }: { children: ReactNode }) => children,
  SettingItem: ({ children }: { children: ReactNode }) => children,
}));

function pending<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

let host: HTMLDivElement;
let root: Root;
let update: ReturnType<typeof pending<PluginInstallResult>>;
let progress: (payload: PluginInstallProgress) => void;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.resetAllMocks();
  update = pending();
  api.update.mockReturnValue(update.promise);
  api.cancel.mockResolvedValue(undefined);
  api.subscribe.mockImplementation(async (_, fn) => {
    progress = fn;
    return api.unsubscribe;
  });
  const { usePluginStore } = await import('@/stores/pluginStore');
  usePluginStore.getState().patchManifest('sample', { version: '1.0.0' });
  api.patch.mockClear();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => root.render(<PluginSection />));
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

function button(label: string): HTMLButtonElement {
  const btn = Array.from(document.querySelectorAll('button')).filter((el) => el.textContent?.trim() === label).pop();
  if (!btn) throw new Error(`找不到按钮：${label}`);
  return btn;
}

async function start() {
  await act(async () => button('更新').click());
  await act(async () => button('更新').click());
}

it('取消请求失败不会误报取消，提交完成使用后端实际版本', async () => {
  api.cancel.mockRejectedValue(new Error('暂时离线'));
  await start();
  const id = api.update.mock.calls[0][1];
  expect(api.update).toHaveBeenCalledWith('sample-repo', id, 'mirror', 'sample');
  await act(async () => button('取消').click());
  expect(api.cancel).toHaveBeenCalledWith(id);
  expect(document.body.textContent).toContain('取消请求失败');
  expect(document.body.textContent).not.toContain('已取消更新');
  act(() => progress({ installId: id, phase: 'committing', received: 0, total: 0 }));
  expect(document.body.textContent).toContain('正在切换插件版本');
  await act(async () => update.resolve({
    id: 'sample', name: 'Sample', version: '2.1.0', restartRequired: true, warning: '请检查备份目录',
  }));
  expect(api.patch).toHaveBeenCalledWith('sample', { version: '2.1.0' });
  expect(document.body.textContent).toContain('已更新至 v2.1.0');
  expect(document.body.textContent).toContain('请检查备份目录');
  expect(api.unsubscribe).toHaveBeenCalledOnce();
});

it('仅命令返回 Cancelled 才确认取消，旧请求不会改动新一轮的状态', async () => {
  const oldCancel = pending<void>();
  api.cancel.mockReturnValueOnce(oldCancel.promise);
  await start();
  await act(async () => button('取消').click());
  expect(document.body.textContent).toContain('正在等待更新结果');
  await act(async () => update.reject({ kind: 'Cancelled', message: '已取消' }));
  expect(document.body.textContent).toContain('原版本和个人数据未更改');
  await act(async () => button('关闭').click());

  update = pending();
  api.update.mockReturnValue(update.promise);
  await start();
  expect(api.update).toHaveBeenCalledTimes(2);
  await act(async () => oldCancel.reject(new Error('此前的请求')));
  expect(document.body.textContent).not.toContain('此前的请求');
  await act(async () => update.reject({ kind: 'Other', message: '目录“取消”冲突' }));
  expect(document.body.textContent).toContain('更新失败');
  expect(document.body.textContent).toContain('目录“取消”冲突');
  expect(api.patch).not.toHaveBeenCalled();
});

it('注册进度监听期间取消，不会再启动后台任务', async () => {
  const ready = pending<() => void>();
  api.subscribe.mockReturnValue(ready.promise);
  await start();
  await act(async () => button('取消').click());
  await act(async () => ready.resolve(api.unsubscribe));
  expect(api.update).not.toHaveBeenCalled();
  expect(api.cancel).not.toHaveBeenCalled();
  expect(api.unsubscribe).toHaveBeenCalledOnce();
  expect(document.body.textContent).toContain('已取消更新');
});
