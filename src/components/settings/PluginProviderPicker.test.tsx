// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import Modal from '@/components/ui/Modal';
import Select from '@/components/ui/Select';
import MobileSheet from '@/mobile/ui/MobileSheet';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import type { ExchangeBinding } from '@/lib/pluginExchange';
import {
  providerLabels,
  publishPluginList,
  runPluginUi,
  subscribePluginChanges,
  type InstalledPlugin,
  type ProviderBinding,
  type ProviderKind,
} from '@/lib/localPlugins';
import { SearchRegistryProvider } from './helpers';
import { PluginProviderPicker, PluginProviderReset } from './PluginProviderPicker';
import { PluginSection } from './PluginSection';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const kinds = Object.keys(providerLabels) as ProviderKind[];
const endpoint = 'https://api.example.com/' + 'a'.repeat(260);
const granted = [...kinds.map((kind) => 'provider:' + kind), 'network:write', 'storage.local', 'files.read', 'files.write'];
const plugin: InstalledPlugin = {
  manifest: {
    id: 'demo.services', name: '本机服务', description: '', version: '1.0.0', api: '^2.7', formatVersion: 1,
    platforms: ['windows', 'android'], runtime: 'wasm32-wasip1', bufferBytes: 8, moduleSha256: 'a'.repeat(64),
    actions: [], permissions: { required: [], optional: [...granted, 'network:hidden'] },
    services: {
      routes: [
        { id: 'write', name: '写入', endpoint, method: 'POST', useAccount: false },
        { id: 'hidden', name: '未授权', endpoint: 'https://hidden.example.com', method: 'GET', useAccount: false },
      ],
      settings: [], providers: kinds.map((kind, index) => ({ kind, op: 1 + index })),
    },
  },
  services: { activeAccount: null, settings: {}, accounts: [], hasData: false },
  grants: granted, enabled: true, revision: 'r1', digest: 'b'.repeat(64), problem: null, needsRegrant: false, previous: null,
};

function defaults(): ProviderBinding[] {
  return kinds.map((kind) => ({ kind, pluginId: null, name: null, revision: null, changedAt: 0, selection: '' }));
}
function selected(kind: ProviderKind, revision: string | null, selection: string) {
  return defaults().map((row) => row.kind === kind ? {
    ...row, pluginId: plugin.manifest.id, name: plugin.manifest.name, revision, selection, changedAt: 123,
  } : row);
}
const ipc = vi.mocked(invoke);
let plugins: InstalledPlugin[];
let bindings: ProviderBinding[];
let host: HTMLDivElement;
let root: Root;
const write = vi.fn<(args: unknown) => Promise<ProviderBinding[]>>();
const reset = vi.fn<(args: unknown) => Promise<ProviderBinding[]>>();
let dependencies: ExchangeBinding[];
const observe = vi.fn<(row: ProviderBinding | null) => void>();
const originalScroll = HTMLElement.prototype.scrollIntoView;

