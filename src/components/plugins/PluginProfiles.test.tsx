// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { invoke } from '@tauri-apps/api/core';
import { ModeSelector } from '@/components/agent/panel/ModeSelector';
import MobileSheet from '@/mobile/ui/MobileSheet';
import MobileSelect from '@/mobile/ui/MobileSelect';
import { resetBackHandlers } from '@/lib/backHandler';
import { emptyRegistry, pluginChannelUrl } from '@/lib/llmRegistry';
import { accountPlugin, multiModelPlugin } from '@/lib/modelPlugin.test-fixture';
import {
  publishPluginList, toolProviderLabels, type InstalledPlugin, type ProviderBinding,
} from '@/lib/localPlugins';
import type { ExchangeBinding } from '@/lib/pluginExchange';
import type { LlmRegistry } from '@/lib/types';
import { newProfile, type PluginProfile, type ProfileState } from '@/lib/pluginProfiles';
import { PluginProfiles } from './PluginProfiles';

const { ipc } = vi.hoisted(() => ({ ipc: vi.fn<typeof invoke>() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: ipc }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));

const originalScroll = HTMLElement.prototype.scrollIntoView;
const registry: LlmRegistry = {
  ...emptyRegistry(),
  channels: [{ id: 'c', name: '本机模型', baseUrl: 'http://127.0.0.1', enabled: true }],
  models: [{ id: 'm', channelId: 'c', modelName: '测试模型' }],
};
const installed = accountPlugin('example.memory', '外部记忆');
installed.manifest.services!.providers = [{ kind: 'memory', op: 5 }];
installed.grants.push('provider:memory');
const member = { id: 'example.memory', name: '外部记忆', revision: installed.revision };
const saved: PluginProfile = {
  ...newProfile(), id: 'p', revision: 'r1', name: '日常', plugins: [member],
  modelId: 'm', inUse: 1, problem: null,
};
const model = vi.fn<(conversationId: string, modelId: string, scope: 'conversationOnly') => Promise<void>>();
const write = vi.fn<() => Promise<ProfileState>>();
let profiles: ProfileState;
let plugins: InstalledPlugin[];
let bindings: ExchangeBinding[];
let globalProviders: ProviderBinding[];
let providerError: string;
let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  HTMLElement.prototype.scrollIntoView = vi.fn();
  profiles = { profiles: [saved], activeId: null, selection: 's1' };
  plugins = [installed];
  bindings = [];
  globalProviders = [];
  providerError = '';
  model.mockResolvedValue(undefined);
  ipc.mockImplementation(async (cmd) => {
    switch (cmd) {
      case 'plugin_profiles': return profiles;
      case 'plugin_list': return plugins;
      case 'plugin_providers':
        if (providerError) throw { kind: 'PluginStorage', message: providerError };
        return globalProviders;
      case 'plugin_exchange_list': return bindings;
      case 'plugin_profile_change': return write();
      default: throw new Error('意外调用 ' + cmd);
    }
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  resetBackHandlers();
  HTMLElement.prototype.scrollIntoView = originalScroll;
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

async function render(mobile: boolean, conversationId = '对话一', models = registry) {
  const props = { conversationId, registry: models, setConversationModel: model };
  await act(async () => root.render(mobile
    ? <PluginProfiles key={conversationId} {...props} open Sheet={MobileSheet} Picker={MobileSelect} onClose={vi.fn()} />
    : <ModeSelector mode="agent" setMode={vi.fn()} profileSession={props} />,
  ));
}

function button(name: string) {
  const result = Array.from(document.querySelectorAll('button'))
    .find((node) => node.getAttribute('aria-label') === name || node.textContent === name);
  expect(result, name).toBeDefined();
  return result!;
}

async function click(name: string) {
  const node = button(name);
  await act(async () => node.click());
}

async function open(mobile: boolean, models = registry) {
  await render(mobile, '对话一', models);
  if (!mobile) {
    // 由实际桌面输入区的模式菜单进入，未进入组合页时不读取密钥状态。
    await click('Agent');
    expect(ipc).not.toHaveBeenCalledWith('plugin_list');
    await click('插件组合');
  }
}

async function pick(label: string, text: string) {
  const trigger = document.querySelector<HTMLButtonElement>('button[aria-label^="' + label + '"]');
  await act(async () => trigger!.click());
  const popovers = document.querySelectorAll('[role=listbox]:not(.dropdown-exit),[role=radiogroup]');
  const options = [...popovers[popovers.length - 1].querySelectorAll<HTMLElement>('[role=option],[role=radio]')];
  const choice = options.find((node) => node.textContent?.includes(text));
  expect(choice, text).toBeDefined();
  await act(async () => {
    if (choice!.matches('[role=radio]')) choice!.click();
    else choice!.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
  });
}

describe.each([false, true])('会话插件组合 手机=%s', (mobile) => {
  it('按实际工具分别显示处理顺序，预留权限和未授权目标不进入组合', async () => {
    function handler(id: string, name: string, chainTools: string[]) {
      const item = accountPlugin(id, name);
      item.manifest.api = '^2.11';
      item.manifest.services!.hooks = [{ event: 'toolChain', op: 5 }];
      item.manifest.services!.chainTools = chainTools;
      item.manifest.permissions.optional.push('hook:toolChain');
      item.grants.push('hook:toolChain');
      return item;
    }
    const first = handler('a', '筛选', ['web_search', 'job_list']);
    const second = handler('b', '翻译', ['http_get', 'web_search']);
    const stale = handler('c', '旧版', []);
    const denied = handler('d', '已撤销', ['web_search']);
    denied.grants = denied.grants.filter((id) => id !== 'hook:toolChain');
    first.manifest.services!.providers = [{ kind: 'tool.read_file', op: 6 }];
    second.manifest.services!.providers = [{ kind: 'webSearch', op: 6 }];
    second.manifest.permissions.optional.push('provider:webSearch');
    second.grants.push('provider:webSearch');
    first.manifest.services!.callTools = ['list_directory', 'read_file'];
    first.manifest.permissions.optional.push('invoke:tool.list_directory', 'invoke:tool.read_file', 'provider:tool.read_file');
    first.grants.push('invoke:tool.list_directory', 'provider:tool.read_file');
    plugins = [installed, first, second, stale, denied];
    await open(mobile);
    await click('编辑组合 日常');
    expect(document.querySelector('[aria-label="旧版 · c"]')).toBeNull();
    expect(document.querySelector('[aria-label="已撤销 · d"]')).toBeNull();
    expect(button('筛选 · a').textContent).toContain('按顺序处理查询工具（联网搜索、后台作业列表）');
    expect(button('筛选 · a').textContent).toContain('可申请调用 1 项工具');
    await click('筛选 · a');
    await click('翻译 · b');
    expect(document.body.textContent).toContain('申请调用工具 · 列出目录');
    expect(document.body.textContent).not.toContain('申请调用工具 · 读取文件');
    expect(document.body.textContent).toContain('联网搜索 · 筛选 → 翻译');
    expect(document.body.textContent).not.toContain('网页获取 · 筛选 → 翻译');
    expect(document.body.textContent).not.toContain('后台作业列表 · 筛选 → 翻译');
    await click('上移 翻译 · b');
    expect(document.body.textContent).toContain('联网搜索 · 翻译 → 筛选');
    await pick('联网搜索', '翻译');
    expect(document.body.textContent).not.toContain('联网搜索 · 翻译 → 筛选');
    expect(document.body.textContent).toContain('已选插件接管联网搜索，这些查询会跳过「按顺序处理查询工具」');
    await click('恢复内置服务');
    expect(document.body.textContent).toContain('联网搜索 · 翻译 → 筛选');
    expect(write).not.toHaveBeenCalled();
  });

  it('独立扩展点和响应插件按实际声明加入组合，旧单向权限不能替代', async () => {
    const source = accountPlugin('source', '词库');
    const handler = accountPlugin('handler', '校对');
    const event = { id: 'words.check', name: '检查词条', dispatch: 'collect' as const };
    source.manifest.services!.publishes = [{ ...event, version: '1.0.0' }];
    handler.manifest.services!.subscribes = [{ ...event, version: '^1', op: 5 }];
    const oneWay = structuredClone(handler);
    oneWay.manifest.id = 'other';
    oneWay.grants.push('subscribe:words.check');
    source.grants.push('point:words.check');
    handler.grants.push('respond:words.check');
    plugins = [installed, source, handler, oneWay];
    bindings = [{
      ...event, kind: 'event', version: '^1', required: true, granted: true,
      consumerId: 'handler', consumerName: '校对', consumerRevision: handler.revision, selection: 'bind',
      providerName: '词库', pluginId: 'source', revision: source.revision,
      waitingForDependencies: false, candidates: [], problem: null,
    }];
    await open(mobile);
    await click('编辑组合 日常');
    expect(document.querySelector('[aria-label="校对 · other"]')).toBeNull();
    expect(document.body.textContent).toContain('开放扩展点');
    expect(document.body.textContent).toContain('响应扩展点');
    await click('校对 · handler');
    expect(document.body.textContent).toContain('请把「词库」加入组合');
    expect(button('保存组合').disabled).toBe(true);
    await click('词库 · source');
    expect(document.body.textContent).toContain('扩展点按处理方的插件标识顺序运行');
    expect(button('保存组合').disabled).toBe(false);
    expect(write).not.toHaveBeenCalled();
  });

  it('多个获准的任务引擎不能共用组合，可以取消其中一项再保存', async () => {
    const engine = accountPlugin('a', '巡检');
    engine.manifest.services!.hooks = [{ event: 'agentEngine', op: 5 }];
    engine.grants.push('hook:agentEngine');
    const second = structuredClone(engine);
    second.manifest.id = 'b';
    second.manifest.name = '开发';
    engine.grants.push('engine.replyText');
    second.grants.push('engine.userText');
    plugins = [installed, engine, second];
    await open(mobile);
    await click('编辑组合 日常');
    expect(button('巡检 · a').textContent).toContain('读取最终回复正文');
    expect(button('巡检 · a').textContent).not.toContain('读取本轮用户正文');
    expect(button('开发 · b').textContent).toContain('读取本轮用户正文');
    expect(button('开发 · b').textContent).not.toContain('读取最终回复正文');
    await click('巡检 · a');
    expect(button('保存组合').disabled).toBe(false);
    await click('开发 · b');
    expect(document.body.textContent).toContain('「巡检」和「开发」都会接管任务流程');
    expect(button('保存组合').disabled).toBe(true);
    await click('巡检 · a');
    expect(button('保存组合').disabled).toBe(false);
    expect(document.body.textContent).not.toContain('都会接管任务流程');
    expect(write).not.toHaveBeenCalled();
  });

  it('查看和调整处理顺序，按成员修订保存，取消编辑保留原顺序', async () => {
    const extra = accountPlugin('example.z', '校对');
    extra.manifest.services!.hooks = [
      { event: 'replyTransform', op: 5 }, { event: 'afterTool', op: 6 }, { event: 'toolPlan', op: 7 },
    ];
    extra.grants.push('hook:replyTransform', 'hook:afterTool', 'hook:toolPlan');
    const last = { id: extra.manifest.id, revision: extra.revision, name: extra.manifest.name };
    const other = { id: 'example.a', name: '整理', revision: 'rev-first' };
    plugins = [
      { ...extra, manifest: { ...extra.manifest, id: other.id, name: other.name }, revision: other.revision },
      installed, extra,
    ];
    const original = { ...saved, plugins: [last, other] };
    profiles = { ...profiles, profiles: [original], activeId: original.id };
    const selected = () => [...document.querySelectorAll('[role="checkbox"][aria-checked="true"]')]
      .map((entry) => entry.getAttribute('aria-label'));
    await open(mobile);
    expect(document.body.textContent).toContain('处理顺序 · 校对 → 整理');
    await click('编辑组合 日常');
    expect(document.body.textContent).toContain('改写模型回复 · 校对 → 整理');
    expect(document.body.textContent).toContain('执行工具后 · 校对、整理（依次通知，各自异步完成）');
    expect(document.body.textContent).toContain('调整工具调用 · 校对、整理（都收到原始参数。若多个插件同时要求改写，本次调用会停止）');
    expect(selected()).toEqual(['校对 · example.z', '整理 · example.a']);
    expect(button('上移 校对 · example.z').disabled).toBe(true);
    expect(button('下移 整理 · example.a').disabled).toBe(true);
    button('下移 校对 · example.z').focus();
    await click('下移 校对 · example.z');
    expect(document.body.textContent).toContain('改写模型回复 · 整理 → 校对');
    expect(selected()).toEqual(['整理 · example.a', '校对 · example.z']);
    expect(button('下移 校对 · example.z').disabled).toBe(true);
    expect(document.activeElement).toBe(button('上移 校对 · example.z'));
    expect(button('外部记忆 · example.memory').getAttribute('aria-checked')).toBe('false');
    await click('取消');
    expect(write).not.toHaveBeenCalled();
    await click('编辑组合 日常');
    expect(selected()).toEqual(['校对 · example.z', '整理 · example.a']);
    await click('上移 整理 · example.a');
    write.mockResolvedValueOnce({
      ...profiles, profiles: [{ ...original, revision: 'r2', plugins: [other, last] }],
    });
    await click('保存组合');
    expect(ipc).toHaveBeenCalledWith('plugin_profile_change', {
      conversationId: '对话一',
      change: { op: 'save', profile: {
        id: original.id, name: original.name, revision: original.revision, modelId: original.modelId,
        plugins: [{ id: other.id, revision: other.revision }, { id: last.id, revision: last.revision }],
        providers: original.providers,
      } },
    });
    expect(document.body.textContent).toContain('处理顺序 · 整理 → 校对');
    expect(model).not.toHaveBeenCalled();
  });

  it('多个流程入口可共同选用，提示同一步做出多个决定会停止，不把排序当成覆盖', async () => {
    const first = accountPlugin('decision.one', '分配');
    const other = accountPlugin('decision.two', '督办');
    first.manifest.services!.hooks = [{ event: 'workflow', op: 1 }];
    first.grants.push('hook:workflow');
    other.manifest.services!.hooks = [{ event: 'agentEngine', op: 1 }];
    other.grants.push('hook:agentEngine');
    plugins = [installed, first, other];
    await open(mobile);
    await click('编辑组合 日常');
    await click('分配 · decision.one');
    expect(document.body.textContent).not.toContain('同一步若提出多个决定');
    await click('督办 · decision.two');
    expect(document.body.textContent).toContain('同一步若提出多个决定');
    expect(button('保存组合').disabled).toBe(false);
    await click('分配 · decision.one');
    expect(document.body.textContent).not.toContain('同一步若提出多个决定');
  });

  it('跟随全局时显示实际对话服务和失效项，后台变更复用清单，不向对话引入设备级选择', async () => {
    const binding: ProviderBinding = {
      kind: 'memory', name: member.name, pluginId: member.id, revision: member.revision,
      selection: 's', changedAt: 0,
    };
    globalProviders = [binding, { ...binding, kind: 'tool.search_files', revision: null },
      { ...binding, kind: 'notification', revision: null }];
    await open(mobile);
    expect(document.body.textContent).toContain('长期记忆 · 外部记忆');
    expect(document.body.textContent).toContain('搜索文件 · 外部记忆（example.memory） · 已失效');
    expect(document.body.textContent).not.toContain('完成通知');
    globalProviders = [];
    await act(async () => publishPluginList(plugins));
    expect(document.body.textContent).not.toContain('搜索文件 · 外部记忆');
    expect(ipc.mock.calls.filter(([name]) => name === 'plugin_list')).toHaveLength(1);
    expect(write).not.toHaveBeenCalled();
  });

  it('全局预览读取失败时仍可编辑独立组合，重试不更改任何选择', async () => {
    providerError = '本机服务暂时不可读';
    await open(mobile);
    expect(document.body.textContent).toContain('全局服务读取失败，本机服务暂时不可读');
    expect(button('编辑组合 日常').disabled).toBe(false);
    providerError = '';
    await click('重新读取');
    expect(document.body.textContent).not.toContain('全局服务读取失败');
    expect(write).not.toHaveBeenCalled();
  });

  it('组合替换同名工具只执行显式选择，换序或移除成员不会自动选中另一个，恢复内置分组提交', async () => {
    const a = accountPlugin('reader.a', '文件插件');
    a.manifest.services!.providers = [{ kind: 'tool.read_file', op: 1 }, { kind: 'tool.system_info', op: 2 }];
    a.grants.push('provider:tool.read_file');
    const b = structuredClone(a);
    b.manifest.id = 'reader.b';
    b.revision = 'b';
    plugins = [installed, a, b];
    await open(mobile);
    await click('编辑组合 日常');
    await click('文件插件 · reader.a');
    await click('文件插件 · reader.b');
    expect(document.body.textContent).toContain('读取文件 · 2 个插件可选');
    expect(document.body.textContent).not.toContain('系统信息');
    expect(document.body.textContent).not.toContain('恢复内置工具');
    await pick('长期记忆', member.name);
    await pick('读取文件', 'reader.b');
    expect(document.body.textContent).toContain('reader.b · 接收文件路径');
    expect(document.body.textContent).toContain('切回内置工具并启动新任务');
    await click('上移 文件插件 · reader.b');
    expect(document.body.textContent).toContain('reader.b · 接收文件路径');
    await click('文件插件 · reader.b');
    expect(button('保存组合').disabled).toBe(true);
    expect(document.body.textContent).toContain('原选择不可用');
    await click('恢复内置工具');
    expect(write).not.toHaveBeenCalled();
    expect(button('保存组合').disabled).toBe(false);
    write.mockResolvedValueOnce(profiles);
    await click('保存组合');
    expect(ipc).toHaveBeenLastCalledWith('plugin_profile_change', {
      conversationId: '对话一', change: { op: 'save', profile: expect.objectContaining({
        providers: saved.providers.map((choice) => choice.kind === 'memory' ? { ...choice, pluginId: member.id } : choice),
      }) },
    });
  });

  it('替换工具只按成员修订写入当前组合，恢复服务不会清掉工具选择，工具失效后保留原目标', async () => {
    const tool = structuredClone(installed);
    tool.manifest.services!.providers!.push({ kind: 'tool.search_files', op: 6 }, { kind: 'imageGeneration', op: 7 });
    tool.grants.push('provider:tool.search_files', 'provider:imageGeneration');
    plugins = [tool];
    await open(mobile);
    await click('编辑组合 日常');
    await pick('搜索文件', member.name);
    await pick('图片生成', member.name);
    await pick('长期记忆', member.name);
    await click('恢复内置服务');
    expect(write).not.toHaveBeenCalled();
    const providers = saved.providers.map((choice) =>
      choice.kind === 'tool.search_files' ? { ...choice, pluginId: member.id } : choice);
    profiles = { ...profiles, profiles: [{ ...saved, providers }] };
    write.mockResolvedValueOnce(profiles);
    await click('保存组合');
    expect(ipc).toHaveBeenLastCalledWith('plugin_profile_change', {
      conversationId: '对话一', change: { op: 'save', profile: expect.objectContaining({ providers }) },
    });
    expect(document.body.textContent).toContain('替换工具 · 搜索文件 · 外部记忆');
    expect(model).not.toHaveBeenCalled();
    profiles = { ...profiles, profiles: [{ ...saved, providers, plugins: [{ ...member, revision: null }] }] };
    await act(async () => publishPluginList([{ ...tool, revision: 'new' }]));
    expect(document.body.textContent).toContain('替换工具 · 搜索文件 · 外部记忆 · 已失效');
    expect(button('选用组合 日常').disabled).toBe(true);
    expect(write).toHaveBeenCalledTimes(1);
  });

  it('重新选择失效成员留在原位置，未确认前无法借排序恢复它', async () => {
    const extra = accountPlugin('example.a', '清理');
    extra.manifest.services!.hooks = [{ event: 'toolResult', op: 5 }];
    extra.grants.push('hook:toolResult');
    plugins = [extra, installed];
    profiles = { ...profiles, profiles: [{ ...saved, plugins: [
      { ...member, revision: null }, { id: 'example.a', name: '清理', revision: extra.revision },
    ] }] };
    await open(mobile);
    await click('编辑组合 日常');
    expect(button('保存组合').disabled).toBe(true);
    expect(document.querySelector('[aria-label="下移 外部记忆 · example.memory"]')).toBeNull();
    await click('外部记忆 · example.memory');
    expect(button('上移 外部记忆 · example.memory').disabled).toBe(true);
    expect(button('下移 清理 · example.a').disabled).toBe(true);
    expect(button('保存组合').disabled).toBe(false);
  });

  it('只列已勾选且授权的对话服务，移除成员不代替用户切回内置', async () => {
    const mixed = structuredClone(installed);
    mixed.manifest.services!.providers = [
      { kind: 'conversationTitle', op: 5 }, { kind: 'historySummary', op: 6 },
      { kind: 'modelRouting', op: 7 }, { kind: 'filePreview', op: 8 },
    ];
    mixed.grants = ['provider:conversationTitle', 'provider:modelRouting', 'provider:filePreview'];
    const global = accountPlugin('example.global', '设备服务');
    global.manifest.services!.providers = [
      { kind: 'notification', op: 5 }, { kind: 'historySearch', op: 6 }, { kind: 'historySummary', op: 7 },
    ];
    global.grants = ['provider:historySearch', 'provider:notification'];
    plugins = [mixed, global];
    await open(mobile);
    await click('编辑组合 日常');
    expect(document.querySelector('[aria-label="设备服务 · example.global"]')).toBeNull();
    expect(document.body.textContent).not.toContain('文件预览');
    expect(document.body.textContent).not.toContain('历史压缩');
    expect(document.body.textContent).toContain('模型路由');
    expect(document.body.textContent).not.toContain('长期记忆');
    await pick('对话标题', member.name);
    expect(document.body.textContent).toContain('首条用户消息中可核对的正文');
    await click('外部记忆 · example.memory');
    expect(document.body.textContent).toContain('原选择不可用');
    expect(button('保存组合').disabled).toBe(true);
    await pick('对话标题', '内置服务');
    expect(document.body.textContent).not.toContain('服务提供方');
    expect(button('保存组合').disabled).toBe(false);
    expect(write).not.toHaveBeenCalled();
  });

  it('新建组合明确选择插件、服务和模型，先保存再应用，只改变此对话', async () => {
    profiles = { ...profiles, profiles: [] };
    await open(mobile);
    await click('新建组合');
    expect(document.body.textContent).not.toContain('服务提供方');
    const input = document.querySelector<HTMLInputElement>('input[placeholder]')!;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, ' 日常 ');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('外部记忆 · example.memory');
    await pick('长期记忆', '外部记忆');
    await pick('组合模型', '测试模型');
    const providers = saved.providers.map(({ kind }) => ({
      kind, pluginId: kind === 'memory' ? member.id : null,
    }));
    expect(providers.map(({ kind }) => kind)).toEqual([
      'memory', 'webSearch', 'webFetch', 'imageGeneration', 'conversationTitle', 'historySummary', 'modelRouting',
      ...Object.keys(toolProviderLabels),
    ]);
    const first = { ...profiles, profiles: [{ ...saved, providers }] };
    write.mockResolvedValueOnce(first);
    await click('保存组合');
    expect(ipc).toHaveBeenCalledWith('plugin_profile_change', {
      conversationId: '对话一',
      change: { op: 'save', profile: {
        id: null, name: '日常', modelId: 'm', revision: null, providers,
        plugins: [{ id: member.id, revision: member.revision }],
      } },
    });
    expect(model).not.toHaveBeenCalled();
    write.mockResolvedValueOnce({ ...first, activeId: 'p', selection: 's2' });
    await click('选用组合 日常');
    expect(ipc).toHaveBeenLastCalledWith('plugin_profile_change', {
      conversationId: '对话一', change: { op: 'select', id: 'p', revision: 'r1', selection: 's1' },
    });
    expect(model).toHaveBeenCalledWith('对话一', 'm', 'conversationOnly');
    expect(document.body.textContent).toContain('已选用「日常」');
    write.mockResolvedValueOnce(first);
    await click('恢复全局');
    expect(ipc).toHaveBeenLastCalledWith('plugin_profile_change', {
      conversationId: '对话一', change: { op: 'select', id: null, revision: null, selection: 's2' },
    });
    expect(model).toHaveBeenCalledTimes(1);
  });

  it('同名重装不能顶替失效修订，必须重新选中才能更新组合', async () => {
    profiles = { ...profiles, profiles: [{ ...saved, plugins: [{ ...member, revision: null }] }] };
    await open(mobile);
    expect(button('选用组合 日常').disabled).toBe(true);
    await click('编辑组合 日常');
    expect(button('保存组合').disabled).toBe(true);
    expect(button('外部记忆 · example.memory').getAttribute('aria-checked')).toBe('false');
    await click('外部记忆 · example.memory');
    expect(button('保存组合').disabled).toBe(false);
    plugins = [{ ...installed, revision: '下一修订' }];
    await act(async () => publishPluginList(plugins));
    expect(button('保存组合').disabled).toBe(true);
    await click('取消');
    expect(write).not.toHaveBeenCalled();
  });

  it('未授权扩展不出现在可选清单，允许显式保存空组合关闭 Agent 扩展', async () => {
    plugins = [{ ...installed, grants: installed.grants.filter((grant) => grant !== 'provider:memory') }];
    await open(mobile);
    await click('编辑组合 日常');
    expect(document.querySelector('[role=checkbox]')).toBeNull();
    expect(button('保存组合').disabled).toBe(true);
    await click('移除失效插件 外部记忆');
    write.mockResolvedValueOnce({ ...profiles, profiles: [{ ...saved, plugins: [] }] });
    await click('保存组合');
    expect(write).toHaveBeenCalledOnce();
    expect(ipc).toHaveBeenLastCalledWith('plugin_profile_change', {
      conversationId: '对话一',
      change: { op: 'save', profile: { id: 'p', revision: 'r1', name: '日常', plugins: [], providers: saved.providers, modelId: 'm' } },
    });
    expect(model).not.toHaveBeenCalled();
  });

  it('缺少协作方时明确提示加入，未授权、停用或缺失的模型不会冒用其他模型', async () => {
    const dependency = accountPlugin('translator', '翻译工具');
    dependency.manifest.services!.provides = [{ id: 'text.translate', name: '翻译', op: 8, version: '1.0.0' }];
    dependency.grants.push('provide:text.translate');
    const consumer = structuredClone(installed);
    consumer.manifest.services!.requires = [{ id: 'text.translate', name: '翻译', version: '^1' }];
    consumer.grants.push('require:text.translate');
    plugins = [consumer, dependency];
    bindings = [{
      id: 'text.translate', name: '翻译', kind: 'capability', version: '^1', required: true, granted: true,
      consumerId: member.id, consumerName: member.name, consumerRevision: installed.revision, selection: 'bind',
      providerName: '翻译工具', pluginId: 'translator', revision: dependency.revision,
      waitingForDependencies: false, candidates: [], problem: null,
    }];
    const models = {
      ...registry,
      channels: [{ ...registry.channels[0], baseUrl: pluginChannelUrl('missing'), apiProtocol: 'plugin' }],
    };
    await open(mobile, models);
    expect(document.body.textContent).toContain('请把「翻译工具」加入组合');
    await click('编辑组合 日常');
    await act(async () => publishPluginList([consumer, { ...dependency, revision: 'new' }]));
    expect(document.body.textContent).toContain('协作插件已变化');
    expect(document.querySelector('[aria-label="加入协作插件 translator"]')).toBeNull();
    expect(button('保存组合').disabled).toBe(true);
    await act(async () => publishPluginList(plugins));
    await click('加入协作插件 translator');
    expect(button('翻译工具 · translator').getAttribute('aria-checked')).toBe('true');
    expect(document.body.textContent).toContain('本机未安装该插件');
    expect(button('保存组合').disabled).toBe(true);
    expect(write).not.toHaveBeenCalled();
  });

  it.each([undefined, 'paid'])('组合先核对渠道授权，再按插件主体检查必需协作方（供应商 %s）', async (providerId) => {
    const channel = providerId ? multiModelPlugin() : accountPlugin('local.model', '本机问答');
    channel.manifest.services!.requires = [{ id: 'text.translate', name: '翻译', version: '^1' }];
    channel.grants.push('require:text.translate');
    profiles = { ...profiles, profiles: [{ ...saved, plugins: [] }] };
    plugins = [channel];
    bindings = [{
      id: 'text.translate', name: '翻译', kind: 'capability', version: '^1', required: true, granted: true,
      consumerId: channel.manifest.id, consumerName: channel.manifest.name, consumerRevision: channel.revision, selection: 'bind',
      providerName: '翻译工具', pluginId: 'translator', revision: null,
      waitingForDependencies: true, candidates: [], problem: '所选插件缺少必需依赖',
    }];
    const baseUrl = pluginChannelUrl(channel.manifest.id, providerId);
    await open(mobile, {
      ...registry, channels: [{ ...registry.channels[0], baseUrl, apiProtocol: 'plugin' }],
    });
    if (providerId) {
      expect(document.body.textContent).toContain('尚未获得联网授权');
      expect(button('选用组合 日常').disabled).toBe(true);
      plugins = [{ ...channel, grants: [...channel.grants, 'network:billing'] }];
      await act(async () => publishPluginList(plugins));
    }
    expect(document.body.textContent).toContain(`模型插件「${channel.manifest.name}」需要「翻译」`);
    expect(button('选用组合 日常').disabled).toBe(true);
    bindings = [{ ...bindings[0], revision: 'ok', waitingForDependencies: false, problem: null }];
    await act(async () => publishPluginList(plugins));
    expect(button('选用组合 日常').disabled).toBe(false);
    expect(model).not.toHaveBeenCalled();
  });

  it('删除使用中的组合必须确认解绑范围，取消不提交', async () => {
    profiles = { ...profiles, activeId: 'p' };
    await open(mobile);
    await click('编辑组合 日常');
    await click('删除组合');
    expect(document.body.textContent).toContain('1 个对话将恢复全局');
    await click('取消');
    expect(write).not.toHaveBeenCalled();
    await click('删除组合');
    write.mockResolvedValueOnce({ profiles: [], activeId: null, selection: 's2' });
    await click('恢复全局并删除');
    expect(ipc).toHaveBeenLastCalledWith('plugin_profile_change', {
      conversationId: '对话一', change: { op: 'remove', id: 'p', revision: 'r1', detach: true },
    });
    expect(model).not.toHaveBeenCalled();
  });

  it('切换对话后，上一对话的选用响应不能替新对话改模型', async () => {
    let finish!: (value: ProfileState) => void;
    write.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    await open(mobile);
    const apply = button('选用组合 日常');
    await act(async () => { apply.click(); apply.click(); });
    expect(write).toHaveBeenCalledTimes(1);
    await render(mobile, '对话二');
    await act(async () => finish({ ...profiles, activeId: 'p' }));
    expect(model).not.toHaveBeenCalled();
  });

  it('组合选用过程中插件被替换，明确提示模型未切换，保留本次选择结果', async () => {
    let finish!: (value: ProfileState) => void;
    write.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    await open(mobile);
    await click('选用组合 日常');
    profiles = { ...profiles, activeId: 'p' };
    await act(async () => {
      publishPluginList(plugins);
      finish(profiles);
    });
    expect(document.body.textContent).toContain('组合已切换，模型未更改');
    expect(document.body.textContent).toContain('当前组合');
    expect(model).not.toHaveBeenCalled();
  });

  it('组合写入和模型切换的错误分别展示，冲突不会自动重试', async () => {
    write.mockRejectedValueOnce({ kind: 'PluginConflict', message: '本机选择过期' });
    await open(mobile);
    await click('选用组合 日常');
    expect(document.body.textContent).toContain('请核对后重新选择');
    expect(write).toHaveBeenCalledTimes(1);
    expect(model).not.toHaveBeenCalled();
    write.mockResolvedValueOnce({ ...profiles, activeId: 'p' });
    model.mockRejectedValueOnce({ kind: 'Io', message: '模型写入失败' });
    await click('选用组合 日常');
    expect(document.body.textContent).toContain('组合已切换，模型切换失败');
    expect(document.body.textContent).toContain('模型写入失败');
    expect(document.body.textContent).not.toContain('[object Object]');
  });
});
