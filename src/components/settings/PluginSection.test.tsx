// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import Modal from '@/components/ui/Modal';
import Select from '@/components/ui/Select';
import MobileSheet from '@/mobile/ui/MobileSheet';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import type { InstalledPlugin, PluginManifest, PluginResult } from '@/lib/localPlugins';
import { PluginSection } from './PluginSection';
import { SearchRegistryProvider, useSearchRegistry } from './helpers';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const manifest: PluginManifest = {
  formatVersion: 1,
  id: 'demo.text',
  name: '本机示例',
  description: '测试回显',
  version: '1.0.0',
  api: '^2.0',
  app: null,
  runtime: 'wasm32-wasip1',
  platforms: ['windows', 'android'],
  permissions: { required: [], optional: ['host.info', 'future.read'] },
  actions: [
    { id: 'echo', name: '回显', op: 1 },
    { id: 'read', name: '读取信息', op: 2 },
  ],
  bufferBytes: 8,
  moduleSha256: 'a'.repeat(64),
};
const plugin: InstalledPlugin = {
  manifest,
  digest: 'b'.repeat(64),
  revision: 'r1',
  enabled: true,
  grants: [],
  needsRegrant: false,
  problem: null,
  previous: null,
};
const ipc = vi.mocked(invoke);
const pick = vi.mocked(open);
let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

function SearchProbe() {
  const { items } = useSearchRegistry();
  return <output>{items.flatMap((item) => item.keywords ?? []).join(',')}</output>;
}

async function render({ mobile = false, active = true } = {}) {
  await act(async () => {
    root.render(
      <SearchRegistryProvider>
        <PluginSection
          active={active}
          desktop={!mobile}
          Sheet={mobile ? MobileSheet : Modal}
          Picker={mobile ? MobileSelect : Select}
        />
        <SearchProbe />
      </SearchRegistryProvider>,
    );
  });
}

function button(text: string) {
  return Array.from(document.querySelectorAll('button'))
    .find((node) => node.textContent === text);
}

async function click(text: string) {
  const el = button(text);
  expect(el, text).toBeDefined();
  await act(async () => { el!.click(); });
}