beforeEach(() => {
  plugins = [plugin];
  bindings = defaults();
  dependencies = [];
  ipc.mockImplementation(async (cmd, args) => {
    if (cmd === 'plugin_list') return plugins;
    if (cmd === 'plugin_providers') return bindings;
    if (cmd === 'plugin_select_provider') return write(args);
    if (cmd === 'plugin_reset_providers') return reset(args);
    if (cmd === 'plugin_exchange_list') return dependencies;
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
  HTMLElement.prototype.scrollIntoView = originalScroll;
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function render(mobile: boolean, memory = false, active = true) {
  const Picker = mobile ? MobileSelect : Select;
  await act(async () => root.render(
    <SearchRegistryProvider>
      {memory
        ? <PluginProviderPicker kind="memory" Picker={Picker} active={active} onBinding={observe} />
        : <PluginSection Picker={Picker} Sheet={mobile ? MobileSheet : Modal} desktop={!mobile} active={active} />}
    </SearchRegistryProvider>,
  ));
}

async function click(text: string) {
  const button = Array.from(host.querySelectorAll('button')).find((node) => node.textContent === text);
  expect(button, text).toBeDefined();
  await act(async () => button!.click());
}

async function choose(kind: ProviderKind, match: string) {
  const trigger = host.querySelector<HTMLButtonElement>(`button[aria-label^="${providerLabels[kind]}提供方"]`)!;
  await act(async () => trigger.click());
  // 上一个列表可能仍在退出动画中。
  const menus = document.querySelectorAll(`[role=listbox]:not(.dropdown-exit),[role=radiogroup][aria-label="${providerLabels[kind]}提供方"]`);
  const choices = [...menus[menus.length - 1].querySelectorAll<HTMLElement>('[role=option],[role=radio]')];
  const choice = choices.find((el) => el.textContent?.includes(match));
  expect(choice, match).toBeDefined();
  await act(async () => {
    if (choice!.matches('[role=radio]')) choice!.click();
    else choice!.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
  });
  return choices.map((el) => el.textContent);
}

describe('服务提供方', () => {
  it.each([false, true])('同名提供方可按标识区分，读文件替换说明须经确认（手机 %s）', async (mobile) => {
    const kind = 'tool.read_file';
    const first = { ...plugin, grants: ['provider:' + kind] };
    const other: InstalledPlugin = {
      ...first, revision: 'other-revision', grants: [...first.grants, 'invoke:tool.read_file'],
      manifest: {
        ...first.manifest, api: '^2.11', id: 'demo.other',
        services: { ...first.manifest.services!, callTools: ['read_file', 'connection_info'] },
        permissions: { required: [], optional: [...granted, 'invoke:tool.read_file', 'invoke:tool.connection_info'] },
      },
    };
    plugins = [first, other];
    bindings = selected(kind, 'r1', 'selected');
    await render(mobile);
    expect(host.textContent).toContain('2 个插件提供这项服务');
    const choices = await choose(kind, 'demo.other');
    expect(choices).toHaveLength(3);
    expect(choices[0]).toContain('内置工具');
    expect(host.textContent).toContain('文件路径');
    expect(host.textContent).toContain('切回内置工具并启动新任务');
    expect(host.textContent).toContain('组合中的读取文件设置');
    expect(host.textContent).toContain('每次调用和分享结果分开确认');
    expect(host.textContent).toContain('申请调用工具 · 读取文件');
    expect(host.textContent).toContain('还可能分享文件正文');
    expect(host.textContent).not.toContain('申请调用工具 · 连接信息');
    expect(write).not.toHaveBeenCalled();
    write.mockResolvedValueOnce(defaults().map((row) => row.kind === kind
      ? { ...row, pluginId: 'demo.other', revision: other.revision, selection: 'replaced' } : row));
    await click('确认切换');
    expect(write).toHaveBeenCalledWith({ kind, selection: 'selected', target: { id: 'demo.other', revision: other.revision } });
    expect(host.textContent).toContain('查看权限与服务地址 · demo.other');
  });

  it.each([false, true])('传递依赖未就绪不可选，保留原选择和恢复入口，插件页不重复读取依赖（手机 %s）', async (mobile) => {
    const required = ['provider:memory', 'require:index'];
    plugins = [{
      ...plugin, grants: required,
      manifest: {
        ...plugin.manifest, permissions: { required, optional: [] },
        services: { ...plugin.manifest.services!, requires: [{ id: 'index', name: '索引', version: '^1' }] },
      },
    }];
    dependencies = [{
      consumerId: plugin.manifest.id, consumerName: plugin.manifest.name, consumerRevision: plugin.revision,
      id: 'index', name: '索引', version: '^1', kind: 'capability', selection: 'connection',
      pluginId: 'demo.index', providerName: '索引服务', revision: null,
      required: true, granted: true, problem: '所选插件缺少必需依赖', waitingForDependencies: true, candidates: [],
    }];
    bindings = selected('memory', 'r1', 'current');
    await render(mobile);
    const section = host.querySelector('section[aria-label="服务提供方"]')!;
    expect(section.textContent).toContain('「索引」尚未就绪');
    expect(ipc.mock.calls.filter(([cmd]) => cmd === 'plugin_exchange_list')).toHaveLength(1);
    const choices = await choose('memory', '内置服务');
    expect(choices[1]).toContain('依赖未就绪');
    expect(section.textContent).toContain('从「本机服务」切换为「内置服务」');
    expect(write).not.toHaveBeenCalled();
    await click('取消');
    await render(mobile, true);
    expect(host.textContent).toContain('「索引」尚未就绪');
    expect(host.textContent).not.toContain('全部恢复默认');
    expect(observe).toHaveBeenLastCalledWith(expect.objectContaining({ selection: 'current' }));
  });

  it.each([false, true])('整体恢复包含旧选择、工具和生图，取消不写入，确认只一次提交全量令牌（手机 %s）', async (mobile) => {
    bindings = defaults().map((row) => row.kind === 'tool.search_files' || row.kind === 'imageGeneration'
      ? { ...row, pluginId: plugin.manifest.id, name: plugin.manifest.name, revision: 'r1', selection: row.kind }
      : row.kind === 'webFetch' ? { ...row, pluginId: 'old', selection: 'stale' } : row);
    await render(mobile);
    await click('全部恢复默认');
    expect(host.textContent).toContain('恢复本机的 3 项服务设置');
    expect(host.textContent).toContain('搜索文件 · 本机服务 → 内置工具');
    expect(host.textContent).toContain('图片生成 · 本机服务 → 不使用');
    expect(host.textContent).toContain('网页获取 · old → 内置服务');
    await click('取消');
    expect(reset).not.toHaveBeenCalled();
    expect(host.textContent).toContain('原选择已失效');
    await click('全部恢复默认');
    reset.mockResolvedValueOnce(defaults());
    const submit = [...host.querySelectorAll('button')].find((node) => node.textContent === '确认全部恢复')!;
    await act(async () => { submit.click(); submit.click(); });
    expect(reset).toHaveBeenCalledOnce();
    expect(reset).toHaveBeenCalledWith({ expected: bindings.map(({ kind, selection }) => ({ kind, selection })) });
    expect(write).not.toHaveBeenCalled();
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_providers', 'plugin_exchange_list', 'plugin_reset_providers']);
    expect(host.textContent).not.toContain('已失效');
    expect(host.textContent).toContain('本机服务已全部恢复默认');
  });

  it('整体恢复遇到其他窗口已改选时保留新选择，清除旧确认且不自动重试', async () => {
    bindings = selected('imageGeneration', 'r1', 'old');
    await render(true);
    await click('全部恢复默认');
    bindings = selected('webFetch', 'r1', 'new');
    reset.mockRejectedValueOnce({ kind: 'PluginConflict', message: '选择已更改，请重新确认' });
    await click('确认全部恢复');
    expect(host.textContent).toContain('选择已更改，请重新确认');
    expect(host.textContent).not.toContain('确认全部恢复');
    await click('全部恢复默认');
    expect(host.textContent).toContain('网页获取 · 本机服务 → 内置服务');
    expect(host.textContent).not.toContain('图片生成 · 本机服务 → 不使用');
    expect(reset).toHaveBeenCalledOnce();
  });

  it('界面操作更新本机摘要时保留待确认的服务选择，不重复读取绑定或插件清单', async () => {
    const contribution = {
      id: 'page', slot: 'settings.page', label: '便签',
      view: { kind: 'button', label: '保存', action: 'save' },
    } as const;
    const required = ['ui:page'];
    plugins = [{
      ...plugin, grants: [...granted, ...required],
      manifest: {
        ...plugin.manifest, ui: [contribution],
        permissions: { ...plugin.manifest.permissions, required },
        actions: [{ id: 'save', name: '保存', op: 1 + kinds.length }],
      },
    }];
    await render(false);
    await choose('memory', '本机服务');
    expect(host.textContent).toContain('确认切换');
    ipc.mockResolvedValueOnce({ output: 'ok' }).mockResolvedValueOnce({ ...plugin.services, hasData: true });
    await act(async () => {
      await runPluginUi({
        pluginId: plugin.manifest.id, pluginName: plugin.manifest.name, revision: plugin.revision, contribution,
      }, 'save', '', 'draft');
    });
    expect(host.textContent).toContain('确认切换');
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual([
      'plugin_list', 'plugin_providers', 'plugin_exchange_list', 'plugin_ui_run', 'plugin_ui_service_state',
    ]);
    expect(write).not.toHaveBeenCalled();
  });

  it('工具设置切回内置无需读取清单，修订变化取消旧确认，冲突只刷新不自动重试', async () => {
    const conflict = vi.fn();
    const reset = async (revision: string | null, selection: string) => {
      const row = selected('webFetch', revision, selection).find((item) => item.kind === 'webFetch')!;
      await act(async () => root.render(<PluginProviderReset binding={row} onConflict={conflict} />));
    };
    await reset('r1', 'old');
    await click('切回内置');
    expect(host.textContent).toContain('将网页获取从「本机服务」切换为「内置服务」');
    await reset(null, 'old');
    expect(host.textContent).not.toContain('确认切换');
    await click('切回内置');
    await click('取消');
    expect(ipc).not.toHaveBeenCalled();
    write.mockRejectedValueOnce({ kind: 'PluginConflict', message: '当前选择已变化' });
    await click('切回内置');
    await click('确认切换');
    expect(conflict).toHaveBeenCalledOnce();
    expect(host.textContent).toContain('当前选择已变化');
    expect(ipc.mock.calls).toEqual([['plugin_select_provider', { kind: 'webFetch', selection: 'old', target: null }]]);
  });

  it('桌面搜索同时展示记忆页和插件页只读一份插件清单', async () => {
    await act(async () => root.render(
      <SearchRegistryProvider>
        <PluginProviderPicker kind="memory" Picker={Select} />
        <PluginSection desktop Picker={Select} Sheet={Modal} />
      </SearchRegistryProvider>,
    ));
    expect(ipc.mock.calls.filter(([cmd]) => cmd === 'plugin_list')).toHaveLength(1);
    expect(host.querySelectorAll('[aria-label="长期记忆提供方"]')).toHaveLength(2);
    expect(write).not.toHaveBeenCalled();
  });

  it.each([false, true])('选择服务时即使只使用 GET 握手也会披露 WebSocket 上传和写入能力（手机 %s）', async (mobile) => {
    const services = plugin.manifest.services!;
    plugins = [{
      ...plugin, manifest: {
        ...plugin.manifest, api: '^2.8',
        services: { ...services, routes: [
          { ...services.routes[0], method: 'GET', stream: 'websocket' },
          { ...services.routes[1], method: 'GET', stream: 'http' },
        ] },
      },
    }];
    await render(mobile);
    await choose('imageGeneration', plugin.manifest.id);
    expect(host.textContent).toContain('WebSocket 双向连接');
    expect(host.textContent).toContain('文件内容可能上传到以下服务');
    expect(host.textContent).toContain('服务端写入或更改数据');
    expect(host.textContent).not.toContain('HTTP 流式接收');
    expect(host.textContent).not.toContain('hidden.example.com');
    expect(write).not.toHaveBeenCalled();
  });

  it.each([false, true])('启用和授权后仍需明确选择，确认前显示准确目的地与本机写入（手机 %s）', async (mobile) => {
    const changed = vi.fn();
    const stop = subscribePluginChanges(changed);
    try {
      plugins.push(...[
        { enabled: false }, { needsRegrant: true }, { problem: '接口不兼容' }, { grants: [] }, { services: null },
      ].map((overrides, i) => ({
        ...plugin, manifest: { ...plugin.manifest, id: 'disabled.' + i }, ...overrides,
      })));
      await render(mobile);
      expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_providers', 'plugin_exchange_list']);
      expect(host.textContent).toContain('仅在此设备生效');
      expect(host.textContent).toContain('不使用');
      for (const label of Object.values(providerLabels)) expect(host.textContent).toContain(label);
      const choices = await choose('imageGeneration', plugin.manifest.id);
      expect(choices).toHaveLength(2);
      expect(host.textContent).toContain('可能消耗额度');
      expect(host.textContent).toContain('文件内容可能上传');
      expect(host.textContent).toContain('生成的附件保存在本机');
      expect(host.textContent).toContain(endpoint);
      expect(host.textContent).not.toContain('hidden.example.com');
      expect(host.textContent).toContain('服务端写入');
      expect(host.textContent).toContain('不会自动迁移');
      await click('取消');
      expect(write).not.toHaveBeenCalled();
      await choose('webSearch', plugin.manifest.id);
      expect(host.textContent).toContain('搜索词');
      expect(host.textContent).toContain('按组合中的联网搜索设置执行');
      expect(host.textContent).not.toContain('文件内容可能上传');
      expect(write).not.toHaveBeenCalled();
      write.mockResolvedValueOnce(selected('webSearch', 'r1', 'selected'));
      await click('确认切换');
      expect(write).toHaveBeenCalledOnce();
      expect(write).toHaveBeenLastCalledWith({ kind: 'webSearch', selection: '', target: { id: 'demo.services', revision: 'r1' } });
      expect(changed).toHaveBeenCalledOnce();
      expect(host.textContent).toContain('联网搜索已切换为「本机服务」');
      expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'plugin_providers', 'plugin_exchange_list', 'plugin_select_provider']);
    } finally {
      stop();
    }
  });

  it.each([false, true])('新服务只显示本机可选项与待修复的选择，文件编辑须确认（手机 %s）', async (mobile) => {
    plugins = [
      { ...plugin, grants: ['provider:fileEdit'] },
      { ...plugin, manifest: { ...plugin.manifest, id: 'demo.disabled' }, enabled: false },
    ];
    bindings = selected('taskPolicy', null, 'stale');
    await render(mobile);
    const section = host.querySelector('section[aria-label="服务提供方"]')!;
    expect(host.textContent).toContain('可在下方「服务提供方」中管理文件编辑。');
    expect(host.textContent).toContain('可在「管理」中授权所需服务。');
    expect(section.textContent).toContain('原选择已失效');
    expect(section.textContent).toContain('任务排序');
    expect(section.textContent).toContain('文件编辑');
    for (const kind of kinds.filter((kind) => !['taskPolicy', 'fileEdit'].includes(kind))) {
      expect(section.textContent).not.toContain(providerLabels[kind]);
    }
    await choose('fileEdit', plugin.manifest.id);
    expect(section.textContent).toContain('编辑器全文');
    expect(section.textContent).toContain('保存时另行确认');
    expect(section.textContent).not.toContain('按组合中的文件编辑设置执行');
    expect(write).not.toHaveBeenCalled();
    await click('取消');
    expect(write).not.toHaveBeenCalled();
  });

  it.each([false, true])('已卸载也能看到失效服务并显式恢复内置，切换不安装或启用（手机 %s）', async (mobile) => {
    plugins = [];
    bindings = selected('webFetch', null, 'missing');
    await render(mobile);
    expect(host.textContent).toContain('不会自动切回内置服务');
    expect(host.textContent).toContain('demo.services');
    expect(write).not.toHaveBeenCalled();
    await choose('webFetch', '内置服务');
    write.mockResolvedValueOnce(defaults());
    await click('确认切换');
    expect(write).toHaveBeenCalledWith({ kind: 'webFetch', selection: 'missing', target: null });
    expect(host.textContent).toContain('网页获取已切换为「内置服务」');
    expect(host.textContent).not.toContain('已失效');
  });

  it('同一标识重装后必须重新选择，新修订与旧选择令牌一起提交', async () => {
    bindings = selected('memory', null, 'old');
    await render(true, true, false);
    expect(ipc).not.toHaveBeenCalled();
    await render(true, true);
    expect(observe).toHaveBeenLastCalledWith(expect.objectContaining({ selection: 'old', revision: null }));
    expect(host.textContent).not.toContain('图片生成');
    expect(host.textContent).toContain('原选择已失效');
    await choose('memory', plugin.manifest.id);
    expect(host.textContent).toContain('重新选择「本机服务」提供长期记忆');
    expect(host.textContent).toContain('内置记忆不会自动导入');
    expect(write).not.toHaveBeenCalled();
    write.mockResolvedValueOnce(selected('memory', 'r1', 'new'));
    await click('确认切换');
    expect(write).toHaveBeenCalledWith({ kind: 'memory', selection: 'old', target: { id: 'demo.services', revision: 'r1' } });
    expect(observe).toHaveBeenLastCalledWith(expect.objectContaining({ selection: 'new', revision: 'r1' }));
    await render(true, true, false);
    expect(observe).toHaveBeenLastCalledWith(null);
  });

  it('记忆设置只使用最新清单，权限改变会清掉未确认的选择，冲突后重读且不自动重试', async () => {
    await render(false, true);
    await choose('memory', plugin.manifest.id);
    await act(async () => publishPluginList([{ ...plugin, grants: [] }]));
    expect(host.textContent).not.toContain('确认切换');
    expect(host.textContent).toContain('授予');
    expect(ipc.mock.calls.filter(([cmd]) => cmd === 'plugin_list')).toHaveLength(1);
    await act(async () => publishPluginList([plugin]));
    await choose('memory', plugin.manifest.id);
    write.mockRejectedValueOnce({ kind: 'PluginConflict', message: '服务已更改，请重新选择' });
    plugins = [{ ...plugin, revision: 'r2' }];
    bindings = selected('memory', null, 'conflict');
    await click('确认切换');
    expect(host.textContent).toContain('服务已更改，请重新选择');
    expect(host.textContent).toContain('原选择已失效');
    expect(write).toHaveBeenCalledOnce();
    await choose('memory', plugin.manifest.id);
    write.mockResolvedValueOnce(selected('memory', 'r2', 'done'));
    await click('确认切换');
    expect(write).toHaveBeenLastCalledWith({ kind: 'memory', selection: 'conflict', target: { id: 'demo.services', revision: 'r2' } });
  });

  it('隐藏后丢弃晚到的读取，重新进入可在失败后重试', async () => {
    let resolve!: (value: ProviderBinding[]) => void;
    ipc.mockReturnValueOnce(new Promise((ok) => { resolve = ok; }));
    await render(true, true);
    await render(true, true, false);
    ipc.mockRejectedValueOnce({ kind: 'Other', message: '读取服务失败' });
    await render(true, true);
    await act(async () => resolve(selected('memory', 'r1', 'stale')));
    expect(host.textContent).toContain('读取服务失败');
    expect(observe).toHaveBeenLastCalledWith(null);
    await click('重新读取');
    expect(host.textContent).toContain('内置服务');
    expect(observe).toHaveBeenLastCalledWith(expect.objectContaining({ pluginId: null }));
  });

  it('连按确认只提交一次，保存失败保留明确选择并可重试，成功前不切换服务', async () => {
    let reject!: (err: unknown) => void;
    write.mockReturnValueOnce(new Promise((_, fail) => { reject = fail; }));
    await render(false, true);
    await choose('memory', plugin.manifest.id);
    const confirm = [...host.querySelectorAll('button')].find((node) => node.textContent === '确认切换')!;
    await act(async () => { confirm.click(); confirm.click(); });
    expect(write).toHaveBeenCalledOnce();
    expect(confirm.disabled).toBe(true);
    expect(observe).toHaveBeenLastCalledWith(expect.objectContaining({ pluginId: null }));
    await act(async () => reject({ kind: 'Other', message: '无法保存服务选择' }));
    expect(host.querySelector('[role=alert]')?.textContent).toContain('无法保存服务选择');
    expect(observe).toHaveBeenLastCalledWith(expect.objectContaining({ pluginId: null }));
    write.mockResolvedValueOnce(selected('memory', 'r1', 'saved'));
    await click('确认切换');
    expect(observe).toHaveBeenLastCalledWith(expect.objectContaining({ selection: 'saved' }));
  });
});
