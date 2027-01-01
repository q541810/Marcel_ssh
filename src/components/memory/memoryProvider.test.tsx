// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MemoryIndicator } from '@/components/agent/panel/MemoryIndicator';
import DeleteConnectionDialog from '@/components/connection/DeleteConnectionDialog';
import { MemoryManageSection, MemorySection } from '@/components/settings/MemorySection';
import { SearchRegistryProvider } from '@/components/settings/helpers';
import { SettingsActionsProvider } from '@/hooks/SettingsActionsContext';
import { resetBackHandlers } from '@/lib/backHandler';
import { publishPluginList, type ProviderBinding } from '@/lib/localPlugins';
import { modelPlugin } from '@/lib/modelPlugin.test-fixture';
import type { InjectedMemories } from '@/lib/memory';
import { MobileMemorySection } from '@/mobile/settings/MobileMemorySection';
import { setForcedPlatform } from '@/platform';
import { useMemoryStore } from '@/stores/memoryStore';
import { useMemoryAssistantStore } from '@/stores/memoryAssistantStore';
import { DEFAULT_MEMORY_SETTINGS, useSettingsStore } from '@/stores/settingsStore';
import { InjectedMemoryList } from './InjectedMemories';
import { useInjectedMemories } from './useInjectedMemories';
import { useMemorySource } from './useMemoryProviderSettings';

const { ipc } = vi.hoisted(() => ({
  ipc: vi.fn<(cmd: string, args?: unknown) => Promise<unknown>>(),
}));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke: ipc,
}));
vi.mock('./MemoryAssistantPanel', () => ({ default: () => null }));
vi.mock('@/mobile/settings/MobileModelSection', () => ({ MobileModelPickerSheet: () => null }));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const plugin = modelPlugin('demo.memory', '示例记忆');
plugin.manifest.api = '^2.3';
plugin.manifest.modelProvider = null;
plugin.manifest.services = { providers: [{ kind: 'memory', op: 1 }], routes: [], settings: [] };
plugin.manifest.permissions = { required: [], optional: ['provider:memory'] };
plugin.grants = ['provider:memory'];
plugin.services = { settings: {}, accounts: [], activeAccount: null, hasData: false };
const builtin: ProviderBinding = { kind: 'memory', selection: '', pluginId: null, name: null, revision: null, changedAt: 0 };
const selected: ProviderBinding = {
  kind: 'memory', selection: 's1', pluginId: plugin.manifest.id, name: plugin.manifest.name, revision: plugin.revision, changedAt: 1,
};
const invalid = { ...selected, revision: null };
const capable = {
  ...plugin,
  grants: ['provider:memory', 'memory.manage', 'memory.reflect', 'memory.external'],
  manifest: { ...plugin.manifest, api: '^2.5' },
};
const empty: InjectedMemories = {
  items: [], frozen: false, removedSince: 0, pending: 0, elsewhere: 0, carried: {}, sectionChars: 0, enabled: true,
};
const local: InjectedMemories = {
  ...empty,
  items: [{
    id: 'm', scope: 'user', scopeKey: '', title: '内置库内容', content: '内容', kind: 'fact', pinned: false,
    inject: 'full', source: 'user', sourceConversationId: null, sourceMessageId: null, createdAt: '', updatedAt: '',
    version: 1, isNew: false,
  }],
};
const update = vi.fn();
const thirdParty = { ...local.items[0], id: 'p-1', version: 8, title: '插件里的记录' };
const pluginOverview = { items: [thirdParty], summaries: [{ scope: 'user', key: '', count: 1, newCount: 0 }] };
let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', { value: vi.fn(), configurable: true });
  useMemoryStore.setState({ init: vi.fn(), loadOverview: vi.fn(async () => {}), overview: { items: [], summaries: [] } });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  setForcedPlatform(null);
  useMemoryStore.setState(useMemoryStore.getInitialState(), true);
  useMemoryAssistantStore.setState(useMemoryAssistantStore.getInitialState(), true);
  useSettingsStore.setState(useSettingsStore.getInitialState(), true);
  Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

