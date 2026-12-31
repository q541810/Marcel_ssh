// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import Modal from '@/components/ui/Modal';
import Select from '@/components/ui/Select';
import { resetBackHandlers } from '@/lib/backHandler';
import { subscribePluginChanges, type InstalledPlugin, type PluginManifest } from '@/lib/localPlugins';
import type { ExchangeBinding, ExchangeCandidate } from '@/lib/pluginExchange';
import MobileSelect from '@/mobile/ui/MobileSelect';
import MobileSheet from '@/mobile/ui/MobileSheet';
import { SearchRegistryProvider } from './helpers';
import { PluginSection } from './PluginSection';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const ipc = vi.mocked(invoke);
const write = vi.fn<(args: unknown) => Promise<ExchangeBinding[]>>();
const load = vi.fn<() => Promise<ExchangeBinding[]>>();
const endpoint = 'https://tools.example.org/convert';
const notify = 'https://notes.example.org/on-result';
const declaration = { id: 'text.translate', name: '文本翻译', version: '^1.2' };
const eventSpec = { id: 'text.done', name: '翻译完成', version: '^3', op: 7 };
const base: PluginManifest = {
  id: 'sample.notes', name: '便签', version: '1.0.0', api: '^2.5', description: '',
  platforms: ['windows', 'android'], runtime: 'wasm32-wasip1', formatVersion: 1,
  actions: [], moduleSha256: 'a'.repeat(64), bufferBytes: 4096,
  permissions: { required: ['require:text.translate'], optional: ['subscribe:text.done', 'network:notify'] },
  services: {
    settings: [], requires: [declaration], subscribes: [eventSpec],
    routes: [{ id: 'notify', name: '通知', endpoint: notify, method: 'POST', useAccount: false }],
  },
};
function installed(manifest: PluginManifest): InstalledPlugin {
  return {
    manifest, digest: 'b'.repeat(64), previous: null, problem: null,
    revision: 'rev-' + manifest.id, enabled: true, needsRegrant: false,
    services: { activeAccount: null, accounts: [], hasData: false, settings: {} },
    grants: [...manifest.permissions.required, ...manifest.permissions.optional],
  };
}
const consumer = installed(base);
const provider = installed({
  ...base, id: 'sample.dictionary', name: '词典', version: '2.4.1',
  permissions: { required: ['provide:text.translate', 'publish:text.done'], optional: ['network:convert', 'storage.local'] },
  services: {
    settings: [], provides: [{ ...declaration, version: '1.3.0', op: 3 }],
    publishes: [{ id: 'text.done', name: '已翻译', version: '3.0.0' }],
    routes: [
      { id: 'convert', name: '转换', endpoint, method: 'POST', useAccount: false },
      { id: 'disabled', name: '拒绝', endpoint: 'https://private.example.org', method: 'GET', useAccount: false },
    ],
  },
});
const available: ExchangeCandidate = {
  pluginId: provider.manifest.id, name: provider.manifest.name, revision: provider.revision,
  version: '1.3.0', problem: null,
};
const incompatible = { ...available, pluginId: 'sample.old', name: '旧词典', version: '1.0.0', problem: '版本不符合要求' };
const required: ExchangeBinding = {
  consumerId: base.id, consumerName: base.name, consumerRevision: consumer.revision,
  ...declaration, kind: 'capability', required: true, granted: true,
  selection: '', pluginId: null, providerName: null, revision: null,
  problem: '请先选择兼容的插件', waitingForDependencies: false, candidates: [incompatible, available],
};
const optional: ExchangeBinding = {
  ...required, ...eventSpec, kind: 'event', required: false, problem: null,
  candidates: [{ ...available, version: '3.0.0' }],
};
const bound = (row: ExchangeBinding): ExchangeBinding => ({
  ...row, selection: 'current', providerName: available.name, pluginId: available.pluginId,
  revision: available.revision, problem: null,
});
let plugins: InstalledPlugin[];
let host: HTMLDivElement;
let root: Root;
const scroll = HTMLElement.prototype.scrollIntoView;

