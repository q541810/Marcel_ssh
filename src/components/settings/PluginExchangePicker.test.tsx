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
import type { DependencyPlan, DependencyStep } from '@/lib/pluginDependencies';
import type { ExchangeBinding, ExchangeCandidate } from '@/lib/pluginExchange';
import MobileSelect from '@/mobile/ui/MobileSelect';
import MobileSheet from '@/mobile/ui/MobileSheet';
import { SearchRegistryProvider } from './helpers';
import { PluginSection } from './PluginSection';
import { NativeExchangePicker, PluginExchangePicker } from './PluginExchangePicker';
import { usePluginExchange } from './usePluginExchange';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const ipc = vi.mocked(invoke);
const write = vi.fn<(args: unknown) => Promise<ExchangeBinding[]>>();
const load = vi.fn<() => Promise<ExchangeBinding[]>>();
const inspect = vi.fn<(args: unknown) => Promise<DependencyPlan>>();
const apply = vi.fn<(args: unknown) => Promise<ExchangeBinding[]>>();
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
const proposal: DependencyStep = { binding: required, status: 'connect', target: available, detail: '只有一个兼容的提供方' };
const skipped: DependencyStep = { binding: optional, status: 'optional', target: null, detail: '可选订阅未连接' };
const plan: DependencyPlan = { fingerprint: 'graph-1', ready: true, steps: [proposal, skipped] };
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
    if (cmd === 'plugin_dependency_plan') return inspect(args);
    if (cmd === 'plugin_dependency_apply') return apply(args);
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

// 用实际桌面下拉和手机抽屉验证共享协作逻辑，不依赖设置页的其他管理请求。
function ExchangeHarness({ mobile, items }: { mobile: boolean; items: InstalledPlugin[] }) {
  const withSummary = (item: InstalledPlugin) => item;
  const exchange = usePluginExchange(items, true, vi.fn(), withSummary);
  const props = { exchange, Picker: mobile ? MobileSelect : Select, disabled: exchange.busy, withSummary, onRefresh: vi.fn() };
  return <>
    {items.map((plugin) => <PluginExchangePicker key={plugin.manifest.id} plugin={plugin}
      platform={mobile ? 'android' : 'windows'} {...props} />)}
    <NativeExchangePicker {...props} />
  </>;
}