function DesktopMemory({ active }: { active: boolean }) {
  const source = useMemorySource();
  return <><MemorySection active={active} source={source} /><MemoryManageSection active={active} source={source} /></>;
}

async function settings(mobile: boolean, active: boolean) {
  setForcedPlatform(mobile ? 'mobile' : 'desktop');
  const settings = { ...useSettingsStore.getState().settings, memorySettings: { ...DEFAULT_MEMORY_SETTINGS, autoReflect: true } };
  await act(async () => {
    root.render(
      <SearchRegistryProvider>
        <SettingsActionsProvider value={{
          settings, update, setPreview: vi.fn(), saving: false, saveError: null, validationErrors: [],
          registerValidator: () => vi.fn(), clearValidationErrors: vi.fn(),
        }}>
          {mobile ? <MobileMemorySection active={active} /> : <DesktopMemory active={active} />}
        </SettingsActionsProvider>
      </SearchRegistryProvider>,
    );
  });
}

async function choose(mobile: boolean, label: string) {
  await act(async () => host.querySelector<HTMLButtonElement>('button[aria-label^="长期记忆提供方"]')!.click());
  const row = [...document.querySelectorAll<HTMLElement>(mobile ? '[role="radio"]' : '[role="option"]')]
    .find((el) => el.textContent?.includes(label))!;
  expect(row, label).toBeDefined();
  await act(async () => {
    if (mobile) row.click();
    else row.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
  });
}

const button = (text: string) => [...host.querySelectorAll('button')].find((el) => el.textContent === text)!;
const click = async (text: string) => {
  const target = [...document.querySelectorAll('button')].find((el) => el.textContent === text);
  expect(target, text).toBeTruthy();
  await act(async () => target!.click());
};
const external = () => host.querySelector<HTMLButtonElement>('button[aria-label^="外部 MCP 客户端的记忆权限"]')!;
const reflection = () => host.querySelector<HTMLButtonElement>('button[aria-label="后台复盘"]')!;

it.each([
  { count: 0, pluginAvailable: true },
  { count: 2, pluginAvailable: true },
  { count: 2, pluginAvailable: false },
])('桌面删除连接只处理内置记录，独立提示插件记忆 $count / $pluginAvailable', async (info) => {
  const connection = { id: 'c1', name: '生产机', host: 'example.invalid', port: 22, username: 'u', authMethod: 'Password' };
  const confirm = vi.fn();
  ipc.mockImplementation(async (cmd) => cmd === 'memory_count_for_connection' ? info : []);
  await act(async () => root.render(<DeleteConnectionDialog connection={connection} onClose={vi.fn()} onConfirm={confirm} />));
  expect(ipc).toHaveBeenCalledWith('memory_count_for_connection', { connectionId: 'c1', includePluginStatus: true });
  expect(document.body.textContent?.includes('插件记忆会单独保留')).toBe(info.pluginAvailable);
  const check = document.querySelector<HTMLInputElement>('[role="dialog"] input[type=checkbox]');
  if (info.count) {
    expect(check?.checked).toBe(false);
    expect(document.body.textContent).toContain('2 条内置记忆');
    await act(async () => check!.click());
  } else expect(check).toBeNull();
  await click('删除');
  expect(confirm).toHaveBeenCalledWith(connection, info.count > 0, false);
});

