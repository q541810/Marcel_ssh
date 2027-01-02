// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import Modal from '@/components/ui/Modal';
import Select from '@/components/ui/Select';
import MobileSheet from '@/mobile/ui/MobileSheet';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import type { InstalledPlugin } from '@/lib/localPlugins';
import { modelPlugin } from '@/lib/modelPlugin.test-fixture';
import type { ResourceGrant } from '@/lib/pluginResources';
import { resetEventChannelsForTest, subscriberCount } from '@/lib/tauriEvent';
import { SearchRegistryProvider } from './helpers';
import { PluginSection } from './PluginSection';

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));

const changed = 'plugin-resource-changed';
const first: ResourceGrant = { token: 'token-1', method: 'GET', origin: 'https://api.example:443' };
const second: ResourceGrant = { ...first, token: 'token-2', method: 'POST' };
let root: Root;
let host: HTMLDivElement;
let change: () => void;
let plugins: InstalledPlugin[];
let grants: ResourceGrant[];
const calls = (cmd: string) => invoke.mock.calls.filter(([name]) => name === cmd).map(([, args]) => args);
const grantList = () => host.querySelector('[aria-label="联网授权 · local.reader"]');
const revoke = () => host.querySelector<HTMLButtonElement>('[aria-label^="撤销联网授权"]')!;

function plugin(id = 'local.reader') {
  const result = modelPlugin(id, '阅读器');
  result.manifest.permissions.optional.push('network.request');
  result.grants.push('network.request');
  return result;
}

function deferred<T>() {
  let resolve!: (result: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

async function render(mobile: boolean, active = true) {
  vi.stubEnv('TAURI_ENV_PLATFORM', mobile ? 'android' : 'windows');
  await act(async () => {
    root.render(
      <SearchRegistryProvider>
        <PluginSection active={active} desktop={!mobile} Sheet={mobile ? MobileSheet : Modal} Picker={mobile ? MobileSelect : Select} />
      </SearchRegistryProvider>,
    );
  });
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  plugins = [plugin()];
  grants = [first, second];
  listen.mockReset().mockImplementation(async (name, receive) => {
    if (name === changed) change = () => receive({ payload: null });
    return vi.fn();
  });
  invoke.mockReset().mockImplementation(async (cmd, args) => {
    switch (cmd) {
      case 'plugin_list': return plugins;
      case 'plugin_providers':
      case 'plugin_exchange_list': return [];
      case 'plugin_resource_grants': return [...grants];
      case 'plugin_resource_revoke': grants = grants.filter(({ token }) => token !== args.token); return;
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
  vi.restoreAllMocks();
});

it.each([false, true])('只为可见、启用、有效且已获申请权限的插件查询，按修订和令牌逐项撤销，手机 %s', async (mobile) => {
  plugins.push({ ...plugin('disabled'), enabled: false }, { ...plugin('bad'), problem: '无效' },
    { ...plugin('old'), needsRegrant: true }, { ...plugin('ungranted'), grants: ['network:models'] }, modelPlugin('plain'));
  await render(mobile, false);
  expect(calls('plugin_resource_grants')).toEqual([]);
  await render(mobile);
  expect(calls('plugin_resource_grants')).toEqual([{ id: 'local.reader', revision: 'one' }]);
  expect(grantList()?.textContent).toContain(first.origin);
  expect(grantList()?.textContent).toContain('GET');
  expect(grantList()?.textContent).toContain('POST');
  expect(grantList()?.textContent).not.toContain(first.token);
  await act(async () => { revoke().click(); });
  expect(calls('plugin_resource_revoke')).toEqual([{ id: 'local.reader', revision: 'one', token: first.token }]);
  expect(grantList()?.textContent).not.toContain('GET');
  expect(grantList()?.textContent).toContain('POST');
  grants = [];
  await act(async () => { change(); });
  expect(grantList()?.textContent).toContain('当前没有临时授权');
  await render(mobile, false);
  expect(subscriberCount(changed)).toBe(0);
  expect(grantList()).toBeNull();
});

it('重复点击只撤销一次，切换修订后旧回执不会触发重读或污染新列表', async () => {
  await render(false);
  const pending = deferred<void>();
  invoke.mockReturnValueOnce(pending.promise);
  const button = revoke();
  await act(async () => { button.click(); button.click(); });
  expect(calls('plugin_resource_revoke')).toHaveLength(1);
  expect(button.disabled).toBe(true);
  await render(false, false);
  plugins = [{ ...plugin(), revision: 'two' }];
  grants = [{ ...second, origin: 'https://new.example' }];
  await render(false);
  expect(grantList()?.textContent).toContain('https://new.example');
  await act(async () => { pending.resolve(); });
  expect(calls('plugin_resource_grants')).toEqual([
    { id: 'local.reader', revision: 'one' }, { id: 'local.reader', revision: 'two' },
  ]);
  expect(grantList()?.textContent).not.toContain(first.origin);
  expect(revoke().disabled).toBe(false);
});

it('忽略迟到的旧列表；读取或撤销失败时保留可恢复入口，不把失败当成已撤销', async () => {
  await render(true);
  const late = deferred<ResourceGrant[]>();
  invoke.mockReturnValueOnce(late.promise);
  await act(async () => { change(); });
  expect(revoke().disabled).toBe(true);
  grants = [second];
  await act(async () => { change(); });
  await act(async () => { late.resolve([first]); });
  expect(grantList()?.textContent).not.toContain('GET');
  invoke.mockRejectedValueOnce(new Error('超时'));
  await act(async () => { revoke().click(); });
  expect(grantList()?.textContent).toContain('未能确认撤销结果');
  expect(grantList()?.textContent).toContain('POST');
  invoke.mockRejectedValueOnce(new Error('超时'));
  await act(async () => { change(); });
  expect(grantList()?.textContent).toContain('未能读取联网授权');
  expect(revoke()).toBeNull();
  await act(async () => { grantList()?.querySelector('button')?.click(); });
  expect(revoke().disabled).toBe(false);
  expect(grantList()?.textContent).toContain('POST');
});
