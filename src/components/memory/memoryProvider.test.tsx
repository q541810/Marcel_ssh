// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MemoryIndicator } from '@/components/agent/panel/MemoryIndicator';
import { MemoryManageSection, MemorySection } from '@/components/settings/MemorySection';
import { SearchRegistryProvider } from '@/components/settings/helpers';
import { SettingsActionsProvider } from '@/hooks/SettingsActionsContext';
import { resetBackHandlers } from '@/lib/backHandler';
import { publishPluginList, type ProviderBinding } from '@/lib/localPlugins';
import { modelPlugin } from '@/lib/modelPlugin.test-fixture';
import type { InjectedMemories } from '@/lib/memory';
import { MobileMemorySection } from '@/mobile/settings/MobileMemorySection';
import { useMemoryStore } from '@/stores/memoryStore';
import { DEFAULT_MEMORY_SETTINGS, useSettingsStore } from '@/stores/settingsStore';
import { InjectedMemoryList } from './InjectedMemories';
import { useInjectedMemories } from './useInjectedMemories';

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
  useMemoryStore.setState(useMemoryStore.getInitialState(), true);
  useSettingsStore.setState(useSettingsStore.getInitialState(), true);
  Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function settings(mobile: boolean, active: boolean) {
  const settings = { ...useSettingsStore.getState().settings, memorySettings: { ...DEFAULT_MEMORY_SETTINGS, autoReflect: true } };
  await act(async () => {
    root.render(
      <SearchRegistryProvider>
        <SettingsActionsProvider value={{
          settings, update, setPreview: vi.fn(), saving: false, saveError: null, validationErrors: [],
          registerValidator: () => vi.fn(), clearValidationErrors: vi.fn(),
        }}>
          {mobile ? <MobileMemorySection active={active} /> : (
            <><MemorySection active={active} /><MemoryManageSection active={active} /></>
          )}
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
const reflection = () => host.querySelector<HTMLButtonElement>('button[aria-label="后台复盘"]')!;

describe.each([false, true])('记忆设置 mobile=%s', (mobile) => {
  it('只在可见时读选择，确认后暂停复盘，失效不回退，切回内置沿用原偏好', async () => {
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
    expect(reflection().disabled).toBe(true);
    expect(reflection().getAttribute('aria-checked')).toBe('false');
    binding = invalid;
    await act(async () => publishPluginList([{ ...plugin, grants: [] }]));
    expect(host.textContent).toContain('不会自动切回');
    expect(reflection().disabled).toBe(true);
    await choose(mobile, '内置服务');
    await act(async () => button('确认切换').click());
    expect(reflection().disabled).toBe(false);
    expect(reflection().getAttribute('aria-checked')).toBe('true');
    expect(update).not.toHaveBeenCalled();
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