describe.each([false, true])('记忆设置 mobile=%s', (mobile) => {
  it('默认库自身有效但必需服务未连接时提示修复依赖，恢复后无需改选记忆库', async () => {
    const dependent = {
      ...capable, grants: [...capable.grants, 'require:index'],
      manifest: {
        ...capable.manifest, permissions: { required: ['require:index'], optional: capable.grants },
        services: { ...capable.manifest.services!, requires: [{ id: 'index', name: '记忆索引', version: '^1' }] },
      },
    };
    let state: 'failed' | 'missing' | 'connected' = 'failed';
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_providers') return [selected];
      if (cmd === 'plugin_list') return [dependent];
      if (cmd === 'plugin_exchange_list' && state === 'failed') throw { message: '暂时无法读取协作选择' };
      if (cmd === 'plugin_exchange_list') return [{
        consumerId: plugin.manifest.id, consumerRevision: plugin.revision, required: true, granted: true,
        id: 'index', kind: 'capability', pluginId: state === 'connected' ? 'demo.index' : null,
        revision: state === 'connected' ? 'index-one' : null, waitingForDependencies: false,
      }];
      if (cmd === 'memory_plugin_overview') return pluginOverview;
      throw Error(cmd);
    });
    await settings(mobile, true);
    expect(host.textContent).toContain('暂时无法读取协作选择');
    expect(external().disabled).toBe(true);
    state = 'missing';
    await click('重新检查依赖');
    expect(ipc.mock.calls.filter(([cmd]) => cmd === 'plugin_list')).toHaveLength(1);
    expect(host.textContent).toContain('「记忆索引」尚未就绪');
    expect(host.textContent).not.toContain('原记忆插件已失效');
    expect(external().disabled).toBe(true);
    expect(button('从内置库复制')).toBeUndefined();
    expect(ipc).not.toHaveBeenCalledWith('memory_plugin_overview', expect.anything());
    state = 'connected';
    await act(async () => publishPluginList([dependent]));
    expect(host.textContent).not.toContain('「记忆索引」尚未就绪');
    expect(host.textContent).toContain('插件里的记录');
    expect(external().disabled).toBe(false);
    expect(ipc).not.toHaveBeenCalledWith('plugin_select_provider', expect.anything());
    expect(update).not.toHaveBeenCalled();
  });

  it('从内置记录跳转直接定位到内置库，不读取默认插件或更改选择，支持返回插件', async () => {
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_providers') return [selected];
      if (cmd === 'plugin_list') return [capable];
      if (cmd === 'memory_plugin_overview') return pluginOverview;
      throw Error(cmd);
    });
    const item = { ...local.items[0], scope: 'host' as const, scopeKey: 'c1', id: 'm2', title: '当前机器' };
    useMemoryStore.setState({
      overview: { items: [...local.items, item], summaries: [] },
      pendingFocus: { scope: { scope: 'host', key: 'c1' }, builtin: true },
    });
    await settings(mobile, true);
    expect(host.textContent).toContain('当前机器');
    expect(host.textContent).not.toContain('内置库内容');
    expect(host.textContent).not.toContain('插件里的记录');
    expect(useMemoryStore.getState().pendingFocus).toBeUndefined();
    expect(ipc).not.toHaveBeenCalledWith('memory_plugin_overview', expect.anything());
    await click('返回插件记忆');
    expect(host.textContent).toContain('插件里的记录');
    await act(async () => useMemoryStore.getState().setPendingFocus({ scope: { scope: 'host', key: 'c1' }, builtin: true }));
    expect(host.textContent).toContain('当前机器');
    expect(host.textContent).not.toContain('内置库内容');
    expect(host.textContent).not.toContain('插件里的记录');
    expect(ipc.mock.calls.filter(([name]) => name === 'memory_plugin_overview')).toHaveLength(1);
    expect(ipc).not.toHaveBeenCalledWith('plugin_select_provider', expect.anything());
  });

  it('只在可见时读选择，未授权复盘的默认库和失效的插件都不会改变全局复盘偏好', async () => {
    let binding = builtin;
    ipc.mockImplementation(async (cmd, args) => {
      if (cmd === 'plugin_providers') return [binding];
      if (cmd === 'plugin_list') return [plugin];
      if (cmd === 'plugin_select_provider') {
        binding = (args as { target: unknown }).target ? selected : builtin;
        return [binding];
      }
      throw Error(cmd);
    });
    await settings(mobile, false);
    expect(ipc).not.toHaveBeenCalled();
    expect(useMemoryStore.getState().loadOverview).not.toHaveBeenCalled();
    await settings(mobile, true);
    expect(useMemoryStore.getState().loadOverview).toHaveBeenCalledOnce();
    expect(host.textContent).toContain('不会自动导入');
    expect(host.textContent).toContain('整理助手 · 内置记忆库');
    expect(host.textContent).toContain('内置记忆管理');
    expect(reflection().getAttribute('aria-checked')).toBe('true');
    await choose(mobile, plugin.manifest.name);
    expect(binding).toBe(builtin);
    await act(async () => button('确认切换').click());
    expect(binding).toBe(selected);
    expect(reflection().disabled).toBe(false);
    expect(reflection().getAttribute('aria-checked')).toBe('true');
    expect(host.textContent).toContain('选用其他记忆库的对话仍按全局开关执行');
    expect(host.textContent).toContain('未开放记忆管理');
    expect(host.textContent).not.toContain('整理助手 · 内置记忆库');
    expect(external().disabled).toBe(true);
    expect(button('从内置库复制')).toBeUndefined();
    await click('查看内置记忆');
    expect(host.textContent).toContain('内置记忆管理');
    expect(host.textContent).not.toContain('打开整理助手');
    expect(ipc).not.toHaveBeenCalledWith('memory_plugin_overview', expect.anything());
    binding = invalid;
    await act(async () => publishPluginList([{ ...plugin, grants: [] }]));
    expect(host.textContent).toContain('不会自动切回');
    expect(reflection().disabled).toBe(false);
    expect(reflection().getAttribute('aria-checked')).toBe('true');
    await choose(mobile, '内置服务');
    await act(async () => button('确认切换').click());
    expect(reflection().disabled).toBe(false);
    expect(reflection().getAttribute('aria-checked')).toBe('true');
    expect(update).not.toHaveBeenCalled();
  });

  it('服务清单读取失败时可手动查看内置库，但不能以此启用整理助手', async () => {
    ipc.mockRejectedValue({ kind: 'Other', message: '读取服务失败' });
    useMemoryStore.setState({ overview: { items: local.items, summaries: [] } });
    await settings(mobile, true);
    expect(useMemoryStore.getState().loadOverview).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain('内置库内容');
    expect(host.textContent).toContain('无法确认当前记忆库');
    await click('查看内置记忆');
    expect(host.textContent).toContain('内置库内容');
    expect(button('打开整理助手')).toBeUndefined();
    expect(external().disabled).toBe(true);
    expect(reflection().disabled).toBe(false);
  });

  it('只开放外部访问时仍可配置 MCP 和关闭其他对话的复盘，不能复制内置记忆', async () => {
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_providers') return [selected];
      if (cmd === 'plugin_list') return [{ ...capable, grants: ['provider:memory', 'memory.external'] }];
      throw Error(cmd);
    });
    await settings(mobile, true);
    expect(external().disabled).toBe(false);
    expect(reflection().getAttribute('aria-checked')).toBe('true');
    await act(async () => reflection().click());
    expect(update).toHaveBeenCalledWith({ memorySettings: expect.objectContaining({ autoReflect: false }) });
    expect(button('从内置库复制')).toBeUndefined();
    expect(ipc).not.toHaveBeenCalledWith('memory_plugin_overview', expect.anything());
  });

  it('只操作选定的插件，删除先确认且不触碰内置撤销', async () => {
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_providers') return [selected];
      if (cmd === 'plugin_list') return [capable];
      if (cmd === 'memory_plugin_overview') return pluginOverview;
      if (cmd === 'memory_plugin_apply') return;
      throw Error(cmd);
    });
    useMemoryStore.setState({ overview: { items: local.items, summaries: [] } });
    await settings(mobile, true);
    expect(ipc).toHaveBeenCalledWith('memory_plugin_overview', {
      selection: 's1', revision: selected.revision, requestId: expect.any(String),
    });
    expect(useMemoryStore.getState().loadOverview).not.toHaveBeenCalled();
    expect(host.textContent).toContain('整理助手 · 示例记忆');
    expect(host.textContent).toContain('插件里的记录');
    expect(host.textContent).not.toContain('内置库内容');
    expect(reflection().getAttribute('aria-checked')).toBe('true');
    expect(external().disabled).toBe(false);
    if (mobile) {
      const record = [...host.querySelectorAll('li button')].find((el) => el.textContent?.includes(thirdParty.title))!;
      await act(async () => (record as HTMLButtonElement).click());
    }
    await click('删除');
    expect(ipc).not.toHaveBeenCalledWith('memory_plugin_apply', expect.anything());
    await click('确认删除');
    expect(ipc).toHaveBeenCalledWith('memory_plugin_apply', {
      requestId: expect.any(String), selection: 's1', revision: selected.revision,
      previousScope: { scope: 'user', key: '' }, op: { op: 'delete', id: thirdParty.id, expectedVersion: 8 },
    });
    expect(button('撤销')).toBeUndefined();
    expect(ipc).not.toHaveBeenCalledWith('memory_apply', expect.anything());
  });

  it('编辑失败保留草稿，重新保存后停止写入，迟到的结果不关闭新编辑器', async () => {
    let writes = 0;
    let finish!: () => void;
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_providers') return [selected];
      if (cmd === 'plugin_list') return [capable];
      if (cmd === 'memory_plugin_overview') return pluginOverview;
      if (cmd === 'memory_plugin_cancel') return true;
      if (cmd === 'memory_plugin_apply') {
        if (++writes === 1) throw { kind: 'Other', message: '写入服务暂时不可用' };
        return new Promise<void>((resolve) => { finish = resolve; });
      }
      throw Error(cmd);
    });
    await settings(mobile, true);
    if (mobile) {
      const row = [...host.querySelectorAll<HTMLButtonElement>('li button')].find((el) => el.textContent?.includes(thirdParty.title))!;
      await act(async () => row.click());
    }
    await click('编辑');
    const input = document.querySelector('textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, '新的插件正文');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('保存');
    expect(input.value).toBe('新的插件正文');
    expect(document.body.textContent).toContain('写入服务暂时不可用');
    await click('保存');
    const request = ipc.mock.calls.filter(([cmd]) => cmd === 'memory_plugin_apply')[1][1] as { requestId: string };
    expect(request).toMatchObject({
      selection: selected.selection, revision: selected.revision,
      previousScope: { scope: 'user', key: '' },
      op: { op: 'update', expectedVersion: 8, id: thirdParty.id, content: '新的插件正文' },
    });
    const stop = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find((el) => el.textContent === '停止写入')!;
    await act(async () => stop.click());
    expect(ipc).toHaveBeenCalledWith('memory_plugin_cancel', { requestId: request.requestId });
    await click('新增');
    await act(async () => finish());
    expect(document.body.textContent).toContain('新增插件记忆');
    expect(host.textContent).toContain('已保存的改动会保留');
    expect(ipc).not.toHaveBeenCalledWith('memory_apply', expect.anything());
  });

  it('复制先勾选、再核对。同步改动后旧确认失效，重选只传勾选的完整快照', async () => {
    const original = { ...local.items[0] };
    const modified = { ...original, content: '同步期间改动', version: original.version };
    const other = { ...original, id: 'unrelated', title: '不迁移的条目' };
    const orphan = { ...original, id: 'orphan', scope: 'group' as const, scopeKey: 'removed', title: '不再有效的分组' };
    useMemoryStore.setState({ overview: { items: [original, other, orphan], summaries: [] } });
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_providers') return [selected];
      if (cmd === 'plugin_list') return [capable];
      if (cmd === 'memory_plugin_overview') return pluginOverview;
      if (cmd === 'memory_plugin_copy') return { copied: 1, skipped: 0, failed: 0 };
      throw Error(cmd);
    });
    await settings(mobile, true);
    await click('从内置库复制');
    expect(document.body.textContent).toContain('有 1 条记忆的连接或分组已不存在');
    expect(document.body.textContent).not.toContain(orphan.title);
    const check = () => [...document.querySelectorAll<HTMLButtonElement>('[role="checkbox"]')]
      .find((item) => item.textContent?.includes(original.title))!;
    await act(async () => check().click());
    await click('核对 1 条');
    expect(document.body.textContent).toContain('所选标题和正文将交给插件');
    await act(async () => useMemoryStore.setState({ overview: { items: [modified, other], summaries: [] } }));
    expect(document.body.textContent).toContain('已选记录有变化');
    await click('确认复制 1 条');
    expect(ipc).not.toHaveBeenCalledWith('memory_plugin_copy', expect.anything());
    await click('返回选择');
    await act(async () => check().click());
    await click('核对 1 条');
    await click('确认复制 1 条');
    expect(ipc).toHaveBeenCalledWith('memory_plugin_copy', {
      requestId: expect.any(String), selection: 's1', revision: selected.revision, items: [modified],
    });
    expect(host.textContent).toContain('已复制 1 条');
    expect(useMemoryStore.getState().overview?.items).toEqual([modified, other]);
  });

  it('插件读取失败可重试，切换会撤销读取，迟到返回不能替换内置管理页', async () => {
    let binding = selected;
    let calls = 0;
    let finish!: (reply: unknown) => void;
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_providers') return [binding];
      if (cmd === 'plugin_list') return [capable];
      if (cmd === 'memory_plugin_cancel') return true;
      if (cmd === 'memory_plugin_overview') {
        if (++calls === 1) throw { kind: 'Other', message: '插件账号暂时离线' };
        return new Promise((resolve) => { finish = resolve; });
      }
      throw Error(cmd);
    });
    useMemoryStore.setState({ overview: { items: local.items, summaries: [] } });
    await settings(mobile, true);
    expect(host.textContent).toContain('插件账号暂时离线');
    expect(host.textContent).not.toContain('内置库内容');
    await click('重新读取');
    const old = ipc.mock.calls.filter(([cmd]) => cmd === 'memory_plugin_overview')[1][1] as { requestId: string };
    binding = builtin;
    await act(async () => publishPluginList([capable]));
    expect(ipc).toHaveBeenCalledWith('memory_plugin_cancel', { requestId: old.requestId });
    await act(async () => finish(pluginOverview));
    expect(host.textContent).toContain('内置库内容');
    expect(host.textContent).not.toContain('插件里的记录');
  });

  it('复制取消不回滚也不展示迟到的结果，重试可看到重复及冲突反馈', async () => {
    let finish!: (value: unknown) => void;
    let attempts = 0;
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_providers') return [selected];
      if (cmd === 'plugin_list') return [capable];
      if (cmd === 'memory_plugin_overview') return pluginOverview;
      if (cmd === 'memory_plugin_cancel') return true;
      if (cmd === 'memory_plugin_copy') {
        if (++attempts === 1) return new Promise((resolve) => { finish = resolve; });
        return { copied: 0, skipped: 1, failed: 1, error: '同名冲突，保留原件。' };
      }
      throw Error(cmd);
    });
    useMemoryStore.setState({ overview: { items: [...local.items, { ...thirdParty, title: '另一条' }], summaries: [] } });
    await settings(mobile, true);
    const all = async () => {
      await click('从内置库复制');
      await click('全选结果');
      await click('核对 2 条');
      expect(document.querySelector('[role="dialog"]')?.textContent).toContain(selected.pluginId);
      await click('确认复制 2 条');
    };
    await all();
    const [, request] = ipc.mock.calls.find(([cmd]) => cmd === 'memory_plugin_copy')!;
    await click('停止复制');
    expect(ipc).toHaveBeenCalledWith('memory_plugin_cancel', { requestId: (request as { requestId: string }).requestId });
    expect(host.textContent).toContain('已完成的写入会保留');
    await all();
    await act(async () => finish({ copied: 2, skipped: 0, failed: 0 }));
    expect(document.body.textContent).toContain('跳过 1 条相同记忆，1 条失败。同名冲突，保留原件。');
    expect(document.body.textContent).not.toContain('已复制 2 条');
  });
});

