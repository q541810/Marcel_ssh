// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import Modal from '@/components/ui/Modal';
import Select from '@/components/ui/Select';
import MobileSheet from '@/mobile/ui/MobileSheet';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import { modelPlugin } from '@/lib/modelPlugin.test-fixture';
import type { InstalledPlugin } from '@/lib/localPlugins';
import type { CatalogPreview, CatalogRequest } from '@/lib/pluginCatalog';
import { resetEventChannelsForTest, subscriberCount } from '@/lib/tauriEvent';
import { SearchRegistryProvider } from './helpers';
import { PluginSection } from './PluginSection';

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));

const event = 'plugin-catalog-changed';
const target = { id: 'local.live', revision: 'one' };
const proposals = vi.fn<() => Promise<CatalogRequest[]>>();
const preview = vi.fn<() => Promise<CatalogPreview>>();
const apply = vi.fn<() => Promise<InstalledPlugin>>();
let plugin: InstalledPlugin;
let candidate: CatalogPreview;
let changed: () => void;
let root: Root;
let host: HTMLDivElement;

function liveFixture() {
  const current = modelPlugin(target.id, '动态服务');
  const catalog = { op: 1, models: true, live: true };
  const required = ['catalog.publish', 'model.provider', 'network.request'];
  current.manifest.api = '^2.15';
  current.manifest.modelProvider = null;
  current.manifest.permissions = { required, optional: [] };
  current.manifest.services = { routes: [], settings: [], catalog, resources: ['network'] };
  current.services = { accounts: [], activeAccount: null, settings: {}, hasData: false };
  current.grants = required;
  const dynamicPermissions = ['tool:find', 'ui:chart', 'ui:summary'];
  const review: CatalogPreview = {
    token: 'first', grants: required, dynamicPermissions,
    manifest: {
      ...current.manifest,
      permissions: { required, optional: dynamicPermissions },
      services: {
        ...current.manifest.services,
        modelProviders: [{ id: 'research', name: '研究模型', route: '$network', modelsOp: 2, requestOp: 3, eventOp: 4 }],
        tools: [{ id: 'find', name: '查询', description: '查询目录', parameters: {}, op: 5 }],
      },
      ui: [
        { id: 'chart', label: '图表', slot: 'ui.component', version: '1.0.0', view: { kind: 'text', text: '组件正文' } },
        { id: 'summary', label: '概览', slot: 'settings.page', view: { kind: 'component', id: 'chart' } },
      ],
    },
    changes: { added: ['工具 · 查询', '模型供应商 · 研究模型', '界面 · 图表', '界面 · 概览'], changed: [], removed: [] },
  };
  return { current, review };
}

