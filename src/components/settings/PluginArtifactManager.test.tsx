// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { removePluginArtifact, type PluginArtifact } from '@/lib/pluginArtifacts';
import { deviceStorageUsage, sftpPreviewCleanup, type StorageUsage } from '@/lib/tauri';
import PluginArtifacts from '@/components/agent/PluginArtifacts';
import { StorageSection } from './StorageSection';
import { SearchRegistryProvider } from './helpers';

const { invoke, convertFileSrc } = vi.hoisted(() => ({ invoke: vi.fn(), convertFileSrc: vi.fn() }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke, convertFileSrc,
}));
vi.mock('@/lib/tauri', () => ({ deviceStorageUsage: vi.fn(), sftpPreviewCleanup: vi.fn() }));
vi.mock('@/hooks/usePrivacyMode', () => ({ usePrivacyMode: () => false }));

const file: PluginArtifact = {
  id: '5ab6f2de-753a-4b1c-a0ab-234543678abc', name: '小猫.png',
  size: 2048, kind: 'image', mime: 'image/png',
};
const info = { file, previewPath: `/config/plugin-artifacts/preview/${file.id}.png` };
const usage: StorageUsage = {
  conversations: 0, images: 0, pluginArtifacts: file.size, memory: 0, sync: 0,
  previews: 0, updates: 0, temporary: 0, settings: 0, linux: 0, folders: [], partial: false,
};

let host: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  resetBackHandlers();
  vi.mocked(deviceStorageUsage).mockResolvedValue(usage);
  convertFileSrc.mockReturnValue('asset://localhost/preview.png');
  invoke.mockImplementation(async (name) => {
    if (name === 'plugin_artifact_list') return [file];
    if (name === 'plugin_artifact_info') return info;
  });
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function render(desktop = true, chat = false) {
  await act(async () => root.render(
    <SearchRegistryProvider>
      <StorageSection desktop={desktop} History={() => null} onNavigate={vi.fn()} />
      {chat && <PluginArtifacts ids={[file.id]} />}
    </SearchRegistryProvider>,
  ));
}
function dialog() {
  return document.querySelector<HTMLElement>('[role=dialog]')!;
}
async function click(label: string, scope: ParentNode = document) {
  const target = Array.from(scope.querySelectorAll('button'))
    .find((el) => el.getAttribute('aria-label') === label || el.textContent === label
      || el.querySelector('bdi')?.textContent === label);
  expect(target, label).toBeDefined();
  await act(async () => target!.click());
}

it.each([true, false])('opens a lightweight list, then resolves only the expanded file (desktop %s)', async (desktop) => {
  await render(desktop);
  expect(invoke).not.toHaveBeenCalled();
  await click('管理附件');
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(invoke).toHaveBeenCalledWith('plugin_artifact_list');
  expect(dialog().textContent).toContain('小猫.png');
  expect(convertFileSrc).not.toHaveBeenCalled();
  await click(file.name, dialog());
  expect(invoke).toHaveBeenLastCalledWith('plugin_artifact_info', { id: file.id });
  expect(dialog().querySelector('img')?.src).toBe('asset://localhost/preview.png');
  await click(desktop ? '在文件夹中显示' : '分享', dialog());
  expect(invoke).toHaveBeenLastCalledWith('plugin_artifact_share', { id: file.id });
  await click('另存为', dialog());
  expect(invoke).toHaveBeenLastCalledWith('plugin_artifact_save', { id: file.id });
  await click(file.name, dialog());
  expect(dialog().querySelector('img')).toBeNull();
  if (!desktop) await act(async () => { expect(window.__marcelHandleBack?.()).toBe(true); });
});

it.each([true, false])('removes the file only after confirmation and refreshes storage and chat (desktop %s)', async (desktop) => {
  await render(desktop, true);
  await click('管理附件');
  await click(file.name, dialog());
  expect(document.querySelectorAll('img')).toHaveLength(2);
  await click('删除本机附件 小猫.png', dialog());
  expect(document.querySelectorAll('[role=dialog]')).toHaveLength(2);
  expect(invoke).not.toHaveBeenCalledWith('plugin_artifact_remove', { id: file.id });
  vi.mocked(deviceStorageUsage).mockResolvedValueOnce({ ...usage, pluginArtifacts: 0 });
  await click('确认删除');
  expect(invoke).toHaveBeenLastCalledWith('plugin_artifact_remove', { id: file.id });
  expect(deviceStorageUsage).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain('已使用 0 B');
  expect(host.textContent).toContain('附件已从本机删除');
  expect(document.querySelectorAll('img')).toHaveLength(0);
  expect(dialog().textContent).toContain('本机暂无插件附件');
});

