// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import Modal from '@/components/ui/Modal';
import Select from '@/components/ui/Select';
import MobileSheet from '@/mobile/ui/MobileSheet';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import { pluginChannelUrl } from '@/lib/llmRegistry';
import { accountPlugin, multiModelPlugin } from '@/lib/modelPlugin.test-fixture';
import type { CatalogPreview } from '@/lib/pluginCatalog';
import type { ExchangeBinding } from '@/lib/pluginExchange';
import serviceOperations from '@/lib/pluginServiceOperations.json';
import callTools from '@/lib/pluginCallTools.json';
import { pluginChannelStatus, useModelPlugins } from '@/lib/useModelPlugins';
import {
  isModelPluginEnabled,
  publishPluginList,
  runPluginUi,
  subscribePluginChanges,
  type InstalledPlugin,
  type PluginManifest,
  type PluginResult,
  type ProviderBinding,
  type ServiceState,
} from '@/lib/localPlugins';
import { PluginSection } from './PluginSection';
import { ProviderInstallReview } from './PluginProviderReview';
import { SearchRegistryProvider, useSearchRegistry } from './helpers';

const { ipc, providers, exchange } = vi.hoisted(() => ({
  ipc: vi.fn<typeof invoke>(),
  providers: vi.fn<() => Promise<ProviderBinding[]>>(),
  exchange: vi.fn<() => Promise<ExchangeBinding[]>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: Parameters<typeof invoke>) => args[0] === 'plugin_providers' ? providers()
    : args[0] === 'plugin_exchange_list' ? exchange() : ipc(...args),
}));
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
const pick = vi.mocked(open);
let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  providers.mockResolvedValue([]);
  exchange.mockResolvedValue([]);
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
  vi.unstubAllEnvs();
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

async function renderPluginPages(mobile: boolean, active = true) {
  const { PluginUiProvider } = await import('@/components/plugins/PluginUiProvider');
  vi.stubEnv('TAURI_ENV_PLATFORM', mobile ? 'android' : 'windows');
  await act(async () => {
    root.render(
      <PluginUiProvider mobile={mobile}>
        <SearchRegistryProvider>
          <PluginSection
            active={active}
            desktop={!mobile}
            Sheet={mobile ? MobileSheet : Modal}
            Picker={mobile ? MobileSelect : Select}
          />
        </SearchRegistryProvider>
      </PluginUiProvider>,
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
  await enterValue(field, value);
  return field;
}

async function enterValue(field: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function catalogFixture() {
  const current = accountPlugin('local.catalog', '动态测试');
  const base = current.manifest;
  base.api = '^2.7';
  base.modelProvider = null;
  base.services!.catalog = { op: 8, models: true };
  base.permissions.optional.push('catalog.publish');
  current.grants = [...current.grants, 'catalog.publish', 'network:quota'];
  const dynamicPermissions = ['tool:find', 'provide:report', 'ui:phone', 'ui:pc'];
  const candidate: PluginManifest = {
    ...base,
    permissions: { required: base.permissions.required, optional: [...base.permissions.optional, ...dynamicPermissions] },
    services: {
      ...base.services!,
      modelProviders: [{ id: 'team', name: '团队模型', route: 'quota', modelsOp: 9, requestOp: 10, eventOp: 11 }],
      tools: [{ id: 'find', name: '查询', description: '查询项目', parameters: {}, op: 12 }],
      provides: [{ id: 'report', name: '报表', version: '1.0.0', op: 13 }],
    },
    ui: [
      { id: 'phone', label: '手机入口', slot: 'settings.page', platforms: ['android'], view: { kind: 'text', text: '页面内容' } },
      { id: 'pc', label: '桌面入口', slot: 'settings.page', platforms: ['windows'], view: { kind: 'text', text: '页面内容' } },
    ],
  };
  const preview: CatalogPreview = {
    token: 'catalog-preview', manifest: candidate, grants: current.grants, dynamicPermissions,
    changes: {
      added: [
        '工具 · 查询 · find', '协作能力 · 报表 · report', '模型供应商 · 团队模型 · team · quota',
        '界面 · 手机入口 · phone · settings.page', '界面 · 桌面入口 · pc · settings.page',
      ],
      changed: [], removed: [],
    },
  };
  const published: InstalledPlugin = {
    ...current, manifest: candidate, revision: 'published', hasCatalog: true,
    dynamicPermissions, grants: [...current.grants, 'tool:find', 'provide:report'],
  };
  return { current, preview, published };
}

describe('本机插件动态能力', () => {
  it.each([false, true])('确认前只预览，保留固定授权并仅开放本机可用的入口，确认后刷新列表（手机 %s）', async (mobile) => {
    const { current, preview, published } = catalogFixture();
    const device = mobile ? 'phone' : 'pc';
    const entry = published.manifest.ui!.find(({ id }) => id === device)!;
    const grants = [...current.grants, 'tool:find', 'ui:' + device];
    let applied = false;
    ipc.mockImplementation(async (command) => {
      if (command === 'plugin_list') return [current];
      if (command === 'plugin_catalog_preview') return preview;
      if (command === 'plugin_ui_service_state') return current.services;
      if (command === 'plugin_catalog_apply') {
        applied = true;
        return { ...published, grants };
      }
      if (command === 'plugin_ui_list') return applied ? [{
        pluginId: current.manifest.id, pluginName: current.manifest.name,
        revision: published.revision, contribution: entry,
      }] : [];
      throw new Error('意外调用 ' + command);
    });
    await renderPluginPages(mobile);
    await click('管理');
    expect(button('清除动态能力')).toBeUndefined();
    await click('刷新能力');
    expect(ipc).toHaveBeenCalledWith('plugin_catalog_preview', {
      id: 'local.catalog', revision: current.revision, reset: false, requestId: expect.any(String),
    });
    expect(applied).toBe(false);
    const dialog = document.querySelector('[role=dialog]')!;
    for (const text of [
      '新增 5 项', '模型供应商 · 团队模型', 'https://usage.example.com/quota', '使用当前账号',
      '个人', '本机不支持', '查询项目', '需要重新选择',
    ]) expect(dialog.textContent).toContain(text);
    expect(document.body.textContent).not.toContain('页面内容');
    expect(host.textContent).not.toContain('插件页面 · ' + entry.label);
    const choices = [...dialog.querySelectorAll<HTMLButtonElement>('[role=switch]')];
    expect(choices).toHaveLength(3);
    expect(choices.every((item) => item.getAttribute('aria-checked') === 'false')).toBe(true);
    for (const label of ['查询', entry.label]) {
      const choice = choices.find((item) => item.getAttribute('aria-label')?.includes(label))!;
      await act(async () => choice.click());
    }
    await click('确认更新');
    expect(ipc).toHaveBeenCalledWith('plugin_catalog_apply', {
      id: 'local.catalog', revision: current.revision, token: preview.token, grants, requestId: expect.any(String),
    });
    expect(host.textContent).toContain('动态测试 已更新动态能力');
    expect(host.textContent).toContain('插件页面 · ' + entry.label);
    expect(ipc.mock.calls.some(([name]) => name === 'plugin_catalog_discard')).toBe(false);
  });

  it('撤销发布权限一并撤销动态授权，固定授权保留，不能从未保存的更改进入预览', async () => {
    const { current, published } = catalogFixture();
    const grants = current.grants.filter((id) => id !== 'catalog.publish');
    ipc.mockResolvedValueOnce([published]).mockResolvedValueOnce({ ...current, grants });
    await render();
    await click('管理');
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="更新动态能力"]')!.click());
    expect(button('刷新能力')?.disabled).toBe(true);
    expect(button('清除动态能力')?.disabled).toBe(true);
    expect(document.querySelector<HTMLButtonElement>('[aria-label^="Agent 工具"]')?.disabled).toBe(true);
    await click('保存权限');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({ change: 'permissions', grants }));
    await click('管理');
    expect(button('刷新能力')).toBeUndefined();
  });

  it('通过管理切换账号后不沿用上个账号的工具和协作授权', async () => {
    const { current, preview, published } = catalogFixture();
    const accounts = [...current.services!.accounts, { id: 'acct-b', label: '工作', needsLogin: false }];
    const before = { ...published, services: { ...published.services!, accounts } };
    const after = { ...current, services: { ...current.services!, accounts, activeAccount: 'acct-b' } };
    ipc.mockResolvedValueOnce([before]).mockResolvedValueOnce(after)
      .mockResolvedValueOnce(preview).mockResolvedValueOnce(after.services).mockResolvedValueOnce(undefined);
    await render({ mobile: true });
    await click('管理');
    const settings = [...document.querySelectorAll<HTMLButtonElement>('[role=dialog] button')]
      .find((node) => node.textContent === '插件设置')!;
    await act(async () => settings.click());
    await click('切换');
    await click('返回管理');
    expect(button('保存权限')).toBeUndefined();
    expect(button('清除动态能力')).toBeUndefined();
    expect(button('刷新能力')?.disabled).toBe(false);
    await click('刷新能力');
    expect(ipc).toHaveBeenCalledWith('plugin_catalog_preview', expect.objectContaining({ revision: after.revision }));
    expect(ipc).toHaveBeenLastCalledWith('plugin_ui_service_state', { id: 'local.catalog', revision: after.revision });
  });

  it('手机系统返回只丢弃清除预览，重新进入后要再确认一次', async () => {
    const { current, preview, published } = catalogFixture();
    const remove = {
      manifest: current.manifest, dynamicPermissions: [], grants: current.grants,
      changes: { added: [], changed: [], removed: preview.changes.added },
    };
    ipc.mockResolvedValueOnce([published])
      .mockResolvedValueOnce({ ...remove, token: 'first' }).mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce({ ...remove, token: 'second' }).mockResolvedValueOnce(current);
    await render({ mobile: true });
    await click('管理');
    await click('清除动态能力');
    expect(ipc).toHaveBeenLastCalledWith('plugin_catalog_preview', expect.objectContaining({ reset: true }));
    expect(document.body.textContent).toContain('移除 5 项');
    expect(document.body.textContent).toContain('不会运行插件');
    await act(async () => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(ipc).toHaveBeenLastCalledWith('plugin_catalog_discard', { token: 'first' });
    expect(host.textContent).toContain('本机已添加');
    await click('管理');
    await click('清除动态能力');
    await click('确认清除');
    expect(ipc).toHaveBeenLastCalledWith('plugin_catalog_apply', expect.objectContaining({
      token: 'second', grants: current.grants, revision: published.revision,
    }));
    expect(host.textContent).toContain('已清除动态能力');
    expect(ipc.mock.calls.some(([name]) => name === 'plugin_ui_service_state')).toBe(false);
  });

  it('能力刷新失败后同步已失效的账号，不触发整表重读或应用', async () => {
    const { current } = catalogFixture();
    const expired = {
      ...current.services!, accounts: current.services!.accounts.map((item) => ({ ...item, needsLogin: true })),
    };
    ipc.mockResolvedValueOnce([current]).mockRejectedValueOnce({ kind: 'InvalidInput', message: '服务拒绝访问' })
      .mockResolvedValueOnce(expired);
    await render();
    await click('管理');
    await click('刷新能力');
    expect(document.querySelector('[role=alert]')?.textContent).toContain('服务拒绝访问');
    await click('返回管理');
    expect(host.textContent).toContain('账号已失效，请在「插件设置」重新登录');
    expect(ipc.mock.calls.map(([name]) => name)).toEqual(['plugin_list', 'plugin_catalog_preview', 'plugin_ui_service_state']);
  });

  it('同名工具变更不沿用旧授权，保留未变的协作授权，冲突后刷新到宿主最新状态', async () => {
    const { current, preview, published } = catalogFixture();
    const candidate = {
      ...preview,
      grants: [...current.grants, 'provide:report'],
      changes: { added: [], changed: ['工具 · 查询 · find'], removed: [] },
    };
    ipc.mockImplementation(async (command) => {
      if (command === 'plugin_list') return [published];
      if (command === 'plugin_catalog_preview') return candidate;
      if (command === 'plugin_ui_service_state') return published.services;
      if (command === 'plugin_catalog_discard') return;
      if (command === 'plugin_catalog_apply') throw { kind: 'PluginConflict', message: '此插件已在其他窗口中更改' };
      throw new Error('意外调用 ' + command);
    });
    await render();
    await click('管理');
    await click('刷新能力');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.textContent).toContain('变更 1 项');
    expect(dialog.querySelector('[aria-label^="Agent 工具"]')?.getAttribute('aria-checked')).toBe('false');
    expect(dialog.querySelector('[aria-label^="提供能力"]')?.getAttribute('aria-checked')).toBe('true');
    await click('确认更新');
    expect(ipc).toHaveBeenCalledWith('plugin_catalog_apply', expect.objectContaining({ grants: candidate.grants }));
    expect(ipc).toHaveBeenCalledWith('plugin_catalog_discard', { token: preview.token });
    expect(ipc.mock.calls.filter(([name]) => name === 'plugin_list')).toHaveLength(2);
    expect(host.textContent).toContain('此插件已在其他窗口中更改');
  });

  it('仅新增模型供应商也须核对服务地址并确认，不另授网络权限', async () => {
    const { current, preview } = catalogFixture();
    current.manifest.services!.jobs = [{ id: 'scan', name: '查找条目', op: 15 }];
    current.manifest.permissions.optional.push('job:scan');
    current.grants.push('storage.local', 'job:scan');
    const modelOnly = {
      ...current.manifest,
      services: { ...current.manifest.services!, modelProviders: preview.manifest.services!.modelProviders },
    };
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce({
      ...preview, manifest: modelOnly, dynamicPermissions: [],
      changes: { added: ['模型供应商 · 团队模型 · team'], changed: [], removed: [] },
    }).mockResolvedValueOnce(current.services)
      .mockResolvedValueOnce({ ...current, manifest: modelOnly, hasCatalog: true, revision: 'updated' });
    await render();
    await click('管理');
    await click('刷新能力');
    expect(document.querySelector('[role=dialog] [role=switch]')).toBeNull();
    expect(document.querySelector('[role=dialog]')?.textContent).toContain('https://usage.example.com/quota');
    expect(document.querySelector('[role=dialog]')?.textContent).toContain('停止并清除此插件的长任务和进度');
    expect(ipc.mock.calls.map(([name]) => name)).toEqual(['plugin_list', 'plugin_catalog_preview', 'plugin_ui_service_state']);
    await click('确认更新');
    expect(ipc).toHaveBeenLastCalledWith('plugin_catalog_apply', expect.objectContaining({ grants: current.grants }));
    await click('管理');
    expect(button('清除动态能力')?.disabled).toBe(false);
  });

  it('新入口复用原包已授权的应用操作时显示用途，不提供扩大应用权限的开关', async () => {
    const { current, preview } = catalogFixture();
    const view = { kind: 'host', operation: 'ui.notify', label: '提醒', input: '完成' } as const;
    current.manifest.ui = [{ id: 'home', label: '首页', slot: 'settings.page', view }];
    current.manifest.permissions.required.push('ui:home', 'host:ui.notify');
    current.grants.push('ui:home', 'host:ui.notify');
    const candidate = {
      ...current.manifest,
      permissions: {
        required: current.manifest.permissions.required,
        optional: [...current.manifest.permissions.optional, 'ui:alerts'],
      },
      ui: [...current.manifest.ui, { id: 'alerts', label: '提醒页面', slot: 'settings.page', view }],
    };
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce({
      ...preview, manifest: candidate, dynamicPermissions: ['ui:alerts'],
      changes: { added: ['界面 · 提醒页面 · alerts · settings.page'], changed: [], removed: [] },
    }).mockResolvedValueOnce(current.services).mockResolvedValueOnce(undefined);
    await render();
    await click('管理');
    await click('刷新能力');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.textContent).toContain('已授权的操作「显示应用内通知」');
    expect(dialog.querySelectorAll('[role=switch]')).toHaveLength(1);
    expect(dialog.querySelector('[role=switch]')?.getAttribute('aria-label')).toContain('提醒页面');
    await click('返回管理');
  });

  it('离开设置后丢弃迟到的预览，绝不自动应用', async () => {
    const { current, preview } = catalogFixture();
    const pending = deferred<CatalogPreview>();
    ipc.mockResolvedValueOnce([current]).mockReturnValueOnce(pending.promise)
      .mockResolvedValueOnce(true).mockResolvedValueOnce(undefined);
    await render();
    await click('管理');
    await click('刷新能力');
    await render({ active: false });
    await act(async () => pending.resolve(preview));
    expect(ipc.mock.calls.map(([name]) => name)).toEqual([
      'plugin_list', 'plugin_catalog_preview', 'plugin_cancel', 'plugin_catalog_discard',
    ]);
    expect(ipc).toHaveBeenLastCalledWith('plugin_catalog_discard', { token: preview.token });
  });

  it('一次性预览提交失败须重读，没有变化时不允许再次提交', async () => {
    const { current, preview } = catalogFixture();
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce(preview)
      .mockResolvedValueOnce(current.services)
      .mockRejectedValueOnce({ kind: 'InvalidInput', message: '预览已过期' }).mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce({ ...preview, token: 'retry', changes: { added: [], changed: [], removed: [] } })
      .mockResolvedValueOnce(current.services).mockResolvedValueOnce(undefined);
    await render();
    await click('管理');
    await click('刷新能力');
    await click('确认更新');
    expect(document.querySelector('[role=alert]')?.textContent).toContain('预览已过期');
    expect(button('确认更新')).toBeUndefined();
    await click('重新预览');
    expect(document.body.textContent).toContain('动态能力没有变化');
    expect(button('确认更新')).toBeUndefined();
    await click('返回管理');
    expect(ipc).toHaveBeenLastCalledWith('plugin_catalog_discard', { token: 'retry' });
  });
});

describe.each([false, true])('兼容导入（手机 %s）', (mobile) => {
  const importer = { id: 'demo.adapter', revision: 'adapter-r1', format: 'bundle' };
  const adapter: InstalledPlugin = {
    ...plugin, revision: importer.revision, grants: ['importer:bundle'],
    manifest: {
      ...manifest, api: '^2.9', id: importer.id, name: '离线转换器', actions: [],
      permissions: { required: [], optional: ['importer:bundle', 'importer:plain', 'importer:future'] },
      services: {
        routes: [], settings: [], importers: [
          { id: 'bundle', name: '示例格式', extensions: ['demo', 'zip'], archive: true, op: 1 },
          { id: 'plain', name: '文本格式', extensions: ['txt'], archive: false, op: 2 },
        ],
      },
    },
    services: { accounts: [], activeAccount: null, settings: {}, hasData: false },
  };
  const child: InstalledPlugin = {
    ...plugin, revision: 'child-r1',
    manifest: {
      ...manifest, id: 'converted-namespaced-id', name: '独立插件', api: '^2.9',
      runtime: 'javascript', runtimeFeatures: ['js.compat'],
      imported: {
        adapterId: importer.id, adapterName: adapter.manifest.name, adapterVersion: '1.0.0',
        format: importer.format, sourceId: 'source.example', sourceDigest: 'c'.repeat(64),
      },
    },
  };
  const preview = { manifest: child.manifest, digest: child.digest, current: null, downgrade: false };
  const path = mobile ? 'content://provider/doc/file%3A42' : 'source.demo';

  it('只对已授权格式打开选择器，确认前只转换，安装绑定同一修订且不继承权限', async () => {
    pick.mockResolvedValueOnce(path);
    ipc.mockResolvedValueOnce([adapter]).mockResolvedValueOnce(preview).mockResolvedValueOnce(child)
      .mockResolvedValueOnce({ ...child, revision: 'child-r2', enabled: false });
    await render({ mobile });
    await click('兼容导入');
    const start = document.querySelector('[role=dialog]')!;
    expect(start.textContent).toContain('离线读取并转换');
    expect(start.textContent).toContain('ZIP 格式 · .demo、.zip');
    expect(start.textContent).not.toContain('文本格式');
    expect(pick).not.toHaveBeenCalled();
    await click('选择文件并转换');
    expect(pick.mock.calls[0][0]?.filters).toEqual(mobile ? undefined : [{ name: '兼容插件', extensions: ['demo', 'zip'] }]);
    expect(ipc.mock.calls).toEqual([
      ['plugin_list'], ['plugin_inspect', { path, importer, requestId: expect.any(String) }],
    ]);
    const dialog = document.querySelector('[role=dialog]')!;
    for (const message of ['确认安装插件', '离线转换器', 'demo.adapter', 'source.example', '单独管理权限',
      'JavaScript 兼容接口', child.manifest.id, child.digest, child.manifest.imported!.sourceDigest]) {
      expect(dialog.textContent).toContain(message);
    }
    expect(dialog.textContent).not.toContain(path);
    expect(dialog.querySelector('[role=switch]')?.getAttribute('aria-checked')).toBe('false');
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', {
      path, importer, digest: child.digest, expectedRevision: null, grants: [], requestId: expect.any(String),
    });
    expect(host.textContent).toContain('由「离线转换器」转换 · bundle · 独立管理');
    await click('管理');
    await click('停用插件');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', {
      id: child.manifest.id, revision: child.revision, change: 'disable', grants: [], requestId: expect.any(String),
    });
    expect(button('兼容导入')).toBeDefined();
  });

  it('可按格式分别授权，预留权限不能打开，保存后只将新修订送给后端', async () => {
    const grants = ['importer:plain'];
    pick.mockResolvedValueOnce('source.txt');
    ipc.mockResolvedValueOnce([{ ...adapter, grants: [] }])
      .mockResolvedValueOnce({ ...adapter, revision: 'adapter-r2', grants })
      .mockRejectedValueOnce({ kind: 'PluginIncompatible', message: '该插件需要其他平台' });
    await render({ mobile });
    expect(button('兼容导入')).toBeUndefined();
    await click('管理');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.querySelectorAll('[role=switch]')).toHaveLength(2);
    expect(dialog.textContent).toContain('importer:future当前版本不支持');
    const toggle = dialog.querySelector<HTMLButtonElement>('[aria-label="兼容导入 · 文本格式 · plain"]')!;
    await act(async () => toggle.click());
    await click('保存权限');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({ grants }));
    await click('兼容导入');
    await click('选择文件并转换');
    expect(ipc).toHaveBeenLastCalledWith('plugin_inspect', {
      path: 'source.txt', importer: { ...importer, revision: 'adapter-r2', format: 'plain' }, requestId: expect.any(String),
    });
    expect(document.querySelector('[role=alert]')?.textContent).toContain('该插件需要其他平台');
    expect(button('安装并启用')).toBeUndefined();
  });

  it('同一转换器的多种格式按所选标识独立处理，未确认的预览不会安装', async () => {
    const options = adapter.manifest.services!.importers!;
    ipc.mockResolvedValueOnce([{
      ...adapter,
      manifest: {
        ...adapter.manifest,
        services: { ...adapter.manifest.services, importers: options.map((row) => ({ ...row, name: '同名格式' })).reverse() },
      },
      grants: ['importer:bundle', 'importer:plain'],
    }]).mockResolvedValueOnce(preview);
    pick.mockResolvedValueOnce(path);
    await render({ mobile });
    await click('兼容导入');
    const format = document.querySelector<HTMLButtonElement>('[aria-label="选择文件并转换 · 同名格式 · bundle"]')!;
    await act(async () => format.click());
    expect(ipc).toHaveBeenLastCalledWith('plugin_inspect', { path, importer, requestId: expect.any(String) });
    await click('取消');
    expect(ipc.mock.calls.map(([command]) => command)).toEqual(['plugin_list', 'plugin_inspect']);
    expect(host.textContent).not.toContain('独立插件');
  });

  it('转换器停用或授权有问题时不显示入口', async () => {
    ipc.mockResolvedValueOnce([
      { ...adapter, enabled: false },
      { ...adapter, manifest: { ...adapter.manifest, id: 'demo.broken' }, problem: '清单不可用' },
      { ...adapter, manifest: { ...adapter.manifest, id: 'demo.repair' }, needsRegrant: true },
    ]);
    await render({ mobile });
    expect(button('兼容导入')).toBeUndefined();
    expect(pick).not.toHaveBeenCalled();
  });

  it('原文件或转换器已变化时保留原版本，更新需要分别核对转换器和子插件', async () => {
    const old = {
      ...child, grants: ['host.info'], revision: 'old-child',
      manifest: { ...child.manifest, version: '0.1.0', imported: { ...child.manifest.imported!, adapterVersion: '0.2.0' } },
    };
    pick.mockResolvedValueOnce(path);
    ipc.mockResolvedValueOnce([old, adapter]).mockResolvedValueOnce({ ...preview, current: old })
      .mockRejectedValueOnce({ kind: 'PluginConflict', message: '来源已变更，请重新导入' })
      .mockResolvedValueOnce([old]);
    await render({ mobile });
    await click('兼容导入');
    await click('选择文件并转换');
    expect(document.body.textContent).toContain('转换插件版本 0.2.0 → 1.0.0');
    await click('替换并启用');
    expect(ipc.mock.calls[2]).toEqual(['plugin_install', {
      path, digest: child.digest, importer, grants: [], expectedRevision: old.revision, requestId: expect.any(String),
    }]);
    expect(host.textContent).toContain('来源已变更，请重新导入');
    expect(host.textContent).toContain('0.1.0');
    expect(button('兼容导入')).toBeUndefined();
  });

  it('关闭选择器、取消转换后可以重试，离开设置时中止请求且丢弃迟到预览', async () => {
    const first = deferred<unknown>();
    const second = deferred<unknown>();
    if (mobile) pick.mockRejectedValueOnce('File picker cancelled');
    else pick.mockResolvedValueOnce(null);
    pick.mockResolvedValue(path);
    ipc.mockResolvedValueOnce([adapter]).mockReturnValueOnce(first.promise).mockResolvedValueOnce(true)
      .mockReturnValueOnce(second.promise).mockResolvedValueOnce(true);
    await render({ mobile });
    await click('兼容导入');
    await click('选择文件并转换');
    expect(document.querySelector('[role=alert]')).toBeNull();
    expect(ipc).toHaveBeenCalledTimes(1);
    await click('选择文件并转换');
    await click('取消转换');
    const firstId = (ipc.mock.calls[1][1] as { requestId: string }).requestId;
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: firstId });
    await act(async () => first.reject({ kind: 'Cancelled', message: '已取消' }));
    expect(document.querySelector('[role=status]')?.textContent).toContain('已取消');
    await click('选择文件并转换');
    const secondId = (ipc.mock.calls[3][1] as { requestId: string }).requestId;
    expect(secondId).not.toBe(firstId);
    await render({ mobile, active: false });
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: secondId });
    await act(async () => second.resolve(preview));
    expect(document.querySelector('[role=dialog]')).toBeNull();
  });

  it('选文件时离开设置，迟到的路径不会交给转换器', async () => {
    const pending = deferred<string>();
    pick.mockReturnValueOnce(pending.promise);
    ipc.mockResolvedValueOnce([adapter]);
    await render({ mobile });
    await click('兼容导入');
    await click('选择文件并转换');
    await render({ mobile, active: false });
    await act(async () => pending.resolve(path));
    expect(ipc.mock.calls).toEqual([['plugin_list']]);
  });
});