async function renderExchange(mobile: boolean, items: InstalledPlugin[]) {
  vi.stubEnv('TAURI_ENV_PLATFORM', mobile ? 'android' : 'windows');
  await act(async () => root.render(<ExchangeHarness mobile={mobile} items={items} />));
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

function pointPair(dispatch: NonNullable<ExchangeBinding['dispatch']>): ExchangeBinding {
  const responder = installed({
    ...base, api: '^2.9',
    services: {
      settings: [], routes: base.services!.routes, subscribes: [{ ...eventSpec, dispatch }],
    },
    permissions: { required: ['respond:text.done'], optional: ['files.read', 'files.write', 'network:notify'] },
  });
  const owner = installed({
    ...provider.manifest, api: '^2.9',
    services: {
      settings: [], routes: provider.manifest.services!.routes,
      publishes: [{ id: 'text.done', name: '已翻译', version: '3.0.0', dispatch, returns: { type: 'object' } }],
    },
    permissions: { required: ['point:text.done'], optional: ['files.read', 'files.share', 'network:convert'] },
  });
  plugins = [responder, owner];
  const binding = { ...optional, dispatch, required: true };
  load.mockResolvedValue([binding]);
  return binding;
}

const editor = {
  id: 'marcel.editor.save', name: '编辑器保存',
  description: '只发送本次和基线修改时间，不发送路径或文件内容。真实冲突仍需你确认。',
};
const model = {
  id: 'marcel.conversation.model', name: '新建对话模型',
  description: '只发送默认模型与已选路由备选模型的顺序和视觉能力，不发送名称或正文。插件能改变新建对话的默认模型。',
};
function nativeRow(contract = editor): ExchangeBinding {
  return {
    ...required, ...contract, consumerId: 'native:marcel', consumerName: 'Marcel', consumerRevision: '1.0.0',
    version: '^1', required: false, problem: null, candidates: [available],
  };
}
function onlyProvider(contract = editor) {
  return installed({
    ...provider.manifest,
    services: { settings: [], routes: provider.manifest.services!.routes,
      provides: [{ id: contract.id, name: '插件自称不接收任何数据', version: available.version, op: 1 }] },
    permissions: { required: ['provide:' + contract.id], optional: ['network:convert'] },
  });
}

// 两端通过同一套绑定和修订令牌工作；原生身份不是可安装、可授权的插件包。
describe.each([false, true])('Marcel 双向服务（手机 %s）', (mobile) => {
  it.each([editor, model])('只有提供方也能按宿主说明授权 $id，选择前不自动连接', async (contract) => {
    const row = nativeRow(contract);
    const items = [onlyProvider(contract)];
    load.mockResolvedValueOnce([row]);
    await renderExchange(mobile, items);
    expect(load).toHaveBeenCalledOnce();
    const prefix = contract.name + '提供方';
    expect(trigger(prefix)?.textContent).toBe('Marcel 内置服务');
    await click('前往 Marcel 的「' + contract.name + '」设置');
    expect(document.activeElement?.getAttribute('aria-label')).toBe('Marcel · ' + contract.name);
    await choose(prefix, available.pluginId);
    const preview = host.querySelector('section[aria-label="Marcel · 插件协作"]')!;
    expect(preview.textContent).toContain(contract.description);
    expect(preview.textContent).not.toContain('插件自称');
    expect(preview.textContent).toContain('Marcel 会自动调用此插件');
    expect(preview.textContent).toContain('提供方 · 词典 · sample.dictionary · 2.4.1');
    expect(preview.textContent).toContain(endpoint);
    expect(preview.textContent).not.toContain('private.example.org');
    await click('取消');
    expect(write).not.toHaveBeenCalled();
    expect(trigger(prefix)?.textContent).toBe('Marcel 内置服务');
    await choose(prefix, available.pluginId);
    write.mockResolvedValueOnce([bound(row)]);
    await click('确认选择');
    expect(write).toHaveBeenCalledOnce();
    expect(write).toHaveBeenCalledWith({ change: {
      consumerId: 'native:marcel', consumerRevision: '1.0.0', kind: 'capability', id: contract.id,
      selection: '', pluginId: available.pluginId, revision: available.revision,
    } });
    expect(trigger(prefix)?.textContent).toBe('插件 · 词典');
    expect(host.querySelector('section[aria-label="词典 · 插件协作"]')?.textContent).toContain('调用方 · Marcel · native:marcel');
  });

  it('卸载最后一个插件后保留失效项，用户确认恢复内置后才移除', async () => {
    const saved = bound(nativeRow());
    load.mockResolvedValueOnce([saved]).mockResolvedValueOnce([{
      ...saved, candidates: [], problem: '所选插件不可用', revision: null,
    }]);
    await renderExchange(mobile, [onlyProvider()]);
    await renderExchange(mobile, []);
    expect(load).toHaveBeenCalledTimes(2);
    expect(trigger('编辑器保存提供方')?.textContent).toBe('原选择已失效');
    expect(host.textContent).toContain('词典 · sample.dictionary');
    expect(host.textContent).toContain('不会自动切换');
    await choose('编辑器保存提供方', '恢复内置服务');
    await click('取消');
    expect(write).not.toHaveBeenCalled();
    await choose('编辑器保存提供方', '恢复内置服务');
    write.mockResolvedValueOnce([]);
    await click('确认恢复内置');
    expect(write).toHaveBeenCalledOnce();
    expect(write).toHaveBeenCalledWith({ change: {
      consumerId: 'native:marcel', consumerRevision: '1.0.0', kind: 'capability', id: editor.id,
      selection: 'current', pluginId: null, revision: null,
    } });
    expect(trigger('编辑器保存提供方')).toBeNull();
    expect(host.textContent).toContain('已恢复 Marcel 内置服务');
  });

  it('缺少原生调用说明时不能新授权，仍可清除历史选择', async () => {
    const row = { ...bound(nativeRow()), revision: null, description: undefined, problem: '原选择已失效' };
    load.mockResolvedValueOnce([row]);
    await renderExchange(mobile, [onlyProvider()]);
    expect(host.textContent).toContain('缺少 Marcel 的调用说明');
    const options = await choose('编辑器保存提供方', '恢复内置服务');
    expect(options.find((o) => o.textContent?.includes(available.pluginId))?.matches(':disabled,[aria-disabled=true]')).toBe(true);
    expect(button('确认恢复内置').disabled).toBe(false);
    expect(write).not.toHaveBeenCalled();
  });

  it('没有提供方和旧选择时不显示宿主消费行', async () => {
    load.mockResolvedValueOnce([]);
    await renderExchange(mobile, []);
    expect(load).toHaveBeenCalledOnce();
    expect(host.querySelector('section')).toBeNull();
  });

  it('插件手选和检查依赖都能核对原生提供方，无需安装且不会绕回覆盖服务', async () => {
    const target = { pluginId: 'native:marcel', name: 'Marcel', revision: '1.0.0', version: '1.0.0', problem: null };
    const row = { ...required, id: editor.id, name: editor.name, version: '^1', candidates: [target] };
    const reader = installed({
      ...base, permissions: { required: ['require:' + editor.id], optional: ['network:notify'] },
      services: { settings: [], routes: base.services!.routes, requires: [{ id: editor.id, name: editor.name, version: '^1' }] },
    });
    load.mockResolvedValueOnce([row]);
    inspect.mockResolvedValueOnce({ ...plan, steps: [{ ...proposal, target, binding: row }] });
    await renderExchange(mobile, [reader]);
    await click('检查依赖');
    const details = host.querySelector('ol')!;
    expect(details.textContent).toContain('提供方 · Marcel 内置实现 · native:marcel');
    expect(details.textContent).toContain('不经过为 Marcel 选定的插件');
    expect(details.textContent).toContain(notify);
    expect(button('确认连接 1 项').disabled).toBe(false);
    await click('取消');
    await choose('编辑器保存提供方', 'native:marcel');
    expect(host.textContent).toContain('只在本机调用 Marcel 的原始实现');
    expect(host.textContent).not.toContain('断开与');
    expect(apply).not.toHaveBeenCalled();
    expect(write).not.toHaveBeenCalled();
    write.mockResolvedValueOnce([{ ...row, selection: 'local', providerName: target.name,
      pluginId: target.pluginId, revision: target.revision, problem: null }]);
    await click('确认选择');
    expect(write).toHaveBeenCalledWith({ change: {
      consumerId: base.id, consumerRevision: reader.revision, kind: 'capability', id: editor.id,
      selection: '', pluginId: 'native:marcel', revision: '1.0.0',
    } });
    expect(trigger('编辑器保存提供方')?.textContent).toBe('Marcel 内置实现');
  });
});

describe.each([false, true])('本机插件协作（手机 %s）', (mobile) => {
  it.each([true, false])('连接和检查依赖都区分普通服务与状态的双向授权，共享=%s', async (share) => {
    const source = structuredClone(provider);
    const reader = structuredClone(consumer);
    source.manifest.api = reader.manifest.api = '^2.11';
    source.manifest.services!.stores = [{ id: declaration.id, name: '词条数量', share: true }];
    reader.manifest.services!.storeImports = [declaration.id];
    source.manifest.permissions.optional.push('store:text.translate', 'store.share:text.translate');
    reader.manifest.permissions.optional.push('store.read:text.translate');
    source.grants.push('store:text.translate');
    if (share) source.grants.push('store.share:text.translate');
    reader.grants.push('store.read:text.translate');
    plugins = [reader, source];
    const message = share ? '调用方还可读取提供方共享的状态「text.translate」，不能修改'
      : '提供方未共享状态「text.translate」。可连接并调用服务，但无法读取这项状态';
    inspect.mockResolvedValueOnce(plan);
    await render(mobile);
    expect(host.textContent).toContain('选择允许共享这项状态的提供方后才可读取');
    await click('检查依赖');
    expect(host.querySelector('ol')!.textContent).toContain(message);
    await click('取消');
    await choose('文本翻译提供方', 'sample.dictionary');
    const confirm = host.querySelector('[role=group][aria-label="便签 · 文本翻译"]')!;
    expect(confirm.textContent).toContain(message);
    expect(confirm.textContent).toContain('读取共享状态 · 文本翻译 · text.translate');
    expect(button('确认选择').disabled).toBe(false);
    expect(write).not.toHaveBeenCalled();
    expect(apply).not.toHaveBeenCalled();
    if (share) {
      write.mockResolvedValueOnce([bound(required), optional]);
      await click('确认选择');
      await choose('文本翻译提供方', '断开连接');
      expect(host.textContent).toContain('断开后无法继续读取该插件的共享状态，已分享的数据无法收回');
      await click('取消');
      expect(write).toHaveBeenCalledTimes(1);
    }
  });

  it('2.14 手动选择和依赖确认都披露环绕处理方，普通事件的文件授权不适用于这次调用', async () => {
    const binding = pointPair('around');
    const [responder, sender] = plugins;
    responder.manifest.api = sender.manifest.api = '^2.14';
    sender.manifest.services!.publishes![0].parameters = { type: 'object' };
    sender.manifest.services!.requires = [declaration];
    sender.manifest.permissions.optional.push('require:text.translate');
    sender.grants.push('require:text.translate');
    inspect.mockResolvedValueOnce({
      ...plan, steps: [{ binding, status: 'connect', target: binding.candidates[0], detail: '' }],
    });
    await render(mobile);
    const row = host.querySelector('[role=group][aria-label="便签 · 翻译完成"]')!;
    const offer = host.querySelector('section[aria-label="词典 · 插件协作"]')!;
    expect(offer.textContent).toContain('先在本插件选择原服务的提供方');
    expect(row.textContent).toContain('再在这里选择发起方');
    const check = (text: string | null) => {
      expect(text).toContain('发起方 · 词典 · sample.dictionary');
      expect(text).toContain('处理方 · 便签 · sample.notes');
      expect(text).toContain('读取和改写输入与结果');
      expect(text).toContain('跳过后续处理方和原服务');
      expect(text).toContain('按插件标识升序处理');
      expect(text).toContain('逆序处理');
      expect(text).toContain('此调用不传文件');
      expect(text).not.toContain('收到发起方的输入和转交的文件');
    };
    await choose('翻译完成发起方', 'sample.dictionary');
    check(row.textContent);
    await click('取消');
    await click('检查依赖');
    check(host.querySelector('ol')!.textContent);
    expect(write).not.toHaveBeenCalled();
    expect(apply).not.toHaveBeenCalled();
    apply.mockResolvedValueOnce([bound(binding)]);
    await click('确认连接 1 项');
    expect(apply).toHaveBeenCalledOnce();
    expect(trigger('翻译完成发起方')!.textContent).toBe('词典');
    expect(offer.textContent).toContain('处理方 · 便签 · sample.notes');
  });

  it('2.14 同名发布和订阅权限不能代替环绕扩展点两端的授权', async () => {
    pointPair('around');
    const manifest: PluginManifest = {
      ...base, api: '^2.14',
      services: {
        settings: [], routes: [], requires: [declaration],
        publishes: plugins[1].manifest.services!.publishes,
        subscribes: plugins[0].manifest.services!.subscribes,
      },
      permissions: { required: ['require:text.translate'], optional: [
        'point:text.done', 'respond:text.done', 'publish:text.done', 'subscribe:text.done',
      ] },
    };
    plugins = [{ ...installed(manifest), grants: [], enabled: false }];
    await render(mobile);
    await click('启用与管理');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.querySelectorAll('[role=switch]')).toHaveLength(2);
    const send = toggle('开放扩展点 · 已翻译 · text.done');
    const answer = toggle('响应扩展点 · 翻译完成 · text.done');
    await act(async () => answer.click());
    expect(answer.getAttribute('aria-checked')).toBe('true');
    expect(send.getAttribute('aria-checked')).toBe('false');
    expect(dialog.textContent).toContain('处理方须另行授权');
    expect(dialog.textContent).toContain('本插件可自动参与对方发起的环绕调用');
    expect(dialog.textContent).toContain('跳过后续处理方和原服务');
  });

  it('手动连接扩展点前披露输入、文件和返回结果的去向，确认后展示双方', async () => {
    const binding = pointPair('first');
    await render(mobile);
    expect(host.textContent).toContain('开放扩展点 · 已翻译');
    expect(host.textContent).toContain('响应扩展点 · 翻译完成');
    expect(host.textContent).toContain('取首个有效结果');
    expect(host.textContent).not.toContain('未授权');
    await choose('翻译完成发起方', 'sample.dictionary');
    const preview = host.querySelector('[role=group][aria-label="便签 · 翻译完成"]')!;
    expect(preview.textContent).toContain('发起方 · 词典 · sample.dictionary');
    expect(preview.textContent).toContain('处理方 · 便签 · sample.notes');
    expect(preview.textContent).toContain('收到发起方的输入和转交的文件');
    expect(preview.textContent).toContain('处理结果会交回发起方，不附带文件');
    expect(preview.textContent).toContain('收到首个非空结果后停止');
    expect(preview.textContent).toContain('可向已选的协作插件转发数据和文件');
    expect(preview.textContent).toContain(notify);
    expect(preview.textContent).toContain(endpoint);
    expect(preview.textContent).not.toContain('private.example.org');
    await click('取消');
    expect(write).not.toHaveBeenCalled();
    await choose('翻译完成发起方', 'sample.dictionary');
    write.mockResolvedValueOnce([bound(binding)]);
    await click('确认选择');
    expect(write).toHaveBeenCalledWith({ change: {
      consumerId: base.id, consumerRevision: consumer.revision, kind: 'event', id: eventSpec.id,
      selection: '', pluginId: provider.manifest.id, revision: provider.revision,
    } });
    expect(host.querySelector('section[aria-label="词典 · 插件协作"]')?.textContent)
      .toContain('处理方 · 便签 · sample.notes');
  });

  it('检查扩展点依赖也要展示双方授权，处理方式不匹配时不能确认', async () => {
    const binding = pointPair('collect');
    const reason = '扩展点的处理方式不符合要求';
    const mismatch = { ...binding, candidates: [{ ...binding.candidates[0], problem: reason }] };
    load.mockResolvedValueOnce([mismatch]);
    inspect.mockResolvedValueOnce({
      ...plan, ready: false, steps: [{ binding: mismatch, status: 'incompatible', target: null, detail: '' }],
    });
    await render(mobile);
    await click('检查依赖');
    const review = () => host.querySelector('ol')!.textContent;
    expect(review()).toContain('版本或处理方式不匹配');
    expect(review()).toContain(reason);
    expect(host.textContent).not.toContain('确认连接 1 项');
    expect(apply).not.toHaveBeenCalled();
    await click('收起检查结果');
    await render(mobile, false);
    await render(mobile);
    inspect.mockResolvedValueOnce({
      ...plan, steps: [{ binding, status: 'connect', target: binding.candidates[0], detail: '' }],
    });
    await click('检查依赖');
    expect(review()).toContain('收集每一份结果');
    expect(review()).toContain(notify);
    expect(review()).toContain(endpoint);
    expect(review()).not.toContain('private.example.org');
    apply.mockResolvedValueOnce([bound(binding)]);
    await click('确认连接 1 项');
    expect(apply).toHaveBeenCalledOnce();
    expect(trigger('翻译完成发起方')?.textContent).toBe('词典');
  });

  it('扩展点的发布和处理单独授权，同名旧事件权限不生成开关', async () => {
    pointPair('first');
    const manifest: PluginManifest = {
      ...base, api: '^2.9',
      services: {
        settings: [], routes: [],
        publishes: plugins[1].manifest.services!.publishes,
        subscribes: plugins[0].manifest.services!.subscribes,
      },
      permissions: { required: [], optional: [
        'point:text.done', 'respond:text.done', 'subscribe:text.done', 'publish:text.done',
      ] },
    };
    plugins = [{ ...installed(manifest), grants: [], enabled: false }];
    await render(mobile);
    await click('启用与管理');
    const dialog = document.querySelector('[role=dialog]')!;
    expect(dialog.querySelectorAll('[role=switch]')).toHaveLength(2);
    const send = toggle('开放扩展点 · 已翻译 · text.done');
    const answer = toggle('响应扩展点 · 翻译完成 · text.done');
    await act(async () => send.click());
    expect(send.getAttribute('aria-checked')).toBe('true');
    expect(answer.getAttribute('aria-checked')).toBe('false');
    expect(dialog.textContent).toContain('结果会交回发起方');
    expect(dialog.textContent).toContain('收到首个非空结果后停止');
  });

  it('只在主动检查时预览，先展示下游订阅和数据接收方，再经一次确认连接全部必需项', async () => {
    const subscription = { id: 'words.changed', name: '词条更新', version: '^2', op: 9 };
    const dictionary = installed({
      ...provider.manifest,
      permissions: { ...provider.manifest.permissions, required: ['provide:text.translate', 'subscribe:words.changed'] },
      services: { ...provider.manifest.services!, subscribes: [subscription] },
    });
    const source = installed({
      ...base, name: '词库', id: 'sample.words',
      permissions: { required: ['publish:words.changed'], optional: [] },
      services: { routes: [], settings: [], publishes: [{ ...subscription, version: '2.0.0' }] },
    });
    plugins = [consumer, dictionary, source];
    const eventTarget: ExchangeCandidate = {
      pluginId: source.manifest.id, revision: source.revision, name: source.manifest.name, version: '2.0.0', problem: null,
    };
    const event: ExchangeBinding = {
      ...optional, ...subscription, consumerId: dictionary.manifest.id, consumerName: dictionary.manifest.name,
      consumerRevision: dictionary.revision, candidates: [eventTarget], required: true,
    };
    load.mockResolvedValue([required, optional, event]);
    inspect.mockResolvedValue({
      ...plan, steps: [{ binding: event, status: 'connect', target: eventTarget, detail: '' }, ...plan.steps],
    });
    await render(mobile);
    expect(inspect).not.toHaveBeenCalled();
    await click('检查依赖');
    expect(inspect).toHaveBeenCalledWith({ id: base.id, revision: consumer.revision });
    const preview = host.querySelector('section[aria-label="便签 · 插件协作"] ol')!;
    const steps = [...preview.children].map((step) => step.textContent);
    expect(steps).toHaveLength(3);
    expect(steps[0]).toContain('事件来源 · 词库 · sample.words');
    expect(steps[0]).toContain('订阅方 · 词典 · sample.dictionary');
    expect(steps[0]).toContain('自动收到事件内容');
    expect(steps[0]).toContain(endpoint);
    expect(steps[1]).toContain('文本翻译');
    expect(steps[1]).toContain('要求 ^1.2');
    expect(steps[1]).toContain('接口 1.3.0');
    expect(steps[2]).toContain('可选订阅未连接');
    expect(preview.textContent).not.toContain('private.example.org');
    expect(host.textContent).toContain('使用这些插件的其他组合');
    await click('取消');
    expect(host.textContent).not.toContain('确认连接 2 项');
    expect(apply).not.toHaveBeenCalled();
    await click('检查依赖');
    const changed = vi.fn();
    const stop = subscribePluginChanges(changed);
    try {
      let finish!: (rows: ExchangeBinding[]) => void;
      apply.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
      await act(async () => {
        button('确认连接 2 项').click();
        button('确认连接 2 项').click();
      });
      expect(button('管理').disabled).toBe(true);
      expect(apply).toHaveBeenCalledOnce();
      expect(apply).toHaveBeenCalledWith({ id: base.id, revision: consumer.revision, fingerprint: plan.fingerprint });
      expect(write).not.toHaveBeenCalled();
      expect(changed).not.toHaveBeenCalled();
      await act(async () => finish([bound(required), optional, {
        ...event, selection: 'updated', pluginId: eventTarget.pluginId, revision: eventTarget.revision,
        providerName: eventTarget.name, problem: null,
      }]));
      expect(changed).toHaveBeenCalledOnce();
      expect(host.textContent).toContain('已在本机连接 2 项依赖');
      expect(trigger('文本翻译提供方')?.textContent).toBe('词典');
      expect(trigger('词条更新事件来源')?.textContent).toBe('词库');
      expect(trigger('翻译完成事件来源')?.textContent).toBe('不使用');
      expect(button('管理').disabled).toBe(false);
    } finally {
      stop();
    }
  });

  it('有多个候选时指向手动选择，不自动接通可选依赖', async () => {
    const alternative = { ...available, name: '词库', pluginId: 'sample.words', revision: 'rev-sample.words' };
    plugins.push(installed({ ...provider.manifest, id: alternative.pluginId, name: alternative.name }));
    const ambiguous = { ...required, candidates: [available, alternative] };
    load.mockResolvedValue([ambiguous, optional]);
    inspect.mockResolvedValue({ ...plan, ready: false, steps: [
      { binding: ambiguous, status: 'ambiguous', target: null, detail: '手动选定一个提供方' }, skipped,
    ] });
    await render(mobile);
    await click('检查依赖');
    expect(host.textContent).toContain('手动选定一个提供方');
    expect(host.textContent).toContain('还有必需项未解决');
    expect(host.textContent).not.toContain('确认连接 ');
    await click('前往该项');
    expect(document.activeElement?.getAttribute('aria-label')).toBe('便签 · 文本翻译');
    await choose('文本翻译提供方', 'sample.dictionary');
    expect(host.textContent).not.toContain('手动选定一个提供方');
    await click('查看待确认项');
    expect(document.activeElement?.getAttribute('aria-label')).toBe('便签 · 文本翻译');
    expect(inspect).toHaveBeenCalledOnce();
    write.mockResolvedValueOnce([bound(required), optional]);
    await click('确认选择');
    expect(write).toHaveBeenCalledOnce();
    expect(apply).not.toHaveBeenCalled();
    inspect.mockResolvedValue({ ...plan, steps: [{ ...proposal, status: 'ready', binding: bound(required) }, skipped] });
    await click('检查依赖');
    expect(host.textContent).toContain('必需项已就绪');
    expect(host.textContent).not.toContain('确认连接 ');
    await click('收起检查结果');
    expect(host.textContent).not.toContain('必需项已就绪');
  });

  it('预览后授权有变化须刷新，不自动换用新插件或重新提交', async () => {
    inspect.mockResolvedValueOnce(plan);
    await render(mobile);
    await click('检查依赖');
    apply.mockRejectedValueOnce({ kind: 'PluginConflict', message: '下游已切换账号，请核对。' });
    await click('确认连接 1 项');
    expect(host.textContent).toContain('下游已切换账号，请核对。');
    expect(host.textContent).not.toContain('确认连接 1 项');
    expect(apply).toHaveBeenCalledOnce();
    expect(load).toHaveBeenCalledTimes(2);
    expect(write).not.toHaveBeenCalled();
  });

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
        'provide:demo', 'require:demo', 'subscribe:demo', 'publish:demo', 'point:demo', 'respond:demo', 'files.share', 'memory.manage',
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
    load.mockResolvedValueOnce([]);
    await render(mobile);
    await click('启用与管理');
    const dialog = document.querySelector('[role=dialog]')!;
    const labels = [...dialog.querySelectorAll('[role=switch]')].map((item) => item.getAttribute('aria-label'));
    expect(labels).toHaveLength(2);
    expect(labels).toContain('应用操作 · ' + (mobile ? '读取终端选区' : '读取当前草稿'));
    expect(dialog.textContent).toContain('由你点击');
    expect(dialog.textContent).toContain('本机不支持');
    expect(dialog.textContent).toContain('当前版本不支持');
    expect(load).toHaveBeenCalledOnce();
    expect(write).not.toHaveBeenCalled();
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
  load.mockResolvedValueOnce([]);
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
  expect(load).toHaveBeenCalledOnce();
  expect(write).not.toHaveBeenCalled();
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

describe('协作依赖检查的失效与恢复', () => {
  it.each([
    ['unauthorized', '未授权', '需要双方授权'],
    ['missing', '缺少插件', '还未安装提供方'],
    ['incompatible', '版本不匹配', '需要匹配的版本'],
    ['stale', '原选择已失效', '更换插件后请重新选择'],
    ['cycle', '循环依赖', '互相依赖，无法使用'],
    ['blocked', '下游未就绪', '先处理其他必需项'],
  ] as const)('必需项 %s 时不提供确认入口，保留具体诊断', async (status, label, detail) => {
    const binding = { ...required, candidates: status === 'missing' ? [] : [incompatible],
      pluginId: status === 'stale' ? 'sample.old' : null };
    load.mockResolvedValueOnce([binding, optional]);
    inspect.mockResolvedValueOnce({ ...plan, ready: false, steps: [{ binding, status, target: null, detail }, skipped] });
    await render(false);
    await click('检查依赖');
    const diagnostics = host.querySelector('ol')!;
    expect(diagnostics.textContent).toContain(label);
    expect(diagnostics.textContent).toContain(detail);
    if (status === 'incompatible') expect(diagnostics.textContent).toContain('旧词典 · sample.old · 1.0.0');
    expect(host.textContent).not.toContain('确认连接 ');
    expect(apply).not.toHaveBeenCalled();
  });

  it('预览读取失败可重试，已就绪项保留接收方权限说明', async () => {
    const existing = bound(required);
    load.mockResolvedValueOnce([existing, optional]);
    inspect.mockRejectedValueOnce({ kind: 'Other', message: '暂时无法读取本机依赖' })
      .mockResolvedValueOnce({ ...plan, steps: [{ ...proposal, binding: existing, status: 'ready' }, skipped] });
    await render(true);
    await click('检查依赖');
    expect(host.textContent).toContain('暂时无法读取本机依赖');
    await click('检查依赖');
    expect(host.textContent).not.toContain('暂时无法读取本机依赖');
    expect(host.textContent).toContain('查看已选插件的授权');
    expect(host.textContent).not.toContain('确认连接 ');
    expect(inspect).toHaveBeenCalledTimes(2);
    expect(apply).not.toHaveBeenCalled();
  });

  it('已主动断开的必需项不会趁另一项检查时被重新连接', async () => {
    const disconnected = { ...required, selection: 'user-disconnected' };
    load.mockResolvedValueOnce([disconnected, optional]);
    inspect.mockResolvedValueOnce({ ...plan, ready: false, steps: [
      { binding: disconnected, status: 'stale', target: null, detail: '之前已断开连接，恢复使用需手动选择。' }, skipped,
    ] });
    await render(true);
    await click('检查依赖');
    expect(host.textContent).toContain('之前已断开连接，恢复使用需手动选择');
    expect(host.textContent).not.toContain('确认连接 ');
    expect(host.textContent).not.toContain('原选择已失效');
    expect(apply).not.toHaveBeenCalled();
  });

  it('可选订阅来源失效只影响该项，不连回旧订阅或阻止补齐必需项', async () => {
    const stale = { ...bound(optional), revision: null, problem: '原订阅已失效' };
    load.mockResolvedValueOnce([required, stale]);
    inspect.mockResolvedValueOnce({ ...plan, steps: [
      proposal, { binding: stale, status: 'stale', target: null, detail: '请重新选择订阅来源。' },
    ] });
    await render(true);
    await click('检查依赖');
    expect(host.textContent).toContain('请重新选择订阅来源');
    expect(host.textContent).not.toContain('还有必需项未解决');
    apply.mockResolvedValueOnce([bound(required), stale]);
    await click('确认连接 1 项');
    expect(trigger('文本翻译提供方')?.textContent).toBe('词典');
    expect(trigger('翻译完成事件来源')?.textContent).toBe('原选择已失效');
    expect(write).not.toHaveBeenCalled();
  });

  it.each([
    { ...required, selection: 'user-disconnected' },
    { ...required, required: false },
    bound(required),
  ])('不展示覆盖原选择、重新接通或擅自补齐可选项的建议（%#）', async (binding) => {
    load.mockResolvedValueOnce([binding, optional]);
    inspect.mockResolvedValueOnce({ ...plan, steps: [{ ...proposal, binding }] });
    await render(false);
    await click('检查依赖');
    expect(host.textContent).toContain('检查期间插件或选择已变化');
    expect(host.textContent).not.toContain('确认连接 ');
    expect(apply).not.toHaveBeenCalled();
  });

  it.each([
    { ...proposal, binding: { ...required, selection: 'updated' } },
    { ...proposal, binding: { ...required, consumerRevision: 'other' } },
    { ...proposal, binding: { ...optional, dispatch: 'first' as const }, target: null, status: 'optional' as const },
    { ...proposal, target: { ...available, revision: 'other' } },
    { ...proposal, target: null },
  ])('预览与本机快照不符时不展示错误接收方或提交（%#）', async (step) => {
    inspect.mockResolvedValueOnce({ ...plan, steps: [step] });
    await render(false);
    await click('检查依赖');
    expect(host.textContent).toContain('检查期间插件或选择已变化');
    expect(host.textContent).not.toContain(endpoint);
    expect(host.textContent).not.toContain('确认连接 ');
    expect(load).toHaveBeenCalledTimes(2);
    expect(apply).not.toHaveBeenCalled();
  });

  it('设置页退回再进入后，晚到的检查结果不接管新页面', async () => {
    let finish!: (value: DependencyPlan) => void;
    inspect.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    await render(true);
    await click('检查依赖');
    expect(host.textContent).toContain('正在检查本机依赖');
    await render(true, false);
    await render(true);
    await act(async () => finish(plan));
    expect(host.textContent).not.toContain('确认连接 ');
    expect(button('检查依赖').disabled).toBe(false);
    expect(apply).not.toHaveBeenCalled();
  });

  it('写入期间退出只通知刷新，不广播旧列表或覆盖新页面', async () => {
    let finish!: (rows: ExchangeBinding[]) => void;
    inspect.mockResolvedValueOnce(plan);
    apply.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    await render(true);
    await click('检查依赖');
    const changed = vi.fn();
    const stop = subscribePluginChanges(changed);
    try {
      await click('确认连接 1 项');
      await render(true, false);
      await render(true);
      await act(async () => finish([bound(required), optional]));
      expect(changed).toHaveBeenCalledWith(undefined);
      expect(host.textContent).not.toContain('已在本机连接');
      expect(host.textContent).toContain('尚未选择提供方');
    } finally {
      stop();
    }
  });
});