it('can remove an unavailable record from the local listing but never from unverified chat history', async () => {
  invoke.mockRejectedValueOnce({ kind: 'Other', message: '附件不可用' });
  await render(true, true);
  expect(host.textContent).toContain('附件不可用');
  expect(host.querySelector('button[aria-label^="删除本机附件"]')).toBeNull();
  await click('管理附件');
  invoke.mockRejectedValueOnce({ kind: 'Other', message: '附件不可用' });
  await click(file.name, dialog());
  expect(dialog().textContent).not.toContain('另存为');
  await click('删除本机附件 小猫.png', dialog());
  expect(document.body.textContent).toContain('若文件已不存在，只移除本机记录');
  await click('确认删除');
  expect(invoke).toHaveBeenLastCalledWith('plugin_artifact_remove', { id: file.id });
  expect(dialog().textContent).toContain('本机暂无插件附件');
});

it('retries a failed list and searches beyond the first page without reading any files', async () => {
  invoke.mockRejectedValueOnce({ kind: 'Other', message: '读取失败' });
  await render();
  await click('管理附件');
  expect(dialog().querySelector('[role=alert]')?.textContent).toContain('读取失败');
  const descriptors = Array.from({ length: 100 }, (_, i) => ({
    ...file, name: `文件 ${i}.png`, id: `5ab6f2de-753a-4b1c-a0ab-${i.toString().padStart(12, '0')}`,
  }));
  invoke.mockResolvedValueOnce(descriptors);
  await click('重试', dialog());
  const firstCount = dialog().querySelectorAll('li').length;
  expect(firstCount).toBeLessThan(descriptors.length);
  await click('加载更多', dialog());
  expect(dialog().querySelectorAll('li').length).toBeGreaterThan(firstCount);
  const input = dialog().querySelector('input')!;
  input.value = '99.PNG';
  act(() => Simulate.change(input));
  expect(dialog().querySelectorAll('li')).toHaveLength(1);
  expect(dialog().textContent).toContain('文件 99.png');
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(convertFileSrc).not.toHaveBeenCalled();
});

it('ignores stale list and usage replies if the same file was removed elsewhere', async () => {
  let finishUsage!: (value: StorageUsage) => void;
  let finishList!: (value: PluginArtifact[]) => void;
  vi.mocked(deviceStorageUsage)
    .mockReturnValueOnce(new Promise((resolve) => { finishUsage = resolve; }))
    .mockResolvedValueOnce({ ...usage, pluginArtifacts: 0 });
  invoke.mockReturnValueOnce(new Promise<PluginArtifact[]>((resolve) => { finishList = resolve; }));
  await render();
  await click('管理附件');
  expect(dialog().textContent).toContain('正在读取');
  await act(async () => removePluginArtifact(file.id));
  await act(async () => {
    finishList([file]);
    finishUsage(usage);
  });
  expect(host.textContent).toContain('已使用 0 B');
  expect(dialog().textContent).toContain('本机暂无插件附件');
});

it('waits for active preview cleanup before recounting storage after a file removal', async () => {
  let cleaned!: () => void;
  vi.mocked(sftpPreviewCleanup).mockReturnValueOnce(new Promise<void>((resolve) => { cleaned = resolve; }));
  vi.mocked(deviceStorageUsage)
    .mockResolvedValueOnce({ ...usage, previews: 1024 })
    .mockResolvedValueOnce({ ...usage, pluginArtifacts: 0 });
  await render();
  await click('清理预览缓存');
  await act(async () => removePluginArtifact(file.id));
  expect(deviceStorageUsage).toHaveBeenCalledTimes(1);
  await act(async () => { cleaned(); });
  expect(deviceStorageUsage).toHaveBeenCalledTimes(2);
  expect(host.textContent).toContain('预览缓存已清理');
  expect(host.textContent).toContain('已使用 0 B');
});