describe('本机插件设置', () => {
  it.each([false, true])('安装确认前提示服务重叠、必需依赖、跨入口共享，预览不执行插件（手机 %s）', async (mobile) => {
    const next: PluginManifest = {
      ...manifest, api: '^2.10', actions: [],
      permissions: {
        required: ['provider:tool.search_files', 'require:index', 'ui:filter', 'hook:agentEngine', 'respond:sort'],
        optional: [],
      },
      services: {
        settings: [], routes: [], providers: [{ kind: 'tool.search_files', op: 1 }],
        requires: [{ id: 'index', name: '索引服务', version: '^1' }],
        hooks: [{ event: 'agentEngine', op: 2 }],
        subscribes: [{ id: 'sort', name: '结果整理', version: '^1', dispatch: 'first', op: 3 }],
      },
      ui: [{
        id: 'filter', slot: 'settings.page', label: '筛选',
        view: { kind: 'toggle', label: '展开', id: 'open', shared: 'filter.open' },
      }],
    };
    const other: InstalledPlugin = {
      ...plugin, grants: ['provider:tool.search_files', 'hook:agentEngine', 'point:sort'],
      manifest: {
        ...next, id: 'demo.other', name: '其他搜索', ui: [],
        permissions: { required: ['provider:tool.search_files', 'hook:agentEngine', 'point:sort'], optional: [] },
        services: {
          ...next.services!, requires: [], subscribes: [],
          publishes: [{ id: 'sort', name: '结果整理', version: '1.0.0', dispatch: 'collect' }],
        },
      },
      services: { settings: {}, accounts: [], activeAccount: null, hasData: false },
    };
    pick.mockResolvedValueOnce('search.zip');
    ipc.mockResolvedValueOnce([other])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.textContent).toContain('搜索文件 · 「其他搜索」');
    expect(dialog.textContent).toContain('每项只能选一个');
    expect(dialog.textContent).toContain('每个对话组合只能启用一个任务引擎');
    expect(dialog.textContent).toContain('「索引服务 · ^1」缺少提供方');
    expect(dialog.textContent).toContain('「结果整理 · ^1」缺少提供方');
    expect(dialog.textContent).toContain('共享指定的手动输入、开关和选项');
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_inspect']);
  });

  it.each([false, true])('界面扩展分设备、分入口授权，清单预览不打开页面或运行操作（手机 %s）', async (mobile) => {
    vi.stubEnv('TAURI_ENV_PLATFORM', mobile ? 'android' : 'windows');
    const next: PluginManifest = {
      ...manifest, api: '^2.4',
      permissions: {
        required: ['ui:account'],
        optional: ['ui:mobile', 'ui:desktop', 'ui:model', 'ui:tools', 'ui:extra'],
      },
      ui: [
        {
          id: 'account', slot: 'app.workspace', label: '账号概览', shortcut: 'Mod+Shift+Y',
          web: { html: '<p>页面正文</p>', script: 'function render(data) { return data.html; }', actions: ['read'] },
        },
        {
          id: 'mobile', slot: 'terminal.menu', label: '手机工具', platforms: ['android'],
          view: { kind: 'text', text: '仅手机' },
        },
        {
          id: 'desktop', slot: 'terminal.menu', label: '电脑工具', platforms: ['windows'],
          view: { kind: 'text', text: '仅电脑' },
        },
        {
          id: 'model', slot: 'agent.model.label', label: '模型别名', mode: 'replace', order: 17,
          inline: { kind: 'text', text: '显示别名' },
        },
        {
          id: 'tools', slot: 'agent.tool.body', key: 'read_file', label: '格式辅助', mode: 'wrap',
          inline: { kind: 'stack', children: [{ kind: 'content' }, { kind: 'button', label: '查询', action: 'echo' }] },
        },
        {
          id: 'extra', slot: 'plugin:demo.notes:footer', label: '自定义入口',
          inline: { kind: 'text', text: '扩展说明' },
        },
      ],
    };
    pick.mockResolvedValueOnce('ui.zip');
    const grants = ['ui:account', mobile ? 'ui:mobile' : 'ui:desktop'];
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false })
      .mockResolvedValueOnce({ ...plugin, manifest: next, grants })
      .mockResolvedValueOnce({ ...plugin, manifest: next, revision: 'r2', grants: ['ui:account'] });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    for (const info of [
      '运行插件脚本', '可点击运行 「读取信息」', '可点击运行 「回显」', 'Ctrl+Shift+Y',
      '替换模型选择器名称', '优先级 17', '确认实际模型', '扩展工具卡片内容（read_file）',
      '插件「demo.notes」中的「footer」', '本机不支持', 'Windows、Android',
    ]) expect(dialog.textContent).toContain(info);
    expect(dialog.textContent).not.toContain('页面正文');
    const toggles = () => [...document.querySelectorAll<HTMLButtonElement>('[role=switch]')];
    const deviceEntry = () => toggles().find((el) => el.getAttribute('aria-label')?.includes('终端操作菜单'))!;
    expect(toggles()).toHaveLength(4);
    expect(toggles().every((el) => el.getAttribute('aria-checked') === 'false')).toBe(true);
    expect(deviceEntry().getAttribute('aria-label')).toContain(mobile ? '手机工具' : '电脑工具');
    await act(async () => deviceEntry().click());
    await click('安装并启用');
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_inspect', 'plugin_install']);
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
    expect(host.textContent).toContain('界面扩展 · 本机已授权 2/5');
    await click('管理');
    expect(deviceEntry().getAttribute('aria-checked')).toBe('true');
    await act(async () => deviceEntry().click());
    await click('保存权限');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({
      id: manifest.id, revision: 'r1', grants: ['ui:account'], change: 'permissions',
    }));
    expect(host.textContent).toContain('界面扩展 · 本机已授权 1/5');
  });

  it.each([false, true])('只有可见的设置页展示本机获准内嵌区，索引与撤权后都不保留表单（手机 %s）', async (mobile) => {
    let granted = true;
    ipc.mockImplementation(async (command) => {
      if (command === 'plugin_list') return [];
      if (command === 'plugin_ui_list') return granted ? [{
        pluginId: 'example.note', pluginName: '便签', revision: '1',
        contribution: {
          id: 'style', slot: 'settings.inline', label: '显示选项',
          inline: { kind: 'input', id: 'title', label: '便签标题' },
        },
      }] : [];
      throw new Error('意外调用 ' + command);
    });
    const field = () => host.querySelector('[aria-label="便签标题"]');
    await renderPluginPages(mobile, false);
    expect(field()).toBeNull();
    await renderPluginPages(mobile);
    expect(host.textContent).toContain('example.note');
    expect(field()).not.toBeNull();
    await renderPluginPages(mobile, false);
    expect(field()).toBeNull();
    await renderPluginPages(mobile);
    granted = false;
    await act(async () => publishPluginList([]));
    expect(field()).toBeNull();
    expect(host.textContent).toContain('从文件安装');
    expect(ipc.mock.calls.every(([cmd]) => cmd === 'plugin_ui_list' || cmd === 'plugin_list')).toBe(true);
  });

  it.each([false, true])('设置页由已授权快照打开，插件停用后入口和已开页面都退出（手机 %s）', async (mobile) => {
    const next: PluginManifest = {
      ...manifest, api: '^2.4', actions: [],
      permissions: { required: ['ui:page'], optional: [] },
      ui: [{ id: 'page', slot: 'settings.page', label: '阅读偏好', view: { kind: 'text', text: '作者提供的设置' } }],
    };
    const current = { ...plugin, manifest: next, grants: ['ui:page'] };
    let enabled = true;
    ipc.mockImplementation(async (command) => {
      if (command === 'plugin_list') return [current];
      if (command === 'plugin_ui_list') return enabled ? [{
        pluginId: next.id, pluginName: next.name, revision: current.revision, contribution: next.ui![0],
      }] : [];
      throw new Error('意外调用 ' + command);
    });
    await renderPluginPages(mobile);
    expect(host.textContent).toContain('插件页面 · 阅读偏好');
    expect(document.body.textContent).not.toContain('作者提供的设置');
    await click('打开');
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(document.querySelector('[data-plugin-ui-shell]')?.textContent).toContain('作者提供的设置');
    await act(async () => {
      enabled = false;
      publishPluginList([{ ...current, enabled, grants: [] }]);
    });
    expect(host.textContent).not.toContain('插件页面 · 阅读偏好');
    expect(document.body.textContent).not.toContain('作者提供的设置');
  });

  it.each([false, true])('插件页首次写入后直接打开插件设置即可清除数据，不重读全局清单（手机 %s）', async (mobile) => {
    const next: PluginManifest = {
      ...manifest, api: '^2.4', permissions: { required: ['ui:page', 'storage.local'], optional: [] },
      services: { routes: [], settings: [] },
      ui: [{
        id: 'page', slot: 'settings.page', label: '便签', presentation: 'page',
        view: { kind: 'button', label: '写入便签', action: 'echo' },
      }],
    };
    const current: InstalledPlugin = {
      ...plugin, manifest: next, grants: next.permissions.required,
      services: { accounts: [], activeAccount: null, settings: {}, hasData: false },
    };
    ipc.mockImplementation(async (command) => {
      if (command === 'plugin_list') return [current];
      if (command === 'plugin_ui_list') return [{
        pluginId: next.id, pluginName: next.name, revision: current.revision, contribution: next.ui![0],
      }];
      if (command === 'plugin_ui_run') return { output: '已写入', elapsedMs: 1, memoryBytes: 100 };
      if (command === 'plugin_ui_service_state') return { ...current.services, hasData: true };
      throw new Error('意外调用 ' + command);
    });
    await renderPluginPages(mobile);
    await click('打开');
    await act(async () => { await vi.dynamicImportSettled(); });
    await click('写入便签');
    expect(ipc).toHaveBeenLastCalledWith('plugin_ui_service_state', { id: next.id, revision: current.revision });
    const dismiss = document.querySelector<HTMLButtonElement>(
      mobile ? '[data-plugin-ui-shell] [aria-label="返回"]' : '[data-plugin-ui-shell] [aria-label="关闭"]',
    )!;
    await act(async () => dismiss.click());
    await act(async () => {
      dismiss.closest('[role=dialog]')?.dispatchEvent(new Event('animationend', { bubbles: true }));
    });
    await click('插件设置');
    expect(button('清除数据')).toBeDefined();
    expect(document.body.textContent).not.toContain('暂无数据');
    for (const name of ['plugin_list', 'plugin_ui_list']) {
      expect(ipc.mock.calls.filter(([cmd]) => cmd === name)).toHaveLength(1);
    }
  });

  it('回退前核对将撤销的替换位置，本机缺少目标版本要求的界面时不能确认，返回后可正常停用', async () => {
    vi.stubEnv('TAURI_ENV_PLATFORM', 'android');
    const current: PluginManifest = {
      ...manifest, api: '^2.4', actions: [],
      permissions: { required: ['ui:read'], optional: [] },
      ui: [{
        id: 'read', slot: 'agent.message.body', key: 'assistant', mode: 'replace', label: '精读',
        inline: { kind: 'text', text: '精读模式' },
      }],
    };
    const previous: PluginManifest = { ...current, version: '0.9.0', platforms: ['windows'] };
    ipc.mockResolvedValueOnce([{ ...plugin, manifest: current, grants: ['ui:read'], previous }])
      .mockResolvedValueOnce({ ...plugin, manifest: current, enabled: false, previous });
    await render({ mobile: true });
    expect(button('试运行')).toBeUndefined();
    await click('管理');
    await click('回退版本');
    expect(document.body.textContent).toContain('原先允许替换消息正文（助手）');
    expect(document.body.textContent).toContain('本机不支持这个版本必需的界面扩展');
    expect(button('回退并启用')!.disabled).toBe(true);
    await click('取消');
    await click('停用插件');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({ change: 'disable', grants: [] }));
  });

  it('重新导入同一入口时不默认继承旧的界面权限', async () => {
    const next: PluginManifest = {
      ...manifest, api: '^2.4', actions: [],
      permissions: { required: [], optional: ['ui:page'] },
      ui: [{ id: 'page', slot: 'settings.page', label: '配置', view: { kind: 'text', text: '新页面' } }],
    };
    const current = { ...plugin, manifest: next, grants: ['ui:page'] };
    pick.mockResolvedValueOnce('again.zip');
    ipc.mockResolvedValueOnce([current])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current, downgrade: false })
      .mockResolvedValueOnce({ ...plugin, manifest: next, revision: 'r2' });
    await render();
    await click('导入插件');
    expect(document.body.textContent).toContain('当前授权的界面扩展将关闭');
    expect(document.querySelector('[role=switch]')?.getAttribute('aria-checked')).toBe('false');
    await click('替换并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ expectedRevision: 'r1', grants: [] }));
    expect(host.textContent).toContain('本机已授权 0/1');
  });

  describe.each([false, true])('工具协作和插件状态（手机 %s）', (mobile) => {
    const baseServices = { settings: [], routes: [] };
    const tool = { id: 'search', name: '查找', description: '查询记录', parameters: { type: 'object' }, op: 1 };
    const state = { id: 'counts', name: '统计结果', persist: true, share: true };
    const capability = { id: 'counts', name: '统计服务', version: '1.0.0', op: 3 };
    const sink = { id: 'source', name: '数据源', version: '^1' };
    const shared = 'store.share:counts';
    const local = 'store:counts';
    const read = 'store.read:source';
    const storage = 'storage.local';
    const offer = 'provide:counts';
    const use = 'require:source';
    const chain = 'hook:toolChain';

    function control(label: string) {
      const el = document.querySelector<HTMLButtonElement>(`[role=switch][aria-label="${label}"]`);
      expect(el, label).not.toBeNull();
      return el!;
    }

    async function preview(next: PluginManifest) {
      pick.mockResolvedValueOnce('offline.zip');
      ipc.mockResolvedValueOnce([]).mockResolvedValueOnce({
        manifest: next, digest: plugin.digest, current: null, downgrade: false,
      });
      await render({ mobile });
      await click('导入插件');
      return document.querySelector('[role=dialog]')!;
    }

    it('每项目标和顺序处理分别授权，申请工具不授予原工具或按钮权限', async () => {
      const target = 'plugin:demo.index:summary';
      const tools = [...Object.keys(callTools), target];
      const next: PluginManifest = {
        ...manifest, api: '^2.11', actions: [],
        services: {
          ...baseServices, tools: [tool], hooks: [{ event: 'toolChain', op: 2 }],
          callTools: tools, chainTools: ['search_files', 'web_search', 'http_get', 'job_list'],
          hostOperations: ['web.search'],
        },
        permissions: {
          required: [], optional: ['tool:search', chain, 'invoke:web.search', ...tools.map((id) => 'invoke:tool.' + id)],
        },
      };
      const dialog = await preview(next);
      for (const { label } of Object.values(callTools)) {
        expect(control('申请调用工具 · ' + label).getAttribute('aria-checked')).toBe('false');
      }
      for (const text of [
        '每次执行前都需你批准', '分享结果时另行确认', '不会撤回已经执行的操作', '可能更改数据或产生费用',
        '只能申请接收对方主动公开的文字', '不会收到服务器原文', '文件搜索的参数和结果分别征求同意',
        '搜索文件、联网搜索、网页获取、后台作业列表',
        '匿名文件编号、匹配行号和扩展名', '还可能分享文件正文', '连接状态和端口', '作业的数量和状态统计',
      ]) expect(dialog.textContent).toContain(text);
      const external = control('申请调用插件工具 · demo.index · summary');
      await act(async () => external.click());
      await act(async () => control('申请调用工具 · 联网搜索').click());
      const hook = control('对话组合 · 按顺序处理查询工具');
      expect(hook.getAttribute('aria-checked')).toBe('false');
      expect(control('Agent 工具 · 查找 · search').getAttribute('aria-checked')).toBe('false');
      expect(control('主动申请 · ' + serviceOperations['web.search'].label).getAttribute('aria-checked')).toBe('false');
      await act(async () => hook.click());
      const grants = ['invoke:tool.' + target, 'invoke:tool.web_search', chain];
      ipc.mockResolvedValueOnce({ ...plugin, manifest: next, grants,
        services: { settings: {}, activeAccount: null, accounts: [], hasData: false } });
      await click('安装并启用');
      expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
      expect(host.textContent).toContain('申请调用工具 · 已授权 2/' + tools.length);
      expect(host.textContent).toContain('对话组合 · 已授权 1/1');
    });

    it('持久状态、同名服务和共享分别授权，撤销任一依赖都不会自动恢复下级授权', async () => {
      const next: PluginManifest = {
        ...manifest, api: '^2.11', services: {
          ...baseServices, stores: [state, { id: 'temp', name: '草稿' }], storeImports: [sink.id],
          provides: [capability], requires: [sink],
        },
        ui: [{ id: 'panel', slot: 'settings.page', label: '统计页', view: { kind: 'store', key: state.id, label: '数量' } }],
        permissions: { required: [], optional: [shared, local, read, storage, offer, use, 'store:temp', 'ui:panel'] },
      };
      const dialog = await preview(next);
      const share = control('共享状态 · 统计结果 · counts');
      const counts = control('读写状态 · 统计结果 · counts');
      const saved = control('在本机保存和读取数据');
      const temp = control('读写状态 · 草稿 · temp');
      const provide = control('提供能力 · 统计服务 · counts');
      const requireService = control('调用能力 · 数据源 · source');
      const imported = control('读取共享状态 · 数据源 · source');
      for (const text of [
        '请先允许「读写状态 · 统计结果 · counts」、「提供能力 · 统计服务 · counts」',
        '请先允许「在本机保存和读取数据」', '请先允许「调用能力 · 数据源 · source」', '请在「插件协作」中选择提供方',
        '更改授权后清空', '重启后仍可读取', '可显示已授权的状态「counts」', '不会将数据交给页面脚本或填入表单',
      ]) expect(dialog.textContent).toContain(text);
      for (const item of [share, counts, imported]) expect(item.disabled).toBe(true);
      for (const item of [temp, provide, saved, counts, share, requireService, imported]) {
        expect(item.disabled).toBe(false);
        await act(async () => item.click());
        expect(item.getAttribute('aria-checked')).toBe('true');
      }
      await act(async () => provide.click());
      expect(share.disabled).toBe(true);
      expect(counts.getAttribute('aria-checked')).toBe('true');
      await act(async () => provide.click());
      expect(share.getAttribute('aria-checked')).toBe('false');
      await act(async () => share.click());
      await act(async () => saved.click());
      await act(async () => requireService.click());
      for (const item of [share, counts, imported]) {
        expect(item.disabled).toBe(true);
        expect(item.getAttribute('aria-checked')).toBe('false');
      }
      await act(async () => saved.click());
      expect(counts.getAttribute('aria-checked')).toBe('false');
      expect(share.disabled).toBe(true);
      expect(temp.getAttribute('aria-checked')).toBe('true');
      const grants = ['store:temp', offer, storage];
      ipc.mockResolvedValueOnce({ ...plugin, manifest: next, grants }).mockResolvedValueOnce([]);
      await click('安装并启用');
      expect(ipc).toHaveBeenCalledWith('plugin_install', expect.objectContaining({ grants }));
    });

    it('回退到旧包不能把预留权限当作有效声明，取消回退保留当前授权草稿', async () => {
      const reserved = ['invoke:tool.job_list', chain, local, shared, read];
      const previous = {
        ...manifest, api: '^2.10', services: { ...baseServices, tools: [tool] },
        permissions: { required: ['tool:search'], optional: reserved },
      };
      const current = {
        ...plugin, manifest: {
          ...manifest, api: '^2.11', services: { ...baseServices, stores: [{ id: 'counts', name: '统计结果' }] },
          permissions: { required: [], optional: [local] },
        }, previous, services: { settings: {}, activeAccount: null, accounts: [], hasData: false },
      };
      ipc.mockResolvedValueOnce([current]);
      await render({ mobile });
      await click('管理');
      await act(async () => control('读写状态 · 统计结果 · counts').click());
      await click('回退版本');
      const dialog = document.querySelector('[role=dialog]')!;
      expect(dialog.textContent?.match(/当前版本不支持/g)).toHaveLength(reserved.length);
      expect(dialog.querySelector('[role=switch]')).toBeNull();
      await click('取消');
      expect(control('读写状态 · 统计结果 · counts').getAttribute('aria-checked')).toBe('true');
      await click('回退版本');
      ipc.mockResolvedValueOnce({ ...plugin, manifest: previous, grants: ['tool:search'] });
      await click('回退并启用');
      expect(ipc).toHaveBeenCalledWith('plugin_change', expect.objectContaining({ change: 'rollback', grants: ['tool:search'] }));
    });

    it('未声明、错误目标和不允许共享的权限都不能打开', async () => {
      const future = [
        chain, 'invoke:tool.job_list', 'invoke:tool.plugin:demo.text:search', 'invoke:tool.plugin:other:*',
        'invoke:tool.shell', 'store:future', shared, read,
      ];
      const dialog = await preview({
        ...manifest, api: '^2.11', services: {
          ...baseServices, tools: [tool], hooks: [{ event: 'toolChain', op: 4 }], chainTools: ['read_file'],
          callTools: ['plugin:demo.text:search', 'plugin:other:*', 'shell'],
          stores: [{ ...state, persist: false, share: false }], provides: [capability], requires: [sink],
        },
        permissions: { required: ['tool:search', local, offer, use], optional: future },
      });
      expect(dialog.textContent?.match(/当前版本不支持/g)).toHaveLength(future.length);
      expect(dialog.querySelector('[role=switch]')).toBeNull();
      expect(button('安装并启用')?.disabled).toBe(false);
    });

    it.each([
      { required: [local], optional: [storage, offer, shared, read, use] },
      { required: [storage, local, shared], optional: [offer, read, use] },
      { required: [read], optional: [use, local, storage, offer, shared] },
    ])('必需状态权限不能依赖可选授权 $required', async ({ required, optional }) => {
      const dialog = await preview({
        ...manifest, api: '^2.11', services: {
          ...baseServices, stores: [state], storeImports: [sink.id], provides: [capability], requires: [sink],
        }, permissions: { required, optional },
      });
      expect(dialog.textContent).toContain('未将依赖项列为必需权限');
      expect(button('安装并启用')?.disabled).toBe(true);
      expect(ipc.mock.calls.some(([name]) => name === 'plugin_install')).toBe(false);
    });
  });

  describe.each([false, true])('任务引擎正文权限（手机 %s）', (mobile) => {
    const engine = 'hook:agentEngine';
    const user = 'engine.userText';
    const reply = 'engine.replyText';

    async function preview(required: string[], optional: string[]) {
      const next: PluginManifest = {
        ...manifest, api: '^2.9', actions: [],
        services: { routes: [], settings: [], hooks: [{ event: 'agentEngine', op: 1 }] },
        permissions: { required, optional },
      };
      pick.mockResolvedValueOnce('engine.zip');
      ipc.mockResolvedValueOnce([])
        .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false });
      await render({ mobile });
      await click('导入插件');
      return next;
    }

    function control(label: string) {
      const el = document.querySelector<HTMLButtonElement>(`[role=switch][aria-label="${label}"]`);
      expect(el, label).not.toBeNull();
      return el!;
    }

    it('先授权接管任务，再分别授权本轮输入和答复。撤销接管后不保留正文授权', async () => {
      const next = await preview([], [user, engine, reply]);
      const parent = control('对话组合 · 接管任务流程');
      const input = control('任务引擎 · 读取本轮用户正文');
      const output = control('任务引擎 · 读取最终回复正文');
      const dialog = document.querySelector('[role=dialog]')!;
      for (const text of [
        '请先允许「对话组合 · 接管任务流程」', '用户输入或插话', '最终可见的回复正文', '仅交给当前组合选用的本插件',
        '转交给已授权的服务', '不包含内部推理、原始工具输出和附件',
      ]) expect(dialog.textContent).toContain(text);
      expect(input.disabled).toBe(true);
      expect(output.disabled).toBe(true);
      await act(async () => parent.click());
      expect(input.disabled).toBe(false);
      expect(output.disabled).toBe(false);
      expect(input.getAttribute('aria-checked')).toBe('false');
      await act(async () => input.click());
      expect(output.getAttribute('aria-checked')).toBe('false');
      await act(async () => output.click());
      expect(input.getAttribute('aria-checked')).toBe('true');
      expect(output.getAttribute('aria-checked')).toBe('true');
      await act(async () => parent.click());
      for (const item of [input, output]) {
        expect(item.disabled).toBe(true);
        expect(item.getAttribute('aria-checked')).toBe('false');
      }
      await act(async () => parent.click());
      await act(async () => output.click());
      expect(input.getAttribute('aria-checked')).toBe('false');
      const grants = [engine, reply];
      ipc.mockResolvedValueOnce({ ...plugin, manifest: next, grants });
      await click('安装并启用');
      expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
    });

    it('必需的引擎和用户正文不连带授权可选答复', async () => {
      const grants = [engine, user];
      const next = await preview(grants, [reply]);
      const output = control('任务引擎 · 读取最终回复正文');
      expect(output.disabled).toBe(false);
      expect(output.getAttribute('aria-checked')).toBe('false');
      expect(document.querySelectorAll('[role=dialog] [role=switch]')).toHaveLength(1);
      ipc.mockResolvedValueOnce({ ...plugin, manifest: next, grants });
      await click('安装并启用');
      expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
    });

    it('引擎本身可选时不能要求正文必需', async () => {
      await preview([reply], [engine]);
      expect(document.body.textContent).toContain('未将「接管任务流程」列为必需权限');
      expect(button('安装并启用')?.disabled).toBe(true);
      await act(async () => control('对话组合 · 接管任务流程').click());
      expect(button('安装并启用')?.disabled).toBe(true);
      expect(ipc.mock.calls.some(([name]) => name === 'plugin_install')).toBe(false);
    });
  });

  it.each([false, true])('任务引擎、历史正文、上下文编排和工具清单须分别授权并在组合中启用（手机 %s）', async (mobile) => {
    const events = ['agentEngine', 'historyView', 'contextAssembly', 'toolRegistry'] as const;
    const next: PluginManifest = {
      ...manifest, api: '^2.9', actions: [],
      services: { routes: [], settings: [], hooks: events.map((event, i) => ({ event, op: i + 1 })) },
      permissions: { required: [], optional: events.map((event) => `hook:${event}`) },
    };
    const grants = ['hook:contextAssembly', 'hook:toolRegistry'];
    pick.mockResolvedValueOnce('controls.zip');
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false })
      .mockResolvedValueOnce({
        ...plugin, manifest: next, grants,
        services: { accounts: [], activeAccount: null, settings: {}, hasData: false },
      });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    for (const text of [
      '加入组合', '可能产生额外费用', '每个组合只能选一个任务引擎', '可读取已完成旧轮次',
      '消息正文可能包含你粘贴的敏感信息', '估算长度，不读取正文', '子任务继承限制', '原有审批仍有效',
    ]) expect(dialog.textContent).toContain(text);
    const switches = [...dialog.querySelectorAll<HTMLButtonElement>('[role=switch]')];
    expect(switches.map((item) => item.getAttribute('aria-label'))).toEqual([
      '对话组合 · 接管任务流程', '对话组合 · 编排历史轮次', '对话组合 · 组装模型上下文', '对话组合 · 编排可用工具',
    ]);
    for (const item of switches.slice(2)) await act(async () => item.click());
    expect(switches.map((item) => item.getAttribute('aria-checked'))).toEqual(['false', 'false', 'true', 'true']);
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
    expect(host.textContent).toContain('对话组合 · 已授权 2/4');
    expect(host.textContent).not.toContain('自动运行 · 已授权');
  });

  it.each([false, true])('对话组合的请求、分段回复、工具策略、输出处理与多角色分别授权（手机 %s）', async (mobile) => {
    const events = ['modelRequest', 'replyStream', 'toolPolicy', 'toolOutput', 'agentTeam'] as const;
    const next: PluginManifest = {
      ...manifest, api: '^2.8', actions: [],
      services: {
        routes: [], settings: [], hooks: events.map((event, i) => ({ event, op: i + 1 })),
        outputTools: ['web_search', 'job_list'], shareOutput: true,
        tools: [{ id: 'search', name: '查找', description: '查询记录', parameters: { type: 'object' }, op: 6 }],
      },
      permissions: { required: [], optional: [...events.map((event) => `hook:${event}`), 'tool:search', 'output.share'] },
    };
    const grants = ['hook:replyStream', 'hook:toolOutput'];
    pick.mockResolvedValueOnce('controls.zip');
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false })
      .mockResolvedValueOnce({
        ...plugin, manifest: next, grants,
        services: { accounts: [], activeAccount: null, settings: {}, hasData: false },
      });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    for (const text of [
      '加入组合', '不读取正文', '消息正文可能包含你粘贴的敏感信息', '分段读取和改写', '重跑命令',
      'web_search、job_list', '原始记录保留', '每项都要你确认', '可能产生费用', '接收方可能保存或转发',
    ]) expect(dialog.textContent).toContain(text);
    const switches = [...dialog.querySelectorAll<HTMLButtonElement>('[role=switch]')];
    expect(switches).toHaveLength(7);
    expect(switches.every((item) => item.getAttribute('aria-checked') === 'false')).toBe(true);
    for (const label of [
      '控制模型请求', '分段处理模型回复', '调整工具超时与重试', '加工指定工具的输出', '编排多角色子任务',
    ]) {
      const matches = switches.filter((item) => item.getAttribute('aria-label') === `对话组合 · ${label}`);
      expect(matches).toHaveLength(1);
      if (label === '分段处理模型回复' || label === '加工指定工具的输出') await act(async () => matches[0].click());
    }
    expect(dialog.querySelector('[aria-label="向处理插件分享工具文字"]')?.getAttribute('aria-checked')).toBe('false');
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
    expect(host.textContent).toContain('对话组合 · 已授权 2/5');
    expect(host.textContent).not.toContain('自动运行 · 已授权');
  });

  it.each([false, true])('主动申请逐项授权，撤销模型调用申请保留手动按钮和另一项主动申请（手机 %s）', async (mobile) => {
    vi.stubEnv('TAURI_ENV_PLATFORM', mobile ? 'android' : 'windows');
    const operations = Object.keys(serviceOperations);
    const next: PluginManifest = {
      ...manifest, api: '^2.16',
      services: { routes: [], settings: [], hostOperations: operations },
      ui: [{
        id: 'ask', label: '问模型', slot: 'agent.input.right',
        view: { kind: 'host', operation: 'model.ask', label: '询问', input: '你好' },
      }],
      permissions: { required: ['ui:ask'], optional: ['host:model.ask', ...operations.map((op) => `invoke:${op}`)] },
    };
    const conversation = ['objects.current', 'objects.list', 'objects.open', 'objects.create', 'task.context'] as const;
    const invocations = conversation.map((op) => `invoke:${op}`);
    const selected = ['ui:ask', 'host:model.ask', 'invoke:model.ask', 'invoke:terminal.inspect', ...invocations];
    const remaining = ['ui:ask', 'host:model.ask', 'invoke:terminal.inspect', ...invocations.slice(0, -1)];
    const installed = { ...plugin, manifest: next, services: { accounts: [], activeAccount: null, settings: {}, hasData: false } };
    pick.mockResolvedValueOnce('service.zip');
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false })
      .mockResolvedValueOnce({ ...installed, grants: selected })
      .mockResolvedValueOnce({ ...installed, revision: 'r2', grants: remaining });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    for (const text of [
      '每次仍需你核对目标并确认', '可能产生费用', '记忆会交给插件', '命令须通过风险检查',
      '另行确认要分享的指标', '消耗额度', '文件名可能包含敏感信息',
      '引用 {kind,id} 仅用于标识对象，不代表访问授权', '标题和引用', '工作目录和附加文字',
      '只影响当前会话中同一连接上的后续任务', '不改变正在运行的任务',
    ]) expect(dialog.textContent).toContain(text);
    const toggle = (label: string) => document.querySelector<HTMLButtonElement>(`[role=switch][aria-label="${label}"]`)!;
    for (const { label } of Object.values(serviceOperations)) {
      expect(toggle('主动申请 · ' + label).getAttribute('aria-checked')).toBe('false');
    }
    const manual = '应用操作 · 调用当前模型';
    const ask = '主动申请 · ' + serviceOperations['model.ask'].label;
    const inspect = '主动申请 · ' + serviceOperations['terminal.inspect'].label;
    await act(async () => toggle(manual).click());
    expect(toggle(ask).getAttribute('aria-checked')).toBe('false');
    for (const label of [ask, inspect]) await act(async () => toggle(label).click());
    for (const op of conversation) {
      const { label, target } = serviceOperations[op];
      expect(target).toBe('conversation');
      expect(toggle('应用操作 · ' + label)).toBeNull();
      await act(async () => toggle('主动申请 · ' + label).click());
    }
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants: selected }));
    expect(host.textContent).toContain(`主动申请 · 已授权 ${2 + conversation.length}/${operations.length}`);
    await click('管理');
    await act(async () => toggle(ask).click());
    await act(async () => toggle('主动申请 · ' + serviceOperations['task.context'].label).click());
    expect(toggle(manual).getAttribute('aria-checked')).toBe('true');
    expect(toggle(inspect).getAttribute('aria-checked')).toBe('true');
    await click('保存权限');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({ change: 'permissions', grants: remaining }));
    expect(host.textContent).toContain(`主动申请 · 已授权 ${conversation.length}/${operations.length}`);
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_inspect', 'plugin_install', 'plugin_change']);
  });

  it.each([false, true])('必需的主动申请公开费用风险，授予工具分享不会允许加工其他工具（手机 %s）', async (mobile) => {
    const next: PluginManifest = {
      ...manifest, api: '^2.8', actions: [],
      services: {
        routes: [], settings: [], hostOperations: ['image.generate'], shareOutput: true,
        hooks: [{ event: 'toolOutput', op: 1 }], outputTools: ['plugin:sample.reader:weather'],
        tools: [{ id: 'search', name: '查找', description: '查询记录', parameters: { type: 'object' }, op: 2 }],
      },
      permissions: { required: ['invoke:image.generate', 'tool:search'], optional: ['output.share', 'hook:toolOutput'] },
    };
    const grants = [...next.permissions.required, 'output.share'];
    pick.mockResolvedValueOnce('sharing.zip');
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false })
      .mockResolvedValueOnce({ ...plugin, manifest: next, grants });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.textContent).toContain('主动申请 · ' + serviceOperations['image.generate'].label);
    expect(dialog.textContent).toContain('可能消耗额度或产生费用');
    expect(dialog.textContent).toContain('plugin:sample.reader:weather');
    expect(dialog.querySelectorAll('[role=switch]')).toHaveLength(2);
    const share = dialog.querySelector<HTMLButtonElement>('[aria-label="向处理插件分享工具文字"]')!;
    await act(async () => share.click());
    expect(dialog.querySelector('[aria-label="对话组合 · 加工指定工具的输出"]')?.getAttribute('aria-checked')).toBe('false');
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
  });

  it.each([false, true])('旧包预留的主动申请、引擎正文和工具分享权限没有明确声明时仍不可授权（手机 %s）', async (mobile) => {
    const old: PluginManifest = {
      ...manifest, api: '^2.7', actions: [],
      services: {
        routes: [], settings: [],
        tools: [{ id: 'search', name: '查找', description: '查询记录', parameters: { type: 'object' }, op: 1 }],
      },
      permissions: { required: [], optional: [
        'tool:search', 'output.share', 'invoke:model.ask', 'hook:agentEngine', 'engine.userText', 'engine.replyText',
      ] },
    };
    pick.mockResolvedValueOnce('old.zip');
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest: old, digest: plugin.digest, current: null, downgrade: false })
      .mockResolvedValueOnce({ ...plugin, manifest: old, grants: ['tool:search'] });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.textContent?.match(/当前版本不支持/g)).toHaveLength(5);
    const switches = dialog.querySelectorAll<HTMLButtonElement>('[role=switch]');
    expect(switches).toHaveLength(1);
    await act(async () => switches[0].click());
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants: ['tool:search'] }));
  });

  it.each([false, true])('对话组合的七个新权限单独同意，授权改写输入和处理结果不放开历史或工具调用（手机 %s）', async (mobile) => {
    const events = [
      'promptSections', 'historyText', 'requestTransform', 'replyTransform', 'toolPlan', 'toolResult', 'agentDriver',
    ] as const;
    const next: PluginManifest = {
      ...manifest, api: '^2.7', actions: [],
      services: { routes: [], settings: [], hooks: events.map((event, i) => ({ event, op: i + 1 })) },
      permissions: { required: [], optional: events.map((event) => `hook:${event}`) },
    };
    const grants = ['hook:requestTransform', 'hook:toolResult'];
    pick.mockResolvedValueOnce('hooks.zip');
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false })
      .mockResolvedValueOnce({
        ...plugin, manifest: next, grants,
        services: { accounts: [], activeAccount: null, settings: {}, hasData: false },
      });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    for (const text of [
      '加入组合', '消息正文可能包含你粘贴的敏感信息', '对话中保留原输入', '实际变更须经确认',
      '不会收到原始命令输出', '工具和模型调用可能产生费用',
    ]) expect(dialog.textContent).toContain(text);
    const switches = [...dialog.querySelectorAll<HTMLButtonElement>('[role=switch]')];
    expect(switches).toHaveLength(7);
    expect(switches.every((item) => item.getAttribute('aria-checked') === 'false')).toBe(true);
    for (const label of ['组装提示词', '整理历史正文', '改写模型输入', '改写模型回复', '调整工具调用', '处理工具结果', '决定下一步']) {
      const matches = switches.filter((item) => item.getAttribute('aria-label') === `对话组合 · ${label}`);
      expect(matches).toHaveLength(1);
      if (label === '改写模型输入' || label === '处理工具结果') await act(async () => matches[0].click());
    }
    await click('安装并启用');
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_inspect', 'plugin_install']);
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
    expect(host.textContent).toContain('对话组合 · 已授权 2/7');
  });

  it.each(['windows', 'android'])('安装预览只提示本机可共享的组件（%s）', async (platform) => {
    const consumer: PluginManifest = {
      ...manifest, permissions: { required: ['component.use:chart'], optional: [] },
      ui: [{ id: 'panel', label: '概览', slot: 'app.status', view: { kind: 'component', id: 'chart', version: '^1' } }],
    };
    const preview = async (share: boolean, supported: string) => {
      const installed: InstalledPlugin = {
        ...plugin, manifest: {
          ...manifest, id: 'demo.chart', permissions: { required: ['ui:chart'], optional: share ? ['component.share:chart'] : [] },
          ui: [{ id: 'chart', label: '图表', slot: 'ui.component', version: '1.0.0', platforms: [supported] }],
        },
      };
      await act(async () => root.render(<ProviderInstallReview manifest={consumer} installed={[installed]} platform={platform} />));
      return host.textContent;
    };
    expect(await preview(true, platform)).toContain('检查版本和授权');
    expect(await preview(false, platform)).toContain('缺少提供方');
    expect(await preview(true, platform === 'windows' ? 'android' : 'windows')).toContain('缺少提供方');
  });

  it.each([false, true])('只有提供方、卸载最后一个插件后都保留 Marcel 协作设置（手机 %s）', async (mobile) => {
    const offer = { id: 'marcel.editor.save', name: '编辑器保存', version: '1.0.0', op: 3 };
    const permission = 'provide:' + offer.id;
    const installed = {
      ...plugin, grants: [permission], services: { settings: {}, accounts: [], activeAccount: null, hasData: false },
      manifest: {
        ...manifest, permissions: { required: [permission], optional: [] },
        services: { routes: [], settings: [], provides: [offer] },
      },
    };
    const row: ExchangeBinding = {
      consumerId: 'native:marcel', consumerName: 'Marcel', consumerRevision: '1.0.0',
      kind: 'capability', id: offer.id, name: offer.name, version: '^1', description: '只接收修改时间。',
      granted: true, required: false, selection: '', pluginId: null, revision: null, providerName: null,
      problem: null, waitingForDependencies: false,
      candidates: [{ pluginId: manifest.id, name: manifest.name, revision: installed.revision, version: offer.version, problem: null }],
    };
    ipc.mockResolvedValueOnce([installed]).mockResolvedValueOnce([]);
    exchange.mockResolvedValueOnce([row]).mockResolvedValueOnce([{
      ...row, pluginId: manifest.id, providerName: manifest.name, candidates: [], selection: 'old', problem: '插件已卸载',
    }]);
    await render({ mobile });
    const picker = () => host.querySelector<HTMLButtonElement>('button[aria-label^="编辑器保存提供方 · Marcel"]');
    expect(picker()?.disabled).toBe(false);
    await render({ mobile, active: false });
    expect(picker()).toBeNull();
    await render({ mobile });
    expect(button('管理')).toBeUndefined();
    expect(picker()?.textContent).toContain('原选择已失效');
    expect(picker()?.disabled).toBe(false);
    expect(host.textContent).toContain('恢复内置服务');
  });

  it.each([false, true])('纯界面组件可以在本机选择提供方，不要求后端服务（手机 %s）', async (mobile) => {
    const required = ['ui:panel', 'component.use:chart'];
    const current: InstalledPlugin = {
      ...plugin, grants: required,
      manifest: {
        ...manifest, api: '^2.12', runtime: 'ui', actions: [], permissions: { required, optional: [] },
        ui: [{ id: 'panel', label: '概览', slot: 'app.status', view: { kind: 'component', id: 'chart', version: '^1' } }],
      },
    };
    ipc.mockResolvedValueOnce([current]);
    exchange.mockResolvedValueOnce([{
      consumerId: manifest.id, consumerRevision: current.revision, consumerName: manifest.name,
      id: 'chart', name: 'chart', kind: 'component', version: '^1', required: true, granted: true,
      pluginId: null, revision: null, candidates: [], selection: '', waitingForDependencies: false,
      providerName: null, problem: null,
    }]);
    await render({ mobile });
    expect(exchange).toHaveBeenCalledOnce();
    expect(host.textContent).toContain('使用组件');
    expect(host.textContent).toContain('本机没有可用的组件提供方');
    await click('管理');
    expect(document.querySelector('[role=dialog]')?.textContent).toContain('使用组件 · chart');
  });

  it.each([false, true])('后台连接须单独授权存储、网络和服务，预览不启动（手机 %s）', async (mobile) => {
    const next: PluginManifest = {
      ...manifest, api: '^2.13', actions: [],
      permissions: { required: [], optional: ['storage.local', 'network:feed', 'job:inbox', 'automation:up'] },
      services: {
        settings: [], routes: [{ id: 'feed', name: '消息源', endpoint: 'https://example.invalid/feed', method: 'GET', stream: 'http', useAccount: false }],
        jobs: [{ id: 'inbox', name: '订阅', op: 2, service: { start: 'auto', background: true, restore: true, route: 'feed' } }],
        automations: [{ id: 'up', name: '恢复', op: 3, event: 'networkOnline' }],
      },
    };
    pick.mockResolvedValueOnce('offline.zip');
    ipc.mockResolvedValueOnce([]).mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    for (const text of ['启用后自动启动', '持续连接', '网络恢复', '可能增加耗电和流量']) {
      expect(dialog.textContent).toContain(text);
    }
    const toggles = [...dialog.querySelectorAll<HTMLButtonElement>('[role=switch]')];
    const service = toggles.find((item) => item.getAttribute('aria-label') === '后台服务 · 订阅 · inbox')!;
    expect(service.disabled).toBe(true);
    await act(async () => toggles[0].click());
    expect(service.disabled).toBe(true);
    await act(async () => toggles[1].click());
    expect(service.disabled).toBe(false);
    await act(async () => service.click());
    await act(async () => toggles[1].click());
    expect(service.getAttribute('aria-checked')).toBe('false');
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_inspect']);
  });

  it.each([false, true])('对话控制和自动化分别说明触发条件，按任务授权，安装不触发操作（手机 %s）', async (mobile) => {
    const next: PluginManifest = {
      ...manifest, api: '^2.6', actions: [],
      services: {
        routes: [], settings: [],
        hooks: [
          { event: 'agentMode', op: 1 }, { event: 'agentContext', op: 2 }, { event: 'workflow', op: 3 },
        ],
        automations: [
          { id: 'period', name: '定期更新', event: 'timer', intervalSeconds: 60, op: 4 },
          { id: 'files', name: '更新索引', event: 'filesChanged', op: 5 },
          { id: 'up', name: '上线', event: 'connected', op: 6 },
          { id: 'down', name: '离开', event: 'disconnected', op: 7 },
        ],
      },
      permissions: {
        required: [],
        optional: ['hook:agentMode', 'hook:agentContext', 'hook:workflow',
          'automation:period', 'automation:files', 'automation:up', 'automation:down'],
      },
    };
    const grants = ['hook:workflow', 'automation:files'];
    pick.mockResolvedValueOnce('routine.zip');
    ipc.mockResolvedValueOnce([])
      .mockResolvedValueOnce({ manifest: next, digest: plugin.digest, current: null, downgrade: false })
      .mockResolvedValueOnce({
        ...plugin, manifest: next, grants,
        services: { accounts: [], activeAccount: null, settings: {}, hasData: false },
      });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    for (const text of [
      '加入组合', '不能跳过命令审批', '不会收到历史原文', '可能产生费用的子任务',
      '每 60 秒', '休眠或退出', '在文件管理器改动远程文件后', 'SSH 连接成功后', 'SSH 断开后',
      '不提供主机地址、文件路径或内容',
    ]) expect(dialog.textContent).toContain(text);
    const switches = [...dialog.querySelectorAll<HTMLButtonElement>('[role=switch]')];
    expect(switches).toHaveLength(7);
    expect(switches.every((item) => item.getAttribute('aria-checked') === 'false')).toBe(true);
    for (const label of ['对话组合 · 任务流程', '自动运行 · 更新索引 · files']) {
      await act(async () => switches.find((item) => item.getAttribute('aria-label') === label)!.click());
    }
    await click('安装并启用');
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_inspect', 'plugin_install']);
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants }));
    expect(host.textContent).toContain('对话组合 · 已授权 1/3');
    expect(host.textContent).toContain('在对话模式菜单的「插件组合」中选用');
    expect(host.textContent).toContain('本机自动化 · 已授权 1/4');
    expect(host.textContent).not.toContain('自动运行 · 已授权');
  });

  it.each([false, true])('仅有扩展的包逐项授权，展示网络、工具、自动触发和文件风险（手机 %s）', async (mobile) => {
    const extension: PluginManifest = {
      ...manifest, api: '^2.3', actions: [],
      services: {
        routes: [{ id: 'send', method: 'POST', endpoint: 'https://api.example.com/record', name: '提交', useAccount: false }],
        settings: [],
        tools: [
          { id: 'lookup', name: '查询', description: '查询资料', parameters: { type: 'object' }, op: 1 },
          { id: 'check', name: '查询', description: '查询状态', parameters: { type: 'object' }, op: 2 },
        ],
        providers: [{ kind: 'memory', op: 3 }],
        hooks: [{ event: 'beforeTool', op: 4 }, { event: 'userMessage', op: 5 }],
      },
      permissions: {
        required: ['tool:lookup', 'network:send'],
        optional: ['tool:check', 'provider:memory', 'hook:beforeTool', 'hook:userMessage', 'files.read', 'files.write'],
      },
    };
    pick.mockResolvedValueOnce('tools.zip');
    ipc.mockResolvedValueOnce([]).mockResolvedValueOnce({
      manifest: extension, digest: plugin.digest, current: null, downgrade: false,
    });
    const grants = ['tool:lookup', 'network:send', 'tool:check', 'files.read', 'provider:memory', 'hook:beforeTool'];
    ipc.mockResolvedValueOnce({
      ...plugin, manifest: extension, grants,
      services: { accounts: [], activeAccount: null, settings: {}, hasData: false },
    });
    await render({ mobile });
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    for (const explanation of [
      'Agent 工具 · 查询 · lookup', '查询资料', '审批规则', '可能上传到已授权的服务',
      '不能指定设备路径', '服务端写入', 'https://api.example.com/record', '手动选用后生效',
      '无需逐次确认', '读取工具名和参数', '改写记录和发给模型的正文',
    ]) expect(dialog.textContent).toContain(explanation);
    const switches = [...dialog.querySelectorAll<HTMLButtonElement>('[role=switch]')];
    expect(switches).toHaveLength(6);
    expect(switches.every((item) => item.getAttribute('aria-checked') === 'false')).toBe(true);
    for (const name of ['Agent 工具 · 查询 · check', '读取你选择的文件', '提供服务 · 长期记忆', '自动运行 · 执行工具前']) {
      await act(async () => switches.find((item) => item.getAttribute('aria-label') === name)!.click());
    }
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', {
      path: 'tools.zip', digest: plugin.digest, expectedRevision: null, grants, requestId: expect.any(String),
    });
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_inspect', 'plugin_install']);
    expect(host.textContent).toContain('Agent 工具 · 已授权 2/2');
    expect(host.textContent).toContain('自动运行 · 已授权 1/2');
    expect(button('试运行')).toBeUndefined();
    await click('管理');
    expect(document.querySelector('[role=dialog]')?.textContent).toContain('需要重新选择');
    expect(document.querySelector('[role=dialog]')?.textContent).toContain('「插件组合」');
    await click('卸载');
    const warning = document.querySelector('[role=dialog]')!.textContent;
    expect(warning).toContain('原始安装文件和已生成的附件会保留');
    expect(warning).toContain('设备存储 → 本机插件附件');
    await click('取消');
    expect(ipc).toHaveBeenCalledTimes(3);
  });

  it('旧服务插件预留的扩展权限均不可授予', async () => {
    const old = {
      ...manifest, api: '^2.2', services: { settings: [], routes: [] },
      permissions: { required: [], optional: ['tool:read', 'provider:webFetch', 'hook:afterTool', 'files.read', 'files.write', 'ui:page'] },
    };
    ipc.mockResolvedValueOnce([{ ...plugin, manifest: old, enabled: false }]);
    await render();
    await click('启用与管理');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.querySelector('[role=switch]')).toBeNull();
    expect(dialog.textContent?.match(/当前版本不支持/g)).toHaveLength(6);
  });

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

  it.each([false, true])('按需模型可选不等于已获准发往任何地址（手机 %s）', async (mobile) => {
    const multi = multiModelPlugin();
    multi.manifest.modelProvider = null;
    multi.manifest.api = '^2.16';
    multi.manifest.services!.modelProviders![0].route = '$network';
    multi.manifest.services!.resources = ['credentials', 'responseHeaders', 'network'];
    multi.manifest.permissions.optional.push('credentials.local', 'network.responseHeaders');
    multi.manifest.permissions.required.push('network.request');
    multi.grants.push('network.request');
    const { mockIPC } = await import('@tauri-apps/api/mocks');
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    vi.stubGlobal('__TAURI_EVENT_PLUGIN_INTERNALS__', {});
    mockIPC(ipc, { shouldMockEvents: true });
    ipc.mockResolvedValueOnce([multi]).mockResolvedValueOnce([]);
    await render({ mobile });
    expect(ipc.mock.calls).toEqual([
      ['plugin_list'],
      ['plugin_resource_grants', { id: multi.manifest.id, revision: multi.revision }],
    ]);
    expect(host.textContent).toContain('当前没有临时授权');
    expect(host.textContent).toContain('模型供应商 · 可选 2/3');
    expect(host.textContent).toContain('目标地址和请求方法须另行确认');
    expect(host.textContent).not.toContain('模型供应商 · 已授权');
  });

  it.each([false, true])('只有额外供应商时也能查看每个模型地址及授权，管理页指引添加渠道（手机 %s）', async (mobile) => {
    const multi = multiModelPlugin();
    multi.manifest.modelProvider = null;
    ipc.mockResolvedValueOnce([multi]);
    await render({ mobile });
    expect(host.textContent).toContain('模型供应商 · 已授权 2/3');
    expect(host.textContent).toContain('添加渠道');
    await click('管理');
    const permissions = document.querySelector('[aria-label="插件权限"]')!;
    expect(permissions.textContent).toContain('提供模型服务');
    expect(permissions.textContent).toContain('团队（team）');
    expect(permissions.textContent).toContain('https://work.example.com/chat');
    expect(permissions.textContent).toContain('https://paid.example.com/chat');
    expect(permissions.querySelector('[aria-label="访问服务 · 团队模型"]')?.getAttribute('aria-checked')).toBe('true');
    expect(permissions.querySelector('[aria-label="访问服务 · 付费模型"]')?.getAttribute('aria-checked')).toBe('false');
    expect(button('设置密钥')).toBeUndefined();
    expect(ipc).toHaveBeenCalledOnce();
  });

  it('换包时提示默认服务移除、供应商地址变更及账号使用变化', async () => {
    const current = multiModelPlugin();
    const next = multiModelPlugin().manifest;
    next.modelProvider = null;
    next.services!.routes.find((route) => route.id === 'work')!.endpoint = 'https://new.example.com/chat';
    next.services!.routes.find((route) => route.id === 'free')!.useAccount = true;
    pick.mockResolvedValueOnce('new.zip');
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce({
      current, manifest: next, digest: 'new', downgrade: false,
    });
    await render();
    await click('导入插件');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.textContent).toContain('此版本不再提供默认模型服务');
    expect(dialog.textContent).toContain('模型供应商「团队」（team）的请求地址将更改');
    expect(dialog.textContent).toContain('https://work.example.com/chat');
    expect(dialog.textContent).toContain('https://new.example.com/chat');
    expect(dialog.textContent).toContain('模型供应商「公共」（public）的凭据使用方式将更改');
    expect(ipc).toHaveBeenCalledTimes(2);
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
      expect(document.body.textContent).toContain('停用、换包、回退或修复损坏的授权会清除模型密钥');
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
    expect(document.body.textContent).toContain('保存权限会保留当前模型密钥');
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

  it.each([false, true])('保留模型密钥时保存失败可重试，停用仍需确认清除（手机 %s）', async (mobile) => {
    const current = { ...modelPlugin, hasModelKey: true };
    const next = { ...current, revision: 'r2', grants: [...current.grants, 'host.info'] };
    ipc.mockResolvedValueOnce([current])
      .mockRejectedValueOnce({ kind: 'Other', message: '无法保留模型密钥，请检查系统密钥链' })
      .mockResolvedValueOnce(next)
      .mockResolvedValueOnce({ ...modelPlugin, enabled: false, revision: 'r3', grants: [] });
    await render({ mobile });
    await click('管理');
    await act(async () => document.querySelector<HTMLButtonElement>('[role=switch]')!.click());
    await click('保存权限');
    expect(document.querySelector('[role=alert]')?.textContent).toContain('无法保留模型密钥');
    expect(document.querySelector('[role=switch]')?.getAttribute('aria-checked')).toBe('true');
    expect(host.textContent).not.toContain('已更新权限');
    await click('保存权限');
    for (const call of [2, 3]) {
      expect(ipc).toHaveBeenNthCalledWith(call, 'plugin_change', expect.objectContaining({
        id: current.manifest.id, revision: 'r1', change: 'permissions', grants: next.grants,
      }));
    }
    expect(host.textContent).toContain('已更新权限');
    await click('管理');
    expect(document.body.textContent).toContain('密钥已保存');
    await click('停用插件');
    expect(document.body.textContent).toContain('会清除当前模型密钥');
    expect(ipc).toHaveBeenCalledTimes(3);
    await click('确认停用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({
      id: next.manifest.id, revision: next.revision, change: 'disable', grants: [],
    }));
  });

  it('修复损坏的模型授权时不能根据不可见的密钥状态省去确认', async () => {
    const broken = { ...modelPlugin, grants: [], problem: '授权记录无法读取', needsRegrant: true };
    ipc.mockResolvedValueOnce([broken]).mockResolvedValueOnce({ ...modelPlugin, revision: 'r2' });
    await render();
    await click('重新授权');
    await click('授权并启用');
    expect(document.body.textContent).toContain('如已保存模型密钥');
    expect(ipc).toHaveBeenCalledTimes(1);
    await click('确认重新授权');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({
      id: broken.manifest.id, revision: broken.revision, change: 'enable', grants: ['model.provider'],
    }));
    expect(host.textContent).toContain('已重新授权并启用');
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
    expect(providers).not.toHaveBeenCalled();
    ipc.mockResolvedValueOnce([]);
    await render();
    pick.mockResolvedValueOnce(null);
    await click('导入插件');
    expect(pick).toHaveBeenCalledWith(expect.objectContaining({
      filters: [{ name: 'Marcel 插件', extensions: ['marcel-plugin', 'zip'] }],
    }));
    expect(ipc.mock.calls).toEqual([['plugin_list']]);
    expect(providers).toHaveBeenCalledOnce();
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
      expect.objectContaining({ change: 'permissions', revision: 'r3', grants: ['host.info'] }),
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

describe('插件服务与账号入口', () => {
  const logged = accountPlugin(modelPlugin.manifest.id);
  const loggedOut: InstalledPlugin = {
    ...logged, services: { ...logged.services!, accounts: [], activeAccount: null },
  };
  const alias = () => document.querySelector<HTMLInputElement>('[aria-label=插件账号] input:not([type=password])')!;
  const sheet = () => document.querySelector<HTMLElement>('[role=dialog]')!;
  const toggle = async (index: number) => act(async () =>
    sheet().querySelectorAll<HTMLButtonElement>('[role=switch]')[index].click());

  const ui = {
    pluginId: logged.manifest.id, pluginName: logged.manifest.name, revision: logged.revision,
    contribution: {
      id: 'quota', label: '额度', slot: 'settings.page',
      view: { kind: 'button', label: '检查', action: 'quota' },
    },
  } as const;
  const grants = [...logged.grants, 'storage.local', 'ui:quota'];
  const uiPlugin = {
    ...logged, grants,
    manifest: {
      ...logged.manifest, api: '^2.4', ui: [ui.contribution],
      permissions: { required: grants, optional: ['network:quota'] },
    },
  };

  it('取消和失败后也更新账号与存储摘要，较早的读取不能覆盖新状态或重置设置草稿', async () => {
    const earlier = deferred<ServiceState>();
    const expired = {
      ...logged.services!, hasData: true,
      accounts: logged.services!.accounts.map((account) => ({ ...account, needsLogin: true })),
    };
    ipc.mockResolvedValueOnce([uiPlugin])
      .mockRejectedValueOnce({ kind: 'Cancelled' }).mockReturnValueOnce(earlier.promise)
      .mockRejectedValueOnce({ kind: 'Other' }).mockResolvedValueOnce(expired);
    await render();
    await click('插件设置');
    await input('尚未保存');
    const field = sheet().querySelector('textarea')!;
    for (const kind of ['Cancelled', 'Other']) {
      await act(async () => {
        await expect(runPluginUi(ui, 'quota', '', kind)).rejects.toMatchObject({ kind });
      });
    }
    expect(button('清除数据')).toBeDefined();
    expect(host.textContent).toContain('账号已失效');
    await act(async () => earlier.resolve(logged.services!));
    expect(button('清除数据')).toBeDefined();
    expect(host.textContent).toContain('账号已失效');
    expect(field.isConnected).toBe(true);
    expect(field.value).toBe('尚未保存');
    expect(sheet().textContent).toContain('有未保存的修改');
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual([
      'plugin_list', 'plugin_ui_run', 'plugin_ui_service_state', 'plugin_ui_run', 'plugin_ui_service_state',
    ]);
  });

  it('设置区不可见、修订已变化或没有服务时不为插件操作读取任何服务信息', async () => {
    ipc.mockResolvedValueOnce([uiPlugin, plugin]).mockResolvedValue({ output: 'ok' });
    await render();
    await act(async () => {
      await runPluginUi({ ...ui, revision: 'old' }, 'quota', '', 'old');
      await runPluginUi({ ...ui, pluginId: plugin.manifest.id, revision: plugin.revision }, 'echo', '', 'plain');
    });
    await render({ active: false });
    await act(async () => { await runPluginUi(ui, 'quota', '', 'hidden'); });
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_ui_run', 'plugin_ui_run', 'plugin_ui_run']);
  });

  it.each([false, true])('2.8 的网络能力逐项展示，同一地址的不同服务不合并权限，登录只列已授权范围（手机 %s）', async (mobile) => {
    const { manifest } = accountPlugin(loggedOut.manifest.id);
    manifest.api = '^2.8';
    const routes = manifest.services!.routes;
    const endpoint = routes[0].endpoint;
    routes[0] = {
      ...routes[0], method: 'POST', pathKeys: ['project', 'channel'], queryKeys: ['页码'],
      headerKeys: ['X-Request-Id'], bodyFormat: 'form', cookies: true,
    };
    routes[1] = { ...routes[1], endpoint, method: 'GET', stream: 'websocket' };
    routes.push({
      id: 'report', name: '看报告', endpoint, method: 'POST', useAccount: true,
      bodyFormat: 'binary', stream: 'http', pathKeys: ['private-report'],
    });
    manifest.permissions.optional.push('network:report');
    const installed = { ...loggedOut, manifest, grants: [...loggedOut.grants, 'network:quota'] };
    pick.mockResolvedValueOnce('service.zip');
    ipc.mockResolvedValueOnce([]).mockResolvedValueOnce({
      manifest, digest: installed.digest, current: null, downgrade: false,
    }).mockResolvedValueOnce(installed);
    await render({ mobile });
    await click('导入插件');
    const panel = sheet();
    for (const text of [
      '追加路径段 "project"、"channel"', '查询参数 "页码"', '请求头 "X-Request-Id"',
      '提交表单数据', '仅在本次操作中', 'Cookie', 'WebSocket 双向连接', 'HTTP 流式接收',
      '可能消耗流量并产生费用', '可发送二进制数据', '"private-report"',
    ]) expect(panel.textContent).toContain(text);
    expect(panel.querySelector('[aria-label="访问服务 · 查询额度"]')?.getAttribute('aria-checked')).toBe('false');
    await toggle(0);
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', expect.objectContaining({ grants: installed.grants }));
    await click('插件设置');
    const account = sheet().querySelector('[aria-label=插件账号]')!;
    expect(account.textContent!.split(endpoint)).toHaveLength(2);
    const rows = [...account.querySelectorAll('p')];
    const form = rows.find((p) => p.textContent === 'POST · 模型目录')!.parentElement!;
    const socket = rows.find((p) => p.textContent === 'GET · 查询额度')!.parentElement!;
    expect(form.textContent).toContain('提交表单数据');
    expect(form.textContent).toContain('Cookie');
    expect(form.textContent).not.toContain('WebSocket');
    expect(socket.textContent).toContain('WebSocket 双向连接');
    expect(socket.textContent).not.toContain('Cookie');
    expect(account.textContent).not.toContain('二进制数据');
    expect(account.textContent).not.toContain('private-report');
    expect(account.textContent).not.toContain('HTTP 流式接收');
  });

  it.each([false, true])('逐项披露授权和换令牌地址，未勾选的服务不会在登录时取得凭据（手机 %s）', async (mobile) => {
    const { digest, grants } = loggedOut;
    const { manifest } = accountPlugin(loggedOut.manifest.id);
    manifest.api = '^2.8';
    const oauth = manifest.services!.accounts!.oauth!;
    oauth.authorizationParams = { prompt: 'select_account', audience: 'api://models' };
    oauth.tokenParams = { tenant: 'demo-tenant' };
    manifest.services!.routes[0].queryKeys = ['关键词', 'page size'];
    manifest.services!.routes[1].queryKeys = ['未授权参数'];
    const installed = { ...loggedOut, manifest, grants: [...grants, 'storage.local'] };
    pick.mockResolvedValueOnce('service.zip');
    ipc.mockResolvedValueOnce([]).mockResolvedValueOnce({
      manifest, digest, current: null, downgrade: false,
    }).mockResolvedValueOnce(installed);
    await render({ mobile });
    await click('导入插件');
    const preview = sheet().textContent;
    for (const expected of [
      'https://login.example.com/authorize', 'https://login.example.com/tenant', 'https://token.example.com/token',
      'prompt = select_account', 'audience = api://models', 'tenant = demo-tenant',
      '公开配置', 'marcel-public', 'models、usage', 'X-Api-Key', '使用当前账号', 'https://models.example.com/v1/chat',
      'GET', 'https://models.example.com/catalog', 'POST', 'https://usage.example.com/quota', '在本机保存和读取数据',
      '"关键词"', '"page size"', '"未授权参数"', '参数值可能写入服务日志',
    ]) expect(preview).toContain(expected);
    expect(preview).not.toContain('Bearer');
    const choices = sheet().querySelectorAll('[role=switch]');
    expect(choices).toHaveLength(2);
    for (const choice of choices) expect(choice.getAttribute('aria-checked')).toBe('false');
    await toggle(0);
    await toggle(1);
    await toggle(0);
    await click('安装并启用');
    expect(ipc).toHaveBeenLastCalledWith('plugin_install', {
      path: 'service.zip', digest, expectedRevision: null, grants: installed.grants, requestId: expect.any(String),
    });
    expect(host.textContent).toContain('请在「插件设置」登录账号');
    await click('插件设置');
    expect(sheet().textContent).toContain('https://models.example.com/v1/chat');
    expect(sheet().textContent).toContain('prompt = select_account');
    expect(sheet().textContent).toContain('tenant = demo-tenant');
    expect(sheet().textContent).toContain('https://models.example.com/catalog');
    expect(sheet().textContent).toContain('"关键词"');
    expect(sheet().textContent).toContain('参数值可能写入服务日志');
    expect(sheet().textContent).not.toContain('未授权参数');
    expect(sheet().textContent).not.toContain('https://usage.example.com/quota');
    expect(sheet().textContent).toContain('涉及不同来源');
    expect(ipc).toHaveBeenCalledTimes(3);
  });

  it('旧版清单预留服务权限时不显示可授权开关或账号入口', async () => {
    ipc.mockResolvedValueOnce([{
      ...plugin, manifest: { ...manifest, permissions: { required: [], optional: ['storage.local', 'network:q', 'account.use'] } },
    }]);
    await render();
    expect(button('插件设置')).toBeUndefined();
    await click('管理');
    expect(sheet().querySelectorAll('[role=switch]')).toHaveLength(0);
    expect(sheet().textContent).toContain('当前版本不支持');
  });

  it.each([false, true])('设置保存后切换开关或恢复默认，立即清除已保存提示（手机 %s）', async (mobile) => {
    const original: InstalledPlugin = {
      ...plugin,
      manifest: {
        ...manifest, api: '^2.2', bufferBytes: 4096, permissions: { required: [], optional: [] },
        services: {
          routes: [],
          settings: [{ id: 'details', label: '显示详情', default: false, kind: 'toggle', options: [] }],
        },
      },
      services: { accounts: [], activeAccount: null, settings: { details: false }, hasData: false },
    };
    const saved = { ...original, revision: 'two', services: { ...original.services, settings: { details: true } } };
    ipc.mockResolvedValueOnce([original]).mockResolvedValueOnce(saved);
    await render({ mobile });
    await click('插件设置');
    await toggle(0);
    await click('保存设置');
    expect(sheet().textContent).toContain('已保存设置');
    await toggle(0);
    expect(sheet().textContent).not.toContain('已保存设置');
    expect(sheet().textContent).toContain('有未保存的修改');
    await click('撤销修改');
    await click('恢复默认');
    expect(sheet().textContent).not.toContain('已保存设置');
    expect(sheet().textContent).toContain('有未保存的修改');
  });

  it('只有单独服务需要登录时，未登录仍可选择免密模型', async () => {
    const mixed: InstalledPlugin = {
      ...loggedOut, manifest: {
        ...loggedOut.manifest, modelProvider: { ...loggedOut.manifest.modelProvider!, auth: 'none' },
      },
    };
    ipc.mockResolvedValue([mixed]);
    await render({ observeModelStatus: true });
    expect(host.textContent).toContain('请在「插件设置」登录账号');
    expect(host.querySelector('[data-model-status]')!.textContent).toBe('可用');
  });

  it.each([false, true])('登录可取消和重试，切换账号和保存设置均使用刚返回的修订（手机 %s）', async (mobile) => {
    const first = deferred<InstalledPlugin>();
    const next = { ...logged, revision: 'two' };
    const second = {
      ...logged, revision: 'three', services: {
        ...logged.services!, activeAccount: 'acct-b',
        accounts: [...logged.services!.accounts, { id: 'acct-b', label: '工作', needsLogin: false }],
      },
    };
    ipc.mockResolvedValueOnce([loggedOut]).mockResolvedValueOnce([loggedOut]);
    await render({ mobile, observeModelStatus: true });
    expect(host.querySelector('[data-model-status]')!.textContent).toContain('登录账号');
    await click('插件设置');
    await enterValue(alias(), ' 个人 ');
    ipc.mockReturnValueOnce(first.promise).mockResolvedValueOnce(true);
    await click('在浏览器登录');
    const requestId = (ipc.mock.calls[2][1] as { requestId: string }).requestId;
    expect(ipc).toHaveBeenLastCalledWith('plugin_login', {
      id: loggedOut.manifest.id, revision: loggedOut.revision, label: '个人', requestId,
    });
    expect(sheet().textContent).toContain('请在浏览器完成授权');
    expect(alias().disabled).toBe(true);
    await click('取消登录');
    await click('取消登录');
    expect(ipc.mock.calls.slice(3)).toEqual([['plugin_cancel', { requestId }]]);
    await act(async () => first.reject({ kind: 'Cancelled', message: '取消' }));
    expect(alias().value).toBe(' 个人 ');
    expect(sheet().textContent).toContain('已取消');
    ipc.mockResolvedValueOnce(next).mockResolvedValueOnce([next]);
    await click('在浏览器登录');
    expect(ipc.mock.calls[4][1]).toMatchObject({ requestId: expect.not.stringMatching(requestId) });
    expect(host.querySelector('[data-model-status]')!.textContent).toBe('可用');
    expect(sheet().textContent).toContain('已登录');
    await click('添加账号');
    await enterValue(alias(), '工作');
    ipc.mockResolvedValueOnce(second).mockResolvedValueOnce([second]);
    await click('在浏览器登录');
    expect(ipc.mock.calls[6][1]).toMatchObject({ revision: 'two', label: '工作' });
    expect(host.textContent).toContain('当前账号 工作');
    const selected = {
      ...second, revision: 'four', services: { ...second.services, activeAccount: 'acct-a' },
    };
    ipc.mockResolvedValueOnce(selected).mockResolvedValueOnce([selected]);
    await click('切换');
    expect(ipc.mock.calls[8]).toEqual(['plugin_configure', {
      id: logged.manifest.id, revision: 'three', requestId: expect.any(String),
      change: { type: 'selectAccount', accountId: 'acct-a' },
    }]);
    await input('昵称🌍');
    const saved = {
      ...selected, revision: 'five', services: { ...selected.services, settings: { nickname: '昵称🌍' } },
    };
    ipc.mockResolvedValueOnce(saved).mockResolvedValueOnce([saved]);
    await click('保存设置');
    expect(ipc.mock.calls[10]).toEqual(['plugin_configure', {
      id: logged.manifest.id, revision: 'four', requestId: expect.any(String),
      change: { type: 'settings', values: saved.services.settings },
    }]);
    expect(sheet().textContent).toContain('已保存设置');
    await click('返回插件列表');
    await click('试运行');
    expect(sheet().textContent).toContain('当前账号 个人');
    expect(sheet().textContent).not.toContain('仅在本机试运行');
    expect(sheet().textContent).toContain('https://models.example.com/catalog');
    expect(sheet().textContent).not.toContain('https://usage.example.com/quota');
    ipc.mockResolvedValueOnce({ output: 'ok', elapsedMs: 5, memoryBytes: 65536 });
    await click('运行');
    expect(ipc).toHaveBeenLastCalledWith('plugin_run', expect.objectContaining({ revision: 'five' }));
  });

  const activeWork = {
    ...logged, services: {
      ...logged.services!, activeAccount: 'acct-b',
      accounts: [...logged.services!.accounts, { id: 'acct-b', label: '工作', needsLogin: false }],
    },
  };

  it.each([false, true])('切换时目标账号刚失效，保留原账号、错误和设置草稿，可直接同名重登（手机 %s）', async (mobile) => {
    const expired = {
      ...activeWork, services: {
        ...activeWork.services,
        accounts: activeWork.services.accounts.map((account) => ({ ...account, needsLogin: account.id === 'acct-a' })),
      },
    };
    const message = '此账号登录已失效，请重新登录后使用。';
    ipc.mockResolvedValueOnce([activeWork]).mockRejectedValueOnce({ kind: 'Other', message })
      .mockResolvedValueOnce([expired]);
    await render({ mobile });
    await click('插件设置');
    await input('尚未保存的昵称');
    await click('切换');
    expect(ipc.mock.calls.map(([command]) => command)).toEqual(['plugin_list', 'plugin_configure', 'plugin_list']);
    expect(sheet().querySelector('[role=alert]')?.textContent).toBe(message);
    expect(sheet().textContent).toContain('工作当前账号');
    expect(host.textContent).toContain('当前账号 工作');
    expect(button('切换')).toBeUndefined();
    expect(sheet().querySelector('textarea')!.value).toBe('尚未保存的昵称');
    await click('重新登录');
    expect(alias().value).toBe('个人');
    expect(button('在浏览器登录')!.disabled).toBe(false);
    expect(sheet().textContent).toContain('替换同名失效账号');
    expect(ipc).toHaveBeenCalledTimes(3);
  });

  it('取消切换不重读账号，修订冲突只走既有关闭与刷新流程', async () => {
    ipc.mockResolvedValueOnce([activeWork])
      .mockRejectedValueOnce({ kind: 'Cancelled', message: '用户取消' })
      .mockRejectedValueOnce({ kind: 'PluginConflict', message: '插件已被其他操作更新' })
      .mockResolvedValueOnce([{ ...activeWork, revision: 'other' }]);
    await render();
    await click('插件设置');
    await click('切换');
    expect(ipc).toHaveBeenCalledTimes(2);
    expect(sheet().textContent).toContain('已取消');
    await click('切换');
    expect(ipc).toHaveBeenCalledTimes(4);
    expect(ipc).toHaveBeenLastCalledWith('plugin_list');
    expect(host.textContent).toContain('插件已被其他操作更新');
    expect(button('插件设置')!.disabled).toBe(false);
  });

  it('切换失败后重读状态也失败时，仍显示切换失败的原始原因', async () => {
    ipc.mockResolvedValueOnce([activeWork])
      .mockRejectedValueOnce({ kind: 'Other', message: '账号登录失效，请重新登录' })
      .mockRejectedValueOnce({ kind: 'Other', message: '读取摘要失败' });
    await render();
    await click('插件设置');
    await click('切换');
    expect(ipc).toHaveBeenCalledTimes(3);
    expect(sheet().querySelector('[role=alert]')?.textContent).toBe('账号登录失效，请重新登录');
    expect(sheet().textContent).toContain('工作当前账号');
  });

  it('快速取消早于登录登记时，只需一次点击并始终取消同一请求', async () => {
    const login = deferred<InstalledPlugin>();
    ipc.mockResolvedValueOnce([loggedOut]).mockReturnValueOnce(login.promise)
      .mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    await render();
    await click('插件设置');
    await enterValue(alias(), '个人');
    await click('在浏览器登录');
    const { requestId } = ipc.mock.calls[1][1] as { requestId: string };
    vi.useFakeTimers();
    try {
      await click('取消登录');
      expect(button('取消登录')!.disabled).toBe(true);
      await act(() => vi.advanceTimersByTimeAsync(1000));
      expect(ipc.mock.calls.slice(2)).toEqual([
        ['plugin_cancel', { requestId }], ['plugin_cancel', { requestId }],
      ]);
      await act(async () => login.reject({ kind: 'Cancelled', message: '取消' }));
      expect(sheet().textContent).toContain('已取消');
      expect(button('在浏览器登录')!.disabled).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('手机返回会取消在途登录并释放临时保活，已提交结果仍能更新列表', async () => {
    const login = deferred<InstalledPlugin>();
    const startForegroundService = vi.fn();
    const stopForegroundService = vi.fn();
    vi.stubGlobal('AndroidBridge', { startForegroundService, stopForegroundService, setBackIntercept: vi.fn() });
    ipc.mockResolvedValueOnce([loggedOut]).mockReturnValueOnce(login.promise).mockResolvedValueOnce(true);
    await render({ mobile: true });
    await click('插件设置');
    await enterValue(alias(), '个人');
    await click('在浏览器登录');
    expect(startForegroundService).toHaveBeenCalledOnce();
    expect(stopForegroundService).not.toHaveBeenCalled();
    const args = ipc.mock.calls[1][1] as { requestId: string };
    await act(async () => { window.__marcelHandleBack!(); });
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: args.requestId });
    expect(button('插件设置')!.disabled).toBe(false);
    await act(async () => login.resolve({ ...logged, revision: 'two' }));
    expect(stopForegroundService).toHaveBeenCalledOnce();
    expect(host.textContent).toContain('当前账号 个人');
    expect(button('插件设置')!.disabled).toBe(false);
    await click('插件设置');
    expect(sheet().textContent).toContain('个人当前账号');
  });

  it('手动添加密钥只提交一次，错误和冲突消息均不会回显密钥', async () => {
    const manual: InstalledPlugin = {
      ...loggedOut, manifest: {
        ...loggedOut.manifest, services: {
          ...loggedOut.manifest.services!, accounts: { header: 'Authorization', prefix: 'Token ' },
        },
      },
    };
    const secret = 'fake-test-only';
    ipc.mockResolvedValueOnce([manual])
      .mockRejectedValueOnce({ kind: 'Other', message: secret })
      .mockRejectedValueOnce({ kind: 'PluginConflict', message: secret })
      .mockResolvedValueOnce([{ ...manual, revision: 'updated' }]);
    await render();
    await click('管理');
    await act(async () => {
      [...sheet().querySelectorAll('button')].find((el) => el.textContent === '插件设置')!.click();
    });
    expect(sheet().textContent).toContain('Token ');
    await enterValue(alias(), '个人');
    const field = await enterKey(secret);
    await click('保存密钥');
    expect(ipc.mock.calls[1]).toEqual(['plugin_configure', {
      id: logged.manifest.id, revision: manual.revision, requestId: expect.any(String),
      change: { type: 'addKey', key: secret, label: '个人' },
    }]);
    expect(field.value).toBe('');
    expect(document.body.innerHTML).not.toContain(secret);
    expect(sheet().textContent).toContain('无法保存账号密钥');
    await enterKey(secret);
    await click('保存密钥');
    expect(ipc).toHaveBeenLastCalledWith('plugin_list');
    expect(host.textContent).toContain('插件已更改');
    expect(document.body.innerHTML).not.toContain(secret);
  });

  it.each([false, true])('给已保存账号增加接收地址，逐一确认新增地址，取消后保留草稿（手机 %s）', async (mobile) => {
    ipc.mockResolvedValueOnce([logged]);
    await render({ mobile });
    await click('管理');
    await toggle(0);
    await click('保存权限');
    for (const detail of ['访问令牌', '个人', '查询额度', 'POST', 'https://usage.example.com/quota', '保留账号、凭据和账号数据']) {
      expect(sheet().textContent).toContain(detail);
    }
    expect(sheet().textContent).not.toContain('https://models.example.com/catalog');
    expect(sheet().textContent).not.toContain('移除此插件的全部账号');
    await click('取消');
    expect(sheet().querySelector('[role=switch]')?.getAttribute('aria-checked')).toBe('true');
    await click('停用插件');
    expect(button('确认停用')).toBeDefined();
    expect(sheet().textContent).toContain('全部账号、凭据和账号数据');
    await click('取消');
    expect(ipc).toHaveBeenCalledTimes(1);
    const accepted = [...logged.grants, 'network:quota'];
    ipc.mockResolvedValueOnce({ ...logged, grants: accepted, revision: 'two' });
    await click('保存权限');
    await click('允许并保存');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({
      id: logged.manifest.id, revision: logged.revision, change: 'permissions', grants: accepted,
    }));
    expect(host.textContent).toContain('当前账号 个人');
    expect(host.textContent).toContain('已更新权限');
  });

  it.each([false, true])('取消服务授权或改普通权限不要求重新登录，不重复确认原有地址（手机 %s）', async (mobile) => {
    const services = { ...logged.services!, hasData: true };
    const current = { ...logged, services, grants: [...logged.grants, 'network:quota'] };
    const next = { ...logged, services, revision: 'two', grants: [...logged.grants, 'storage.local'] };
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce(next);
    await render({ mobile });
    await click('管理');
    await toggle(0);
    await toggle(1);
    expect(sheet().textContent).toContain('保存权限会保留账号、凭据和账号数据');
    await click('保存权限');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', {
      id: logged.manifest.id, revision: logged.revision, change: 'permissions', grants: next.grants, requestId: expect.any(String),
    });
    expect(host.textContent).toContain('当前账号 个人');
    await click('插件设置');
    expect(button('清除数据')).toBeDefined();
  });

  it('确认新增服务时账号已切换，刷新后不为新的账号自动授权', async () => {
    const updated = {
      ...logged, services: {
        ...logged.services!, accounts: [{ id: 'acct-b', label: '工作', needsLogin: false }], activeAccount: 'acct-b',
      }, revision: 'two',
    };
    ipc.mockResolvedValueOnce([logged])
      .mockRejectedValueOnce({ kind: 'PluginConflict', message: '账号已更改' })
      .mockResolvedValueOnce([updated]);
    await render();
    await click('管理');
    await toggle(0);
    await click('保存权限');
    expect(sheet().textContent).toContain('个人');
    await click('允许并保存');
    expect(host.textContent).toContain('账号已更改');
    expect(host.textContent).toContain('当前账号 工作');
    expect(host.textContent).not.toContain('已更新权限');
    await click('管理');
    expect(sheet().querySelector('[role=switch]')?.getAttribute('aria-checked')).toBe('false');
    expect(ipc.mock.calls.map(([name]) => name)).toEqual(['plugin_list', 'plugin_change', 'plugin_list']);
  });

  it('手机核对新增接收方只列出会附带密钥的地址，系统返回不会授权', async () => {
    const services = logged.manifest.services!;
    const current: InstalledPlugin = {
      ...logged, manifest: {
        ...logged.manifest,
        permissions: { required: logged.grants, optional: ['network:quota', 'network:public', 'network:detail'] },
        services: {
          ...services, accounts: { header: 'X-Api-Key', prefix: '' },
          routes: [
            ...services.routes,
            { id: 'public', name: '免登录', method: 'GET', useAccount: false, endpoint: 'https://free.example.com/list' },
            { id: 'detail', name: '明细', method: 'GET', useAccount: true, endpoint: 'https://usage.example.com/detail' },
          ],
        },
      },
    };
    ipc.mockResolvedValueOnce([current]);
    await render({ mobile: true });
    await click('管理');
    for (const i of [0, 1, 2]) await toggle(i);
    await click('保存权限');
    expect(sheet().textContent).toContain('所选账号的密钥');
    expect(sheet().textContent).toContain('https://usage.example.com/quota');
    expect(sheet().textContent).toContain('https://usage.example.com/detail');
    expect(sheet().textContent).not.toContain('https://free.example.com/list');
    await act(async () => { window.__marcelHandleBack!(); });
    expect(ipc).toHaveBeenCalledTimes(1);
    await click('管理');
    expect(button('保存权限')).toBeUndefined();
  });

  it('授权记录损坏时明确提示账号会移除，二次确认后才重新启用', async () => {
    const broken = { ...logged, services: null, grants: [], needsRegrant: true, problem: '授权记录无法读取' };
    ipc.mockResolvedValueOnce([broken]).mockResolvedValueOnce({ ...loggedOut, revision: 'two' });
    await render({ mobile: true });
    await click('重新授权');
    await click('授权并启用');
    expect(sheet().textContent).toContain('如已保存账号');
    expect(sheet().textContent).not.toContain('保存权限会保留账号');
    expect(ipc).toHaveBeenCalledTimes(1);
    await click('确认重新授权');
    expect(ipc).toHaveBeenLastCalledWith('plugin_change', expect.objectContaining({
      id: broken.manifest.id, revision: broken.revision, change: 'enable', grants: logged.grants,
    }));
    expect(host.textContent).toContain('请在「插件设置」登录账号');
  });

  it('更新后版本不兼容导致账号状态不可见，仍提示回退、停用或换包会删除账号数据', async () => {
    const current = {
      ...logged, services: null, grants: [], previous: manifest, problem: '当前版本不兼容',
    };
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce({
      manifest, digest: 'new-digest', current, downgrade: false,
    });
    pick.mockResolvedValueOnce('provider.zip');
    await render({ mobile: true });
    expect(button('插件设置')).toBeUndefined();
    await click('管理');
    await click('回退版本');
    expect(sheet().textContent).toContain('如已保存账号');
    await click('取消');
    await click('停用插件');
    expect(sheet().textContent).toContain('如已保存账号');
    await act(async () => { window.__marcelHandleBack!(); });
    await click('导入插件');
    expect(sheet().textContent).toContain('如已保存账号');
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_inspect']);
  });

  it('试运行结束后重新读取持久化数据和过期状态，关闭后可清除已撤权的旧数据', async () => {
    const refreshed = {
      ...logged, services: {
        ...logged.services!, accounts: logged.services!.accounts.map((a) => ({ ...a, needsLogin: true })),
        hasData: true,
      },
    };
    ipc.mockResolvedValueOnce([logged])
      .mockRejectedValueOnce({ kind: 'Other', message: '登录已失效' })
      .mockResolvedValueOnce([refreshed])
      .mockResolvedValueOnce({ ...logged, revision: 'two' });
    await render({ mobile: true });
    await click('试运行');
    await click('运行');
    await act(async () => { window.__marcelHandleBack!(); });
    expect(host.textContent).toContain('请在「插件设置」重新登录');
    await click('插件设置');
    expect(button('重新登录')).toBeDefined();
    await click('清除数据');
    await click('确认清除');
    expect(ipc).toHaveBeenLastCalledWith('plugin_configure', {
      id: logged.manifest.id, revision: logged.revision, requestId: expect.any(String),
      change: { type: 'clearData' },
    });
    expect(sheet().textContent).toContain('已清除插件数据');
  });

  it.each([false, true])('插件操作预选、确认、取消、重试和返回，保留设置草稿并更新存储状态（手机 %s）', async (mobile) => {
    const item = {
      ...logged,
      grants: [...logged.grants, 'storage.local'],
      manifest: {
        ...logged.manifest,
        actions: [...logged.manifest.actions, { id: 'recall', name: '查看上次结果', op: 5 }],
      },
    };
    const running = deferred<PluginResult>();
    const refreshed = { ...item, services: { ...item.services!, hasData: true } };
    const back = async () => act(async () => {
      if (mobile) window.__marcelHandleBack!();
      else document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    ipc.mockResolvedValueOnce([item]).mockReturnValueOnce(running.promise)
      .mockResolvedValueOnce(true)
      .mockResolvedValueOnce({ output: '记录 42', elapsedMs: 2, memoryBytes: 1024 })
      .mockResolvedValueOnce([refreshed]);
    await render({ mobile });
    await click('插件设置');
    await input('尚未保存');
    const settings = sheet().querySelector('textarea')!;
    expect(sheet().textContent).toContain('暂无数据');
    await click('查询额度');
    expect(document.querySelectorAll('[role=dialog]')).toHaveLength(2);
    await back();
    expect(settings.value).toBe('尚未保存');
    expect(ipc).toHaveBeenCalledOnce();
    await click('查看上次结果');
    const dialogs = document.querySelectorAll('[role=dialog]');
    const operation = dialogs[dialogs.length - 1];
    expect(operation.textContent).toContain('查看上次结果');
    expect(operation.textContent).toContain('未保存的修改不会参与本次运行');
    expect(operation.textContent).not.toContain('尚未保存');
    expect(ipc).toHaveBeenCalledOnce();
    const field = operation.querySelector('textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(field, '操作参数');
      field.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('运行');
    const args = ipc.mock.calls[1][1] as { requestId: string };
    expect(args).toEqual({
      id: item.manifest.id, revision: item.revision, action: 'recall', input: '操作参数', requestId: expect.any(String),
    });
    await click('取消操作');
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: args.requestId });
    await act(async () => running.reject({ kind: 'Cancelled', message: '取消' }));
    expect(field.value).toBe('操作参数');
    await click('运行');
    expect(operation.textContent).toContain('记录 42');
    await back();
    expect(ipc).toHaveBeenLastCalledWith('plugin_list');
    expect(button('清除数据')).toBeDefined();
    expect(settings.value).toBe('尚未保存');
    expect(settings.matches(':disabled')).toBe(false);
    expect(sheet().textContent).toContain('有未保存的修改');
    await back();
    expect(button('插件设置')!.disabled).toBe(false);
  });
});