function deferred<T>() {
  let resolve!: (result: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { resolve, promise };
}

async function render(mobile = false, active = true) {
  vi.stubEnv('TAURI_ENV_PLATFORM', mobile ? 'android' : 'windows');
  await act(async () => root.render(
    <SearchRegistryProvider>
      <PluginSection active={active} desktop={!mobile} Sheet={mobile ? MobileSheet : Modal} Picker={mobile ? MobileSelect : Select} />
    </SearchRegistryProvider>,
  ));
}

function button(label: string) {
  return [...document.querySelectorAll('button')].find((item) => item.textContent === label);
}

async function click(label: string) {
  const item = button(label);
  expect(item, label).toBeDefined();
  expect(item!.matches(':disabled'), label).toBe(false);
  await act(async () => item!.click());
}

function option(prefix: string) {
  return document.querySelector<HTMLButtonElement>(`[role=dialog] [role=switch][aria-label^="${prefix}"]`)!;
}

const commands = (name: string) => invoke.mock.calls.filter(([command]) => command === name);

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  ({ current: plugin, review: candidate } = liveFixture());
  proposals.mockResolvedValue([target]);
  preview.mockResolvedValue(candidate);
  listen.mockImplementation(async (name, receive) => {
    if (name === event) changed = () => receive({ payload: null });
    return vi.fn();
  });
  invoke.mockImplementation(async (cmd) => {
    switch (cmd) {
      case 'plugin_list': return [plugin];
      case 'plugin_providers':
      case 'plugin_exchange_list':
      case 'plugin_resource_grants': return [];
      case 'plugin_catalog_requests': return proposals();
      case 'plugin_catalog_preview': return preview();
      case 'plugin_catalog_apply': return apply();
      case 'plugin_catalog_discard': return;
      case 'plugin_cancel': return true;
      default: throw new Error('不应调用 ' + cmd);
    }
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  resetEventChannelsForTest();
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
  vi.resetAllMocks();
});

describe.each([false, true])('运行中提出的动态能力（手机 %s）', (mobile) => {
  it('通知只更新列表，手动核对后仅提交批准的权限，按需模型没有固定地址', async () => {
    proposals.mockResolvedValueOnce([]);
    await render(mobile, false);
    expect(subscriberCount(event)).toBe(0);
    expect(proposals).not.toHaveBeenCalled();
    await render(mobile);
    expect(subscriberCount(event)).toBe(1);
    expect(button('查看待确认更新')).toBeUndefined();
    await act(async () => changed());
    expect(commands('plugin_catalog_requests')).toEqual([['plugin_catalog_requests'], ['plugin_catalog_requests']]);
    expect(commands('plugin_list')).toHaveLength(1);
    expect(preview).not.toHaveBeenCalled();
    expect(document.querySelector('[role=dialog]')).toBeNull();
    await click('查看待确认更新');
    expect(invoke).toHaveBeenCalledWith('plugin_catalog_preview', {
      ...target, requestId: expect.any(String), reset: false, pending: true,
    });
    expect(commands('plugin_ui_service_state')).toHaveLength(0);
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.textContent).toContain('新增 4 项');
    expect(dialog.textContent).toContain('按需联网的模型供应商 · 研究模型（research）');
    expect(dialog.textContent).toContain('获准后可发送对话和工具信息');
    expect(dialog.textContent).toContain('可复用组件');
    expect(dialog.textContent).not.toContain('组件正文');
    expect(dialog.querySelectorAll('[role=switch]')).toHaveLength(3);
    expect(option('Agent 工具').getAttribute('aria-checked')).toBe('false');
    await act(async () => option('Agent 工具').click());
    expect(apply).not.toHaveBeenCalled();
    const grants = [...plugin.grants, 'tool:find'];
    proposals.mockResolvedValue([]);
    apply.mockResolvedValueOnce({ ...plugin, grants, manifest: candidate.manifest, revision: 'two', hasCatalog: true });
    await click('确认更新');
    expect(commands('plugin_catalog_apply')).toEqual([['plugin_catalog_apply', {
      ...target, token: 'first', grants, requestId: expect.any(String),
    }]]);
    expect(commands('plugin_catalog_discard')).toHaveLength(0);
    expect(button('查看待确认更新')).toBeUndefined();
    expect(host.textContent).toContain('动态服务 已更新动态能力');
    await click('管理');
    expect(button('刷新能力')?.disabled).toBe(false);
    expect(button('清除动态能力')?.disabled).toBe(false);
  });

  it('旧包的预留权限不会随动态工具更新提交', async () => {
    const reserved = ['credentials.local', 'network.responseHeaders', 'engine.toolResults', 'invoke:objects.open'];
    plugin.manifest.permissions.optional = reserved;
    candidate.manifest.permissions.optional = [...reserved, ...candidate.dynamicPermissions];
    // 静态预留项只存在于可选清单；宿主预览仅带回已校验的静态授权。
    expect(candidate.grants).toEqual(['catalog.publish', 'model.provider', 'network.request']);
    await render(mobile);
    await click('查看待确认更新');
    expect(document.querySelectorAll('[role=dialog] [role=switch]')).toHaveLength(3);
    await act(async () => option('Agent 工具').click());
    const grants = [...plugin.grants, 'tool:find'];
    apply.mockResolvedValueOnce({ ...plugin, grants, manifest: candidate.manifest, revision: 'two' });
    await click('确认更新');
    expect(commands('plugin_catalog_apply')).toEqual([['plugin_catalog_apply', expect.objectContaining({ grants })]]);
  });

  it('订阅失败仍读取快照，重连补读并继续接收撤回，卸载取消重试', async () => {
    vi.useFakeTimers();
    const logged = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      const subscribe = listen.getMockImplementation()!;
      let attempts = 0;
      listen.mockImplementation(async (name, receive) => {
        if (name === event && ++attempts !== 2) throw new Error('暂时无法订阅');
        return subscribe(name, receive);
      });
      proposals.mockResolvedValueOnce([]);
      await render(mobile);
      expect(logged).toHaveBeenCalledWith(expect.stringContaining(event), expect.any(Error));
      expect(proposals).toHaveBeenCalledOnce();
      expect(subscriberCount(event)).toBe(0);
      await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
      expect(attempts).toBe(2);
      expect(subscriberCount(event)).toBe(1);
      expect(button('查看待确认更新')).toBeDefined();
      proposals.mockResolvedValue([]);
      await act(async () => changed());
      expect(button('查看待确认更新')).toBeUndefined();
      expect(proposals).toHaveBeenCalledTimes(3);
      await render(mobile, false);
      expect(subscriberCount(event)).toBe(0);
      await render(mobile);
      expect(attempts).toBe(3);
      await act(async () => root.render(null));
      await vi.advanceTimersByTimeAsync(10000);
      expect(attempts).toBe(3);
      expect(proposals).toHaveBeenCalledTimes(4);
      expect(subscriberCount(event)).toBe(0);
    } finally {
      logged.mockRestore();
      vi.useRealTimers();
    }
  });

  it('仅丢弃打开过的更新，离开页面释放订阅，不执行插件', async () => {
    await render(mobile);
    await click('查看待确认更新');
    if (mobile) await act(async () => { expect(window.__marcelHandleBack?.()).toBe(true); });
    else await click('丢弃更新');
    expect(commands('plugin_catalog_discard')).toEqual([['plugin_catalog_discard', { token: 'first' }]]);
    proposals.mockResolvedValue([]);
    await act(async () => changed());
    expect(button('查看待确认更新')).toBeUndefined();
    await render(mobile, false);
    expect(subscriberCount(event)).toBe(0);
    expect(apply).not.toHaveBeenCalled();
    expect(commands('plugin_ui_service_state')).toHaveLength(0);
  });
});