async function input(text: string) {
  const el = document.querySelector('textarea')!;
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(el, text);
    el.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

describe('本机插件设置', () => {
  it('桌面搜索可发现本机插件，分区隐藏时不读列表，取消选文件不发起校验', async () => {
    await render({ active: false });
    expect(host.querySelector('output')!.textContent).toContain('本机插件');
    expect(ipc).not.toHaveBeenCalled();
    ipc.mockResolvedValueOnce([]);
    await render();
    pick.mockResolvedValueOnce(null);
    await click('导入插件');
    expect(pick).toHaveBeenCalledWith(expect.objectContaining({
      filters: [{ name: 'Marcel 插件', extensions: ['marcel-plugin', 'zip'] }],
    }));
    expect(ipc.mock.calls).toEqual([['plugin_list']]);
    expect(document.querySelector('[role=dialog]')).toBeNull();
  });

  it('手机原样传递 content URI，用户核对摘要和授权前不执行安装', async () => {
    const path = 'content://com.example.provider/document/file%3A1';
    pick.mockResolvedValueOnce(path);
    ipc.mockResolvedValueOnce([]).mockResolvedValueOnce({
      manifest, digest: plugin.digest, current: null, downgrade: false,
    });
    await render({ mobile: true });
    await click('导入插件');
    expect(pick.mock.calls[0][0]?.filters).toBeUndefined();
    expect(ipc.mock.calls).toEqual([
      ['plugin_list'], ['plugin_inspect', { path, requestId: expect.any(String) }],
    ]);
    const sheet = document.querySelector('[role=dialog]')!;
    expect(sheet.textContent).toContain('未经签名验证');
    expect(sheet.querySelector('details')?.textContent).toContain('可用操作 回显、读取信息');
    expect(sheet.textContent).toContain(plugin.digest);
    expect(sheet.textContent).toContain('当前版本不支持');
    expect(sheet.querySelectorAll('[role=switch]')).toHaveLength(1);
    const toggle = sheet.querySelector<HTMLButtonElement>('[role=switch]')!;
    expect(toggle.getAttribute('aria-checked')).toBe('false');
    await act(async () => toggle.click());
    ipc.mockResolvedValueOnce({ ...plugin, grants: ['host.info'] });
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', {
      path, digest: plugin.digest, expectedRevision: null,
      grants: ['host.info'], requestId: expect.any(String),
    });
    expect(host.textContent).toContain('已安装并启用');
    expect(button('试运行')).toBeDefined();
  });

  it('替换时标明降级，不继承权限。确认前文件变化则刷新并保留原插件', async () => {
    const current = { ...plugin, grants: ['host.info'] };
    const older = { ...manifest, version: '1.0.0-beta.1' };
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce({
      manifest: older, digest: 'aa', current, downgrade: true,
    }).mockRejectedValueOnce({ kind: 'PluginConflict', message: '文件已变化，请重新选择' })
      .mockResolvedValueOnce([current]);
    pick.mockResolvedValueOnce('demo.zip');
    await render();
    await click('导入插件');
    expect(document.body.textContent).toContain('将降级');
    expect(document.body.textContent).toContain('1.0.0 → 1.0.0-beta.1');
    await click('替换并启用');
    expect(ipc.mock.calls[2]).toEqual(['plugin_install', {
      path: 'demo.zip', digest: 'aa', expectedRevision: 'r1',
      grants: [], requestId: expect.any(String),
    }]);
    expect(ipc).toHaveBeenLastCalledWith('plugin_list');
    expect(host.textContent).toContain('文件已变化，请重新选择');
    expect(host.textContent).toContain('1.0.0');
    expect(button('试运行')).toBeDefined();
  });

  it('文件选择期间离开页面，返回的路径不会交给宿主', async () => {
    const selection = deferred<string>();
    pick.mockReturnValueOnce(selection.promise);
    ipc.mockResolvedValueOnce([]);
    await render();
    await click('导入插件');
    await render({ active: false });
    await act(async () => selection.resolve('demo.zip'));
    expect(ipc.mock.calls).toEqual([['plugin_list']]);
  });

  it('可以取消检查并重试，隐藏分区会取消重试中的检查，迟到的响应不会弹窗', async () => {
    const first = deferred<unknown>();
    const second = deferred<unknown>();
    pick.mockResolvedValue('demo.zip');
    ipc.mockResolvedValueOnce([])
      .mockReturnValueOnce(first.promise)
      .mockResolvedValueOnce(true)
      .mockReturnValueOnce(second.promise)
      .mockResolvedValueOnce(true);
    await render();
    await click('导入插件');
    const id = (ipc.mock.calls[1][1] as { requestId: string }).requestId;
    await click('取消检查');
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: id });
    await act(async () => first.reject({ kind: 'Cancelled', message: '用户取消' }));
    expect(host.textContent).toContain('已取消');
    await click('导入插件');
    const nextId = (ipc.mock.calls[3][1] as { requestId: string }).requestId;
    expect(nextId).not.toBe(id);
    await render({ active: false });
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: nextId });
    ipc.mockResolvedValueOnce([]);
    await render();
    await act(async () => second.resolve({ manifest, digest: 'x', current: null, downgrade: false }));
    expect(document.querySelector('[role=dialog]')).toBeNull();
  });

  it('手机进入确认页时回到内容顶部，勾选权限时保持位置', async () => {
    ipc.mockResolvedValueOnce([{ ...plugin, previous: { ...manifest, version: '0.9.0' } }]);
    await render({ mobile: true });
    await click('管理');
    const content = document.querySelector('[role=dialog] fieldset')!.parentElement!;
    const scroll = vi.fn();
    content.scrollIntoView = scroll;
    const toggle = () => act(async () => document.querySelector<HTMLButtonElement>('[role=switch]')!.click());
    await toggle();
    expect(scroll).not.toHaveBeenCalled();
    await click('回退版本');
    expect(scroll).toHaveBeenCalledWith({ block: 'start' });
    await toggle();
    await click('取消');
    expect(scroll).toHaveBeenCalledTimes(1);
    await click('卸载');
    expect(scroll).toHaveBeenCalledTimes(2);
  });

  it('旧版本回退按目标清单重新展示必需权限，卸载须二次确认', async () => {
    const previous = {
      ...manifest, version: '0.9.0',
      permissions: { required: ['host.info'], optional: [] },
    };
    ipc.mockResolvedValueOnce([{ ...plugin, previous, problem: '接口版本不兼容' }]);
    await render();
    expect(button('试运行')).toBeUndefined();
    expect(host.textContent).toContain('接口版本不兼容');
    await click('管理');
    await click('回退版本');
    expect(document.body.textContent).toContain('必需');
    expect(document.querySelector('[role=switch]')).toBeNull();
    ipc.mockResolvedValueOnce({ ...plugin, manifest: previous, revision: 'r2', grants: ['host.info'] });
    await click('回退并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', {
      id: manifest.id, revision: 'r1', change: 'rollback', grants: ['host.info'], requestId: expect.any(String),
    });
    expect(host.textContent).toContain('已回退并启用');
    await click('管理');
    await click('卸载');
    expect(ipc).toHaveBeenCalledTimes(2);
    await click('取消');
    await click('卸载');
    ipc.mockResolvedValueOnce(null);
    await click('确认卸载');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', {
      id: manifest.id, revision: 'r2', change: 'remove', grants: [], requestId: expect.any(String),
    });
    expect(host.textContent).toContain('已卸载');
    expect(button('试运行')).toBeUndefined();
  });

  it('无附加权限时明确说明，取消回退不会把旧版本的权限套用到当前包', async () => {
    const blank = { ...manifest, permissions: { required: [], optional: [] } };
    const previous = { ...manifest, permissions: { required: ['host.info'], optional: [] } };
    ipc.mockResolvedValueOnce([{ ...plugin, manifest: blank, previous, enabled: false }])
      .mockResolvedValueOnce({ ...plugin, manifest: blank, previous, revision: 'r2' });
    await render({ mobile: true });
    await click('启用与管理');
    expect(document.body.textContent).toContain('无需额外权限');
    await click('回退版本');
    expect(document.body.textContent).toContain('必需');
    await click('取消');
    await click('启用插件');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', {
      id: manifest.id, revision: 'r1', change: 'enable', grants: [], requestId: expect.any(String),
    });
  });

  it('安装已提交与取消相遇时以最终安装结果为准', async () => {
    const install = deferred<InstalledPlugin>();
    pick.mockResolvedValueOnce('demo.zip');
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest, digest: plugin.digest, current: null, downgrade: false })
      .mockReturnValueOnce(install.promise).mockResolvedValueOnce(false);
    await render();
    await click('导入插件');
    await click('安装并启用');
    await click('取消操作');
    expect(button('试运行')).toBeUndefined();
    await act(async () => install.resolve(plugin));
    expect(button('试运行')).toBeDefined();
    expect(host.textContent).toContain('已安装并启用');
  });

  it('只有授权信息需要修复时可重新授权，默认仅勾选必需权限', async () => {
    const required = { ...manifest, permissions: { required: ['host.info'], optional: [] } };
    ipc.mockResolvedValueOnce([{
      ...plugin, manifest: required, problem: '授权记录无法读取', needsRegrant: true,
    }]).mockResolvedValueOnce({
      ...plugin, manifest: required, revision: 'r2', grants: ['host.info'],
    });
    await render();
    expect(button('试运行')).toBeUndefined();
    await click('重新授权');
    expect(document.body.textContent).toContain('必需');
    await click('授权并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', {
      id: manifest.id, revision: 'r1', change: 'enable', grants: ['host.info'], requestId: expect.any(String),
    });
    expect(button('试运行')).toBeDefined();
    expect(host.textContent).not.toContain('授权记录无法读取');
  });

  it('停用后撤权，再启用不默认选可选权限，修改权限使用新版本凭据', async () => {
    ipc.mockResolvedValueOnce([{ ...plugin, grants: ['host.info'] }])
      .mockResolvedValueOnce({ ...plugin, enabled: false, revision: 'r2' })
      .mockResolvedValueOnce({ ...plugin, revision: 'r3' })
      .mockResolvedValueOnce({ ...plugin, revision: 'r4', grants: ['host.info'] });
    await render();
    await click('管理');
    await click('停用插件');
    expect(button('试运行')).toBeUndefined();
    await click('启用与管理');
    await click('启用插件');
    await click('管理');
    await act(async () => document.querySelector<HTMLButtonElement>('[role=switch]')!.click());
    expect(document.body.textContent).toContain('保存权限或停用都会清除当前插件的临时状态');
    await click('保存权限');
    expect(ipc.mock.calls.slice(1).map((c) => c[1])).toEqual([
      expect.objectContaining({ change: 'disable', revision: 'r1', grants: [] }),
      expect.objectContaining({ change: 'enable', revision: 'r2', grants: [] }),
      expect.objectContaining({ change: 'enable', revision: 'r3', grants: ['host.info'] }),
    ]);
  });

  it('手机选择操作只传 ID，按 UTF-8 字节判断输入，结果按纯文本展示', async () => {
    ipc.mockResolvedValueOnce([plugin]).mockResolvedValueOnce({
      output: '<img src="x">', elapsedMs: 0.23, memoryBytes: 65536,
    });
    await render({ mobile: true });
    await click('试运行');
    await click('回显');
    await click('读取信息');
    await input('中文🙂');
    expect(button('运行')!.disabled).toBe(true);
    await input('中文');
    await click('运行');
    expect(ipc).toHaveBeenLastCalledWith('plugin_run', {
      id: manifest.id, action: 'read', revision: 'r1', input: '中文', requestId: expect.any(String),
    });
    expect(document.querySelector('pre')!.textContent).toBe('<img src="x">');
    expect(document.querySelector('img')).toBeNull();
    expect(document.body.textContent).toContain('0.23 ms');
    expect(document.body.textContent).toContain('64.0 KB');
    await input('修改');
    expect(document.querySelector('pre')).toBeNull();
    await act(async () => { window.__marcelHandleBack!(); });
    expect(button('试运行')!.disabled).toBe(false);
  });

  it('用户取消只发一次，等原请求收尾，保留输入且能再次运行', async () => {
    const run = deferred<PluginResult>();
    ipc.mockResolvedValueOnce([plugin]).mockReturnValueOnce(run.promise).mockResolvedValueOnce(true);
    await render();
    await click('试运行');
    await input('demo');
    await click('运行');
    const id = (ipc.mock.calls[1][1] as { requestId: string }).requestId;
    await click('取消操作');
    await click('取消操作');
    expect(ipc).toHaveBeenCalledTimes(3);
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: id });
    expect(document.body.textContent).toContain('正在取消');
    await act(async () => { run.reject({ kind: 'Cancelled', message: '已取消请求' }); });
    expect(document.body.textContent).toContain('已取消');
    expect(document.querySelector('textarea')!.value).toBe('demo');
    ipc.mockResolvedValueOnce({ output: 'OK', elapsedMs: 2, memoryBytes: 100 });
    await click('运行');
    expect((ipc.mock.calls[3][1] as { requestId: string }).requestId).not.toBe(id);
    expect(document.querySelector('pre')!.textContent).toBe('OK');
  });

  it('离开设置页时取消在途请求，迟到的结果不能覆盖新界面', async () => {
    const run = deferred<PluginResult>();
    ipc.mockResolvedValueOnce([plugin]).mockReturnValueOnce(run.promise).mockResolvedValueOnce(true);
    await render();
    await click('试运行');
    await click('运行');
    await render({ active: false });
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: expect.any(String) });
    ipc.mockResolvedValueOnce([]);
    await render();
    await act(async () => { run.resolve({ output: '过期结果', elapsedMs: 1, memoryBytes: 2 }); });
    expect(document.body.textContent).not.toContain('过期结果');
    expect(button('试运行')).toBeUndefined();
  });
});
