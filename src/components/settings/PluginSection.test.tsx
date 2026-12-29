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
import { pluginChannelUrl } from '@/lib/llmRegistry';
import { pluginChannelStatus, useModelPlugins } from '@/lib/useModelPlugins';
import {
  isModelPluginEnabled,
  subscribePluginChanges,
  type InstalledPlugin,
  type PluginManifest,
  type PluginResult,
} from '@/lib/localPlugins';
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
const provider = {
  endpoint: 'https://models.example.com/api/v1/chat/completions',
  auth: 'bearer',
  modelsOp: 11,
  requestOp: 12,
  eventOp: 13,
} as const;
const modelPlugin: InstalledPlugin = {
  ...plugin,
  manifest: {
    ...manifest,
    id: 'demo.models',
    name: '模型示例',
    api: '^2.1',
    actions: [],
    permissions: { required: ['model.provider'], optional: ['host.info'] },
    modelProvider: provider,
  },
  grants: ['model.provider'],
  hasModelKey: false,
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

function ModelStatusProbe() {
  const catalog = useModelPlugins(true);
  const status = pluginChannelStatus(
    { apiProtocol: 'plugin', baseUrl: pluginChannelUrl(modelPlugin.manifest.id) },
    catalog,
  );
  return <span data-model-status>{status.issue ?? '可用'}</span>;
}

async function render({ mobile = false, active = true, observeModelStatus = false } = {}) {
  await act(async () => {
    root.render(
      <SearchRegistryProvider>
        <PluginSection
          active={active}
          desktop={!mobile}
          Sheet={mobile ? MobileSheet : Modal}
          Picker={mobile ? MobileSelect : Select}
        />
        {observeModelStatus && <ModelStatusProbe />}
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

function keyField() {
  return document.querySelector<HTMLInputElement>('input[type="password"]');
}

async function enterKey(value: string) {
  const field = keyField()!;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
  return field;
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

describe('本机插件设置', () => {
  it.each([false, true])('安装模型插件前说明将处理的数据、审批和确切目标，不以试运行替代接入（手机 %s）', async (mobile) => {
    pick.mockResolvedValueOnce('provider.zip');
    ipc.mockResolvedValueOnce([]).mockResolvedValueOnce({
      manifest: modelPlugin.manifest, digest: modelPlugin.digest, current: null, downgrade: false,
    }).mockResolvedValueOnce(modelPlugin);
    await render({ mobile });
    await click('导入插件');
    const sheet = document.querySelector('[role=dialog]')!;
    expect(sheet.textContent).toContain('提供模型服务');
    expect(sheet.textContent).toContain('必需');
    expect(sheet.querySelector('bdi')?.textContent).toBe(provider.endpoint);
    expect(sheet.querySelector('details')?.textContent).not.toContain(provider.endpoint);
    for (const text of ['对话历史', '系统提示', '工具结果', '图片', '命令审批', '摘要', 'Bearer', '插件无法读取密钥']) {
      expect(sheet.textContent).toContain(text);
    }
    expect(keyField()).toBeNull();
    expect(ipc).toHaveBeenCalledTimes(2);
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', {
      path: 'provider.zip', digest: modelPlugin.digest, expectedRevision: null,
      grants: ['model.provider'], requestId: expect.any(String),
    });
    expect(button('试运行')).toBeUndefined();
    expect(host.textContent).toContain('「管理」中设置密钥');
    expect(isModelPluginEnabled(modelPlugin)).toBe(true);
  });

  it('免密模型插件直接引导添加渠道，兼有手动操作的插件仍可试运行', async () => {
    ipc.mockResolvedValueOnce([{
      ...modelPlugin, manifest: {
        ...modelPlugin.manifest,
        modelProvider: { ...provider, auth: 'none' }, actions: manifest.actions,
      },
    }]);
    await render({ mobile: true });
    expect(host.textContent).toContain('添加渠道');
    expect(button('试运行')).toBeDefined();
    await click('管理');
    expect(document.body.textContent).toContain('不会附加密钥');
    expect(button('设置密钥')).toBeUndefined();
    expect(keyField()).toBeNull();
  });

  it.each([false, true])('独立设置及二次确认清除密钥，提交时清空输入，使用新修订（手机 %s）', async (mobile) => {
    const saved = deferred<InstalledPlugin>();
    const changed = vi.fn();
    const unsubscribe = subscribePluginChanges(changed);
    try {
      ipc.mockResolvedValueOnce([modelPlugin]).mockReturnValueOnce(saved.promise)
        .mockResolvedValueOnce({ ...modelPlugin, revision: 'r3' });
      await render({ mobile });
      await click('管理');
      await click('设置密钥');
      expect(document.querySelector('[role=dialog]')!.textContent).toContain(provider.endpoint);
      expect(keyField()!.value).toBe('');
      expect(keyField()!.autocomplete).toBe('off');
      expect(button('保存密钥')!.disabled).toBe(true);
      await enterKey('Bearer fake');
      expect(button('保存密钥')!.disabled).toBe(true);
      expect(document.querySelector('[role=alert]')?.textContent).toContain('Bearer 前缀');
      const field = await enterKey(' demo-token ');
      await click('保存密钥');
      expect(field.value).toBe('');
      expect(document.body.innerHTML).not.toContain('demo-token');
      expect(button('取消操作')).toBeUndefined();
      expect(changed).not.toHaveBeenCalled();
      expect(ipc.mock.calls).toEqual([
        ['plugin_list'],
        ['plugin_set_model_key', { id: 'demo.models', revision: 'r1', key: 'demo-token' }],
      ]);
      await act(async () => saved.resolve({ ...modelPlugin, revision: 'r2', hasModelKey: true }));
      expect(changed).toHaveBeenCalledTimes(1);
      expect(host.textContent).toContain('已保存密钥');
      expect(host.textContent).toContain('添加渠道');
      await click('管理');
      expect(document.body.textContent).toContain('密钥已保存');
      expect(document.body.textContent).toContain('停用、更新、回退或重新授权会清除模型密钥');
      await click('更换密钥');
      expect(keyField()!.value).toBe('');
      const draft = await enterKey('never-submitted');
      await click('取消');
      expect(draft.value).toBe('');
      await click('清除密钥');
      expect(ipc).toHaveBeenCalledTimes(2);
      await click('取消');
      await click('清除密钥');
      await click('确认清除');
      expect(ipc).toHaveBeenLastCalledWith('plugin_set_model_key', {
        id: 'demo.models', revision: 'r2', key: null,
      });
      expect(changed).toHaveBeenCalledTimes(2);
      expect(host.textContent).toContain('已清除密钥');
    } finally {
      unsubscribe();
    }
  });

  it.each([false, true])('密钥暂时不可读仍能列模型、换密钥和确认清除（手机 %s）', async (mobile) => {
    const locked = { ...modelPlugin, modelKeyUnavailable: true };
    const status = pluginChannelStatus(
      { apiProtocol: 'plugin', baseUrl: pluginChannelUrl(locked.manifest.id) },
      { plugins: [locked], error: null },
    );
    expect(status).toMatchObject({ canList: true, issue: '暂时无法读取插件密钥' });
    ipc.mockResolvedValueOnce([locked]).mockResolvedValueOnce({ ...modelPlugin, revision: 'r2' });
    await render({ mobile });
    expect(host.textContent).toContain('暂时无法读取插件密钥');
    expect(host.textContent).not.toContain('请在「管理」中设置密钥');
    await click('管理');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.textContent).toContain('暂时无法读取插件密钥');
    expect(dialog.textContent).not.toContain('尚未设置密钥');
    await click('更换密钥');
    expect(keyField()?.value).toBe('');
    await click('取消');
    await click('清除密钥');
    expect(dialog.textContent).toContain('立即撤销旧密钥的使用权限');
    expect(ipc.mock.calls).toEqual([['plugin_list']]);
    await click('确认清除');
    expect(ipc).toHaveBeenLastCalledWith('plugin_set_model_key', {
      id: locked.manifest.id, revision: locked.revision, key: null,
    });
    expect(host.textContent).toContain('已清除密钥');
    expect(host.textContent).not.toContain('暂时无法读取插件密钥');
    expect(button('刷新列表')).toBeUndefined();
  });

  it.each([false, true])('系统密钥存储恢复后可直接刷新，保留已有密钥（手机 %s）', async (mobile) => {
    ipc.mockResolvedValueOnce([{ ...modelPlugin, modelKeyUnavailable: true }])
      .mockResolvedValueOnce([{ ...modelPlugin, hasModelKey: true }]);
    await render({ mobile });
    await click('刷新列表');
    expect(host.textContent).not.toContain('暂时无法读取插件密钥');
    expect(button('刷新列表')).toBeUndefined();
    await click('管理');
    expect(document.querySelector('[role=dialog]')!.textContent).toContain('密钥已保存');
    expect(ipc.mock.calls).toEqual([['plugin_list'], ['plugin_list']]);
  });

  it('刷新会同步常驻模型页，旧的密钥状态晚到也不能覆盖新结果', async () => {
    const locked = { ...modelPlugin, modelKeyUnavailable: true };
    const stale = deferred<InstalledPlugin[]>();
    ipc.mockResolvedValueOnce([locked]).mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce([{ ...modelPlugin, hasModelKey: true }]);
    await render({ observeModelStatus: true });
    const status = host.querySelector('[data-model-status]')!;
    expect(status.textContent).toContain('正在检查');
    await click('刷新列表');
    expect(status.textContent).toBe('可用');
    await act(async () => stale.resolve([locked]));
    expect(status.textContent).toBe('可用');
    expect(ipc.mock.calls).toEqual([['plugin_list'], ['plugin_list'], ['plugin_list']]);
  });

  it('密钥失败时不回显请求参数，旧修订失效时关闭并刷新，旧草稿不沿用', async () => {
    const secret = 'mock-plugin-key';
    ipc.mockResolvedValueOnce([modelPlugin])
      .mockRejectedValueOnce({ kind: 'Other', message: 'bad key: ' + secret })
      .mockRejectedValueOnce({ kind: 'PluginConflict', message: 'conflict: ' + secret })
      .mockResolvedValueOnce([{ ...modelPlugin, revision: 'r2', enabled: false, grants: [] }]);
    await render();
    await click('管理');
    await click('设置密钥');
    await enterKey(secret);
    await click('保存密钥');
    expect(keyField()!.value).toBe('');
    expect(document.body.innerHTML).not.toContain(secret);
    expect(document.body.textContent).toContain('无法保存密钥');
    await enterKey(secret);
    await click('保存密钥');
    expect(ipc).toHaveBeenLastCalledWith('plugin_list');
    expect(host.textContent).toContain('插件已更改');
    expect(button('启用与管理')).toBeDefined();
    expect(document.body.innerHTML).not.toContain(secret);
  });

  it('手机返回时立即清除未提交的密钥，重新打开时无旧值', async () => {
    ipc.mockResolvedValueOnce([modelPlugin]);
    await render({ mobile: true });
    await click('管理');
    await click('设置密钥');
    const field = await enterKey('discard-this');
    await act(async () => { window.__marcelHandleBack!(); });
    expect(field.value).toBe('');
    await click('管理');
    await click('设置密钥');
    expect(keyField()!.value).toBe('');
    expect(ipc.mock.calls).toEqual([['plugin_list']]);
  });

  it('正确处理不可取消的密钥链操作，退出页面时丢弃迟到的反馈', async () => {
    const saved = deferred<InstalledPlugin>();
    ipc.mockResolvedValueOnce([modelPlugin]).mockReturnValueOnce(saved.promise);
    await render({ mobile: true });
    await click('管理');
    await click('设置密钥');
    await enterKey('demo-key');
    await click('保存密钥');
    await act(async () => { window.__marcelHandleBack!(); });
    expect(button('管理')!.disabled).toBe(true);
    await render({ active: false, mobile: true });
    expect(ipc).toHaveBeenCalledTimes(2);
    ipc.mockResolvedValueOnce([]);
    await render({ mobile: true });
    await act(async () => saved.resolve({ ...modelPlugin, revision: 'r2', hasModelKey: true }));
    expect(host.textContent).not.toContain('已保存密钥');
    expect(button('管理')).toBeUndefined();
  });

  it('有权限更改时先处理权限，替换和回退前提示目标变化与密钥清除', async () => {
    const previous = {
      ...modelPlugin.manifest, version: '0.9.0',
      modelProvider: { ...provider, endpoint: 'https://old.example.com/chat' },
    };
    const current = { ...modelPlugin, previous, hasModelKey: true };
    pick.mockResolvedValueOnce('new.zip');
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce({
      current, manifest, digest: plugin.digest, downgrade: false,
    });
    await render();
    await click('管理');
    await act(async () => document.querySelector<HTMLButtonElement>('[role=switch]')!.click());
    expect(button('更换密钥')!.disabled).toBe(true);
    expect(button('清除密钥')!.disabled).toBe(true);
    expect(document.body.textContent).toContain('保存权限会清除当前模型密钥');
    await click('回退版本');
    expect(document.body.textContent).toContain('会清除当前模型密钥');
    expect(document.body.textContent).toContain(previous.modelProvider.endpoint);
    expect(document.body.textContent).toContain(provider.endpoint);
    expect(button('更换密钥')).toBeUndefined();
    await click('取消');
    expect(button('保存权限')).toBeDefined();
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label=关闭]')!.click());
    await click('导入插件');
    expect(document.body.textContent).toContain('此版本不再提供模型服务');
    expect(document.body.textContent).toContain('会清除当前模型密钥');
  });

  it.each([
    { enabled: false, grants: [] },
    { problem: '不兼容' },
    { problem: '待授权', needsRegrant: true },
    { grants: [] },
  ])('不能凭模型声明或密钥状态伪造启用授权 %j', async (overrides) => {
    const unavailable = { ...modelPlugin, hasModelKey: true, ...overrides };
    expect(isModelPluginEnabled(unavailable)).toBe(false);
    ipc.mockResolvedValueOnce([unavailable]);
    await render();
    expect(host.textContent).not.toContain('添加渠道');
    await click(unavailable.needsRegrant ? '重新授权' : !unavailable.enabled ? '启用与管理' : '管理');
    expect(keyField()).toBeNull();
    expect(button('设置密钥')).toBeUndefined();
    expect(button('更换密钥')).toBeUndefined();
  });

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