it('旧修订和旧读取都不能恢复入口，读取失败时仍可管理，重新进入会重新读取', async () => {
  const old = deferred<CatalogRequest[]>();
  proposals.mockReturnValueOnce(old.promise).mockResolvedValueOnce([{ ...target, revision: 'stale' }])
    .mockRejectedValueOnce(new Error('暂时不可用'));
  await render();
  await act(async () => changed());
  await act(async () => old.resolve([target]));
  expect(button('查看待确认更新')).toBeUndefined();
  expect(host.textContent).toContain('插件已更改');
  await act(async () => changed());
  expect(host.textContent).toContain('暂时无法读取待确认的动态能力更新');
  await click('管理');
  expect(button('刷新能力')?.disabled).toBe(false);
  await render(false, false);
  await render();
  expect(button('查看待确认更新')?.disabled).toBe(false);
  expect(apply).not.toHaveBeenCalled();
});

it('旧令牌失效后重新读取主动提案，不能沿用勾选或退回手动刷新', async () => {
  await render();
  await click('查看待确认更新');
  await act(async () => option('Agent 工具').click());
  apply.mockRejectedValueOnce({ kind: 'InvalidInput', message: '预览已过期' });
  await click('确认更新');
  expect(document.querySelector('[role=dialog] [role=alert]')?.textContent).toContain('预览已过期');
  expect(button('确认更新')).toBeUndefined();
  preview.mockResolvedValueOnce({ ...candidate, token: 'second' });
  await click('重新预览');
  expect(commands('plugin_catalog_preview')).toHaveLength(2);
  expect(commands('plugin_catalog_preview').every(([, args]) => args.pending === true && !args.reset)).toBe(true);
  expect(option('Agent 工具').getAttribute('aria-checked')).toBe('false');
  await click('丢弃更新');
  expect(commands('plugin_catalog_discard')).toEqual([
    ['plugin_catalog_discard', { token: 'first' }], ['plugin_catalog_discard', { token: 'second' }],
  ]);
  expect(apply).toHaveBeenCalledOnce();
});

it('另一窗口提交或撤回后退出过期核对页，刷新列表而不重放', async () => {
  await render();
  await click('查看待确认更新');
  proposals.mockResolvedValue([]);
  apply.mockRejectedValueOnce({ kind: 'PluginConflict', message: '待确认更新已失效' });
  await click('确认更新');
  expect(host.textContent).toContain('待确认更新已失效');
  expect(button('查看待确认更新')).toBeUndefined();
  expect(commands('plugin_list')).toHaveLength(2);
  expect(commands('plugin_catalog_discard')).toEqual([['plugin_catalog_discard', { token: 'first' }]]);
  expect(apply).toHaveBeenCalledOnce();
});

it('离开设置后才收到预览时取消并释放令牌', async () => {
  const pending = deferred<CatalogPreview>();
  preview.mockReturnValueOnce(pending.promise);
  await render();
  await click('查看待确认更新');
  await render(false, false);
  await act(async () => pending.resolve(candidate));
  expect(commands('plugin_cancel')).toHaveLength(1);
  expect(commands('plugin_catalog_discard')).toEqual([['plugin_catalog_discard', { token: 'first' }]]);
  expect(apply).not.toHaveBeenCalled();
});

it('只有声明运行时发布且已获授权的插件才能出现入口', async () => {
  plugin.grants = plugin.grants.filter((key) => key !== 'catalog.publish');
  await render();
  expect(subscriberCount(event)).toBe(0);
  expect(proposals).not.toHaveBeenCalled();
  expect(button('查看待确认更新')).toBeUndefined();
});