function MobilePreview({ conversation }: { conversation: string }) {
  const { data, error, retry, indicator } = useInjectedMemories(conversation, 'session');
  return <><span>{indicator.label}</span><InjectedMemoryList data={data} error={error} onRetry={retry} mobile /></>;
}

describe('对话记忆预览', () => {
  it('桌面切库立即清除旧条目，延迟返回的内置记录不会覆盖插件状态', async () => {
    let old!: (result: InjectedMemories) => void;
    let next!: (result: InjectedMemories) => void;
    ipc.mockResolvedValueOnce(local)
      .mockImplementationOnce(() => new Promise<InjectedMemories>((resolve) => { old = resolve; }))
      .mockImplementationOnce(() => new Promise<InjectedMemories>((resolve) => { next = resolve; }))
      .mockResolvedValueOnce({ ...empty, provider: invalid });
    await act(async () => root.render(<MemoryIndicator conversationId="c" />));
    await act(async () => host.querySelector('button')!.click());
    expect(host.textContent).toContain('内置库内容');
    await act(async () => useMemoryStore.setState({ revision: 1 }));
    await act(async () => publishPluginList([plugin]));
    expect(host.textContent).not.toContain('内置库内容');
    expect(host.textContent).toContain('读取中');
    await act(async () => next({ ...empty, provider: selected }));
    await act(async () => old(local));
    expect(host.textContent).not.toContain('内置库内容');
    expect(host.textContent).toContain('示例记忆');
    expect(host.textContent).not.toContain('还没有记忆');
    await act(async () => publishPluginList([]));
    expect(host.textContent).toContain('插件已失效');
    expect(host.textContent).toContain('记忆设置');
    expect(ipc.mock.calls.map(([name]) => name)).toEqual(Array(4).fill('memory_conversation_injected'));
  });

  it('手机切换对话即隐藏上一段记录，状态不明可重试，插件不显示虚构的条数', async () => {
    let resolve!: (data: InjectedMemories) => void;
    ipc.mockResolvedValueOnce(local)
      .mockImplementationOnce(() => new Promise<InjectedMemories>((done) => { resolve = done; }))
      .mockResolvedValueOnce({ ...empty, provider: selected })
      .mockResolvedValueOnce({ ...empty, enabled: false });
    await act(async () => root.render(<MobilePreview conversation="a" />));
    expect(host.textContent).toContain('内置库内容');
    await act(async () => root.render(<MobilePreview conversation="b" />));
    expect(host.textContent).not.toContain('内置库内容');
    await act(async () => resolve({ ...empty, providerUnavailable: true }));
    expect(host.textContent).toContain('无法确认');
    await act(async () => button('重新读取').click());
    expect(host.textContent).toContain('插件记忆');
    expect(host.textContent).not.toContain('0 条');
    await act(async () => useSettingsStore.setState(({ settings }) => ({
      settings: { ...settings, memorySettings: { ...DEFAULT_MEMORY_SETTINGS, enabled: false } },
    })));
    expect(host.textContent).toContain('长期记忆已关闭');
    expect(host.textContent).not.toContain('示例记忆');
    expect(ipc.mock.calls.map(([name]) => name)).toEqual(Array(4).fill('memory_conversation_injected'));
  });
});