beforeEach(() => {
  plugins = [consumer, provider];
  load.mockResolvedValue([required, optional]);
  ipc.mockImplementation(async (cmd, args) => {
    if (cmd === 'plugin_list') return plugins;
    if (cmd === 'plugin_providers') return [];
    if (cmd === 'plugin_exchange_list') return load();
    if (cmd === 'plugin_exchange_select') return write(args);
    throw new Error('未预期的命令 ' + cmd);
  });
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  HTMLElement.prototype.scrollIntoView = vi.fn();
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  HTMLElement.prototype.scrollIntoView = scroll;
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function render(mobile: boolean, active = true) {
  vi.stubEnv('TAURI_ENV_PLATFORM', mobile ? 'android' : 'windows');
  await act(async () => root.render(
    <SearchRegistryProvider>
      <PluginSection active={active} desktop={!mobile}
        Picker={mobile ? MobileSelect : Select} Sheet={mobile ? MobileSheet : Modal} />
    </SearchRegistryProvider>,
  ));
}

function button(text: string) {
  const el = Array.from(document.querySelectorAll('button')).find((node) => node.textContent === text);
  expect(el, text).toBeDefined();
  return el!;
}

async function click(text: string) {
  await act(async () => button(text).click());
}

function trigger(prefix: string) {
  return host.querySelector<HTMLButtonElement>(`button[aria-label^="${prefix}"]`);
}

async function choose(prefix: string, match: string) {
  await act(async () => trigger(prefix)!.click());
  const menus = document.querySelectorAll('[role=listbox]:not(.dropdown-exit),[role=radiogroup]');
  const options = [...menus[menus.length - 1].querySelectorAll<HTMLElement>('[role=option],[role=radio]')];
  const selected = options.find((item) => item.textContent?.includes(match));
  expect(selected, match).toBeDefined();
  await act(async () => {
    if (selected!.matches('[role=radio]')) selected!.click();
    else selected!.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
  });
  return options;
}

function toggle(label: string) {
  const item = document.querySelector<HTMLButtonElement>(`[role=switch][aria-label="${label}"]`);
  expect(item, label).not.toBeNull();
  return item!;
}

describe.each([false, true])('本机插件协作（手机 %s）', (mobile) => {
  it('隐藏设置不查插件，必需能力要手动选择、核对提供方并确认，冲突不可自动重试', async () => {
    await render(mobile, false);
    expect(ipc).not.toHaveBeenCalled();
    await render(mobile);
    expect(load).toHaveBeenCalledOnce();
    expect(host.textContent).toContain('尚未选择提供方');
    expect(host.textContent).toContain('text.translate · ^1.2');
    expect(host.textContent).toContain('可选');
    const options = await choose('文本翻译提供方', 'sample.dictionary');
    const old = options.find((opt) => opt.textContent?.includes('版本不符合要求'));
    expect(old!.matches(':disabled,[aria-disabled=true]')).toBe(true);
    expect(host.textContent).toContain('词典 · sample.dictionary · 2.4.1');
    expect(host.textContent).toContain(endpoint);
    expect(host.textContent).not.toContain('private.example.org');
    await click('取消');
    expect(write).not.toHaveBeenCalled();
    await choose('文本翻译提供方', 'sample.dictionary');
    write.mockRejectedValueOnce({ kind: 'PluginConflict', message: '插件已更改，请重新确认。' });
    await click('确认选择');
    expect(host.textContent).toContain('插件已更改，请重新确认。');
    expect(host.textContent).not.toContain('确认选择');
    expect(write).toHaveBeenCalledOnce();
    expect(load).toHaveBeenCalledTimes(2);
  });

  it('同名提供方重装不接手旧选择，重选时提交双方修订，断开后可重新选择', async () => {
    plugins[0] = { ...consumer, manifest: { ...base, actions: [{ id: 'test', name: '测试', op: 3 }] } };
    load.mockResolvedValueOnce([{ ...bound(required), revision: null, problem: '原选择已失效，请重新选择' }, optional]);
    await render(mobile);
    expect(host.textContent).toContain('原选择已失效');
    expect(host.textContent).toContain('待配置 · sample.notes');
    expect(button('试运行').disabled).toBe(true);
    expect(write).not.toHaveBeenCalled();
    const update = vi.fn();
    const stop = subscribePluginChanges(update);
    try {
      await choose('文本翻译提供方', 'sample.dictionary');
      write.mockResolvedValueOnce([{ ...bound(required), selection: 'new' }, optional]);
      await click('确认选择');
      expect(update).toHaveBeenCalledOnce();
      expect(write).toHaveBeenCalledWith({ change: {
        consumerId: 'sample.notes', consumerRevision: consumer.revision, kind: 'capability', id: declaration.id,
        selection: 'current', pluginId: 'sample.dictionary', revision: provider.revision,
      } });
      expect(host.textContent).toContain('已保存本机选择');
      expect(button('试运行').disabled).toBe(false);
      expect(host.textContent).toContain('调用方 · 便签 · sample.notes');
      expect(trigger('文本翻译提供方')?.textContent).toBe('词典');
      await choose('文本翻译提供方', '断开连接');
      expect(host.textContent).toContain('重选前插件将无法运行');
      write.mockResolvedValueOnce([required, optional]);
      await click('确认断开');
      expect(write).toHaveBeenLastCalledWith({ change: {
        consumerId: 'sample.notes', consumerRevision: consumer.revision, kind: 'capability', id: declaration.id,
        selection: 'new', pluginId: null, revision: null,
      } });
      expect(host.textContent).toContain('已断开连接');
    } finally {
      stop();
    }
  });

  it('事件订阅明确通知数据流向，确认前可核对接收方的联网地址', async () => {
    await render(mobile);
    await choose('翻译完成事件来源', 'sample.dictionary');
    expect(host.textContent).toContain('订阅方 · 便签 · sample.notes');
    expect(host.textContent).toContain('事件来源 · 词典 · sample.dictionary');
    expect(host.textContent).toContain('自动收到事件内容');
    expect(host.textContent).toContain(notify);
    expect(host.textContent).not.toContain(endpoint);
    write.mockResolvedValueOnce([required, bound(optional)]);
    await click('确认选择');
    expect(write).toHaveBeenCalledWith({ change: {
      consumerId: base.id, consumerRevision: consumer.revision, kind: 'event', id: eventSpec.id,
      selection: '', pluginId: provider.manifest.id, revision: provider.revision,
    } });
    expect(host.textContent).toContain('订阅方 · 便签 · sample.notes');
  });

  it('未授权的可选项不许选择，必需项缺少兼容版本时解释原因', async () => {
    load.mockResolvedValueOnce([{ ...required, candidates: [incompatible] }, { ...optional, granted: false }]);
    await render(mobile);
    expect(host.textContent).toContain('尚未授权。如需使用');
    expect(host.textContent).toContain('版本不符合要求');
    expect(trigger('翻译完成事件来源')).toBeNull();
    expect(write).not.toHaveBeenCalled();
  });

  it('所选插件尚需补齐自己的依赖时保留选择，不误报失效或自动改绑', async () => {
    await render(mobile);
    await choose('文本翻译提供方', 'sample.dictionary');
    write.mockResolvedValueOnce([{
      ...bound(required), revision: null, waitingForDependencies: true, problem: '所选插件缺少必需依赖',
    }, optional]);
    await click('确认选择');
    expect(host.textContent).toContain('补齐该插件的必需项，无需重新选择');
    expect(host.textContent).not.toContain('原选择已失效');
    expect(trigger('文本翻译提供方')?.textContent).toBe('词典');
    expect(write).toHaveBeenCalledOnce();
  });

  it('只开放本机支持的真实操作，未声明的预留权限无开关', async () => {
    const manifest: PluginManifest = {
      ...base,
      services: { settings: [], routes: [] },
      permissions: { required: [], optional: [
        'host:draft.read', 'host:terminal.selection', 'host:chat.read', 'ui:win', 'ui:phone',
        'provide:demo', 'require:demo', 'subscribe:demo', 'publish:demo', 'files.share', 'memory.manage',
      ] },
      ui: [
        { id: 'win', label: '草稿工具', slot: 'agent.input.right', platforms: ['windows'],
          view: { kind: 'stack', children: [
            { kind: 'host', label: '读取', operation: 'draft.read' },
            { kind: 'host', label: '无终端目标', operation: 'terminal.selection' },
          ] } },
        { id: 'phone', label: '终端工具', slot: 'terminal.toolbar', platforms: ['android'],
          inline: { kind: 'stack', children: [
            { kind: 'host', label: '读取', operation: 'terminal.selection' },
            { kind: 'host', label: '无草稿目标', operation: 'draft.read' },
          ] } },
      ],
    };
    plugins = [{ ...installed(manifest), grants: [], enabled: false }];
    await render(mobile);
    await click('启用与管理');
    const dialog = document.querySelector('[role=dialog]')!;
    const labels = [...dialog.querySelectorAll('[role=switch]')].map((item) => item.getAttribute('aria-label'));
    expect(labels).toHaveLength(2);
    expect(labels).toContain('应用操作 · ' + (mobile ? '读取终端选区' : '读取当前草稿'));
    expect(dialog.textContent).toContain('由你点击');
    expect(dialog.textContent).toContain('本机不支持');
    expect(dialog.textContent).toContain('当前版本不支持');
    expect(load).not.toHaveBeenCalled();
  });
});

it('读取和共享文件、记忆与管理权限独立授权，取消前置权限后同时撤销关联项', async () => {
  const manifest: PluginManifest = {
    ...base,
    services: {
      ...base.services!, providers: [{ kind: 'memory', op: 9 }], provides: provider.manifest.services!.provides,
      publishes: provider.manifest.services!.publishes,
    },
    permissions: { required: [], optional: [
      'files.read', 'files.write', 'files.share', 'provider:memory', 'memory.manage', 'memory.reflect', 'memory.external',
      'provide:text.translate', 'require:text.translate', 'publish:text.done', 'subscribe:text.done',
    ] },
  };
  plugins = [];
  await render(false);
  vi.mocked(open).mockResolvedValueOnce('plugin.zip');
  ipc.mockResolvedValueOnce({ manifest, digest: 'digest', current: null, downgrade: false });
  await click('导入插件');
  expect(toggle('向协作插件转交文件').disabled).toBe(true);
  expect(toggle('管理与迁移记忆').disabled).toBe(true);
  await act(async () => toggle('读取文件').click());
  await act(async () => toggle('提供服务 · 长期记忆').click());
  for (const name of ['向协作插件转交文件', '管理与迁移记忆', '后台复盘记忆', '对外提供记忆']) {
    expect(toggle(name).getAttribute('aria-checked')).toBe('false');
    await act(async () => toggle(name).click());
  }
  await act(async () => toggle('读取文件').click());
  await act(async () => toggle('提供服务 · 长期记忆').click());
  for (const name of ['向协作插件转交文件', '管理与迁移记忆', '后台复盘记忆', '对外提供记忆']) {
    expect(toggle(name).getAttribute('aria-checked')).toBe('false');
    expect(toggle(name).disabled).toBe(true);
  }
  const dialog = document.querySelector('[role=dialog]')!;
  for (const label of ['提供能力', '调用能力', '发布事件', '订阅事件', '接口版本 ^1.2']) {
    expect(dialog.textContent).toContain(label);
  }
  expect(load).not.toHaveBeenCalled();
});

it('绑定读取失败后可以重新读取，修订不一致时不展示旧授权或允许提交', async () => {
  load.mockRejectedValueOnce({ kind: 'Other', message: '本机插件暂不可读' });
  await render(false);
  expect(host.textContent).toContain('本机插件暂不可读');
  load.mockResolvedValueOnce([{ ...required, candidates: [{ ...available, revision: 'other' }] }]);
  await click('刷新列表');
  expect(host.textContent).toContain('插件已更改，请刷新列表');
  expect(trigger('文本翻译提供方')).toBeNull();
  await click('刷新列表');
  expect(trigger('文本翻译提供方')).not.toBeNull();
  expect(write).not.toHaveBeenCalled();
});

it('选择失败可手动重试，提交中重复点击与其他插件操作被拦截', async () => {
  await render(false);
  await choose('文本翻译提供方', 'sample.dictionary');
  write.mockRejectedValueOnce({ kind: 'Denied', message: '必需服务不能互相依赖' });
  await click('确认选择');
  expect(host.textContent).toContain('必需服务不能互相依赖');
  let finish!: (result: ExchangeBinding[]) => void;
  write.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
  await act(async () => {
    button('确认选择').click();
    button('确认选择').click();
  });
  expect(write).toHaveBeenCalledTimes(2);
  expect(button('管理').disabled).toBe(true);
  await act(async () => finish([bound(required), optional]));
  expect(host.textContent).toContain('已保存本机选择');
});

it('离开设置再打开后，旧读取和旧确认都不会覆盖新选择', async () => {
  let finish!: (rows: ExchangeBinding[]) => void;
  load.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
  await render(false);
  expect(host.textContent).toContain('正在查找本机可用的插件');
  await render(false, false);
  load.mockResolvedValueOnce([bound(required), optional]);
  await render(false);
  await act(async () => finish([required, optional]));
  expect(trigger('文本翻译提供方')?.textContent).toBe('词典');
  await choose('文本翻译提供方', '断开连接');
  expect(host.textContent).toContain('确认断开');
  await render(false, false);
  await render(false);
  expect(host.textContent).not.toContain('确认断开');
  expect(write).not.toHaveBeenCalled();
});

it('提交后离开设置仍广播成功，不把关闭前的授权清单转给其他页面', async () => {
  await render(false);
  await choose('文本翻译提供方', 'sample.dictionary');
  const update = vi.fn();
  const stop = subscribePluginChanges(update);
  try {
    let finish!: (rows: ExchangeBinding[]) => void;
    write.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    await click('确认选择');
    await render(false, false);
    expect(update).not.toHaveBeenCalled();
    await act(async () => finish([bound(required), optional]));
    expect(update).toHaveBeenCalledWith(undefined);
    expect(host.textContent).not.toContain('已保存本机选择');
  } finally {
    stop();
  }
});
