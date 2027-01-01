// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import type { AppSettings } from '@/lib/types';
import { createModel, emptyRegistry, modelOptionsByChannel, pluginChannelUrl } from '@/lib/llmRegistry';
import { getLlmChannelHeaders, llmListModels } from '@/lib/tauri';
import { changePlugin, publishPluginList, setPluginModelKey } from '@/lib/localPlugins';
import { accountPlugin, modelPlugin, multiModelPlugin } from '@/lib/modelPlugin.test-fixture';
import { SettingsActionsProvider } from '@/hooks/SettingsActionsContext';
import { MobileModelSection } from './MobileModelSection';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@/lib/tauri', () => ({
  llmListModels: vi.fn(async () => [{ id: 'kimi-k3' }, { id: 'openai/gpt-6-luna:latest' }]),
  getLlmChannelHeaders: vi.fn(async () => ({})),
}));

let root: Root;
let host: HTMLDivElement;
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(invoke).mockReset();
  vi.useFakeTimers();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  document.body.querySelectorAll('[role="dialog"]').forEach((el) => el.remove());
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function renderSection(registry = emptyRegistry(), submit?: ReturnType<typeof vi.fn>) {
  const updates: Partial<AppSettings>[] = [];
  await act(async () => root.render(
    <SettingsActionsProvider value={{
      settings: { llmRegistry: registry } as AppSettings,
      update: (patch, edits) => {
        updates.push(patch);
        return submit?.(patch, edits);
      },
      setPreview: () => {}, saving: false, saveError: null, validationErrors: [],
      registerValidator: () => () => {}, clearValidationErrors: () => {},
    }}>
      <MobileModelSection />
    </SettingsActionsProvider>,
  ));
  return updates;
}

describe('Android 本机插件渠道', () => {
  const plugin = modelPlugin();
  const ipc = vi.mocked(invoke);
  const channel = {
    id: 'from-desktop', name: '桌面同步渠道', enabled: true,
    apiProtocol: 'plugin', baseUrl: pluginChannelUrl(plugin.manifest.id),
  };
  const model = createModel(channel.id, 'synced-model');
  const synced = () => ({
    ...emptyRegistry(), channels: [channel], models: [model], lastUsedModelId: model.id,
  });
  const button = (label: string) => [...document.querySelectorAll('button')].find((el) => el.textContent === label)!;
  const channelRow = () => [...document.querySelectorAll('button')].find((el) => el.textContent?.includes(channel.name))!;
  const picker = () => document.querySelector<HTMLButtonElement>('button[aria-label^="模型插件"]');
  const click = async (target: string | HTMLButtonElement) => {
    await act(async () => (typeof target === 'string' ? button(target) : target).click());
    await act(async () => { vi.advanceTimersByTime(450); });
  };
  const closeTop = () => {
    const buttons = [...document.querySelectorAll('button')].filter((el) => el.textContent === '关闭');
    return click(buttons[buttons.length - 1]);
  };
  function noDirectCredentials() {
    expect(getLlmChannelHeaders).not.toHaveBeenCalled();
    expect(document.querySelector('input[type="password"]')).toBeNull();
    expect(document.body.textContent).not.toContain('自定义请求头');
    expect(document.body.textContent).not.toContain('marcel-plugin.invalid');
    expect(document.body.textContent).not.toContain('marcel-model-v26-');
  }

  it('路由候选保留本机选择和原编号，缺插件或渠道禁用时只能撤销，恢复授权后可勾选', async () => {
    ipc.mockResolvedValue([]);
    const registry = synced();
    const disabled = { id: 'disabled', name: '停用渠道', enabled: false, baseUrl: 'https://off.invalid' };
    registry.channels.push({ ...disabled, apiProtocol: 'chat-completions' });
    const other = createModel(channel.id, 'next');
    const off = createModel(disabled.id, 'disabled');
    registry.models.push(other, off);
    registry.routingModelIds = [off.id, model.id];
    const updates = await renderSection(registry);
    const expand = host.querySelector<HTMLButtonElement>('[aria-label="选择插件路由候选"]')!;
    expect(host.textContent).toContain('仅此设备，其他设备需单独选择');
    expect(expand.textContent).toContain('本机有 2 个需处理');
    await click(expand);
    const choices = host.querySelectorAll<HTMLInputElement>('[aria-label="插件路由候选"] input');
    expect(choices[0].closest('label')!.textContent).toContain('本机未安装该插件');
    expect(choices[0].closest('label')!.textContent).toContain('候选 2');
    expect(choices[2].closest('label')!.textContent).toContain('渠道已禁用');
    expect([...choices].map((input) => input.disabled)).toEqual([false, true, false]);
    expect(updates).toEqual([]);
    await act(async () => choices[0].click());
    expect(updates[0]).toEqual({ llmRegistry: { ...registry, routingModelIds: [off.id] } });
    const following = await renderSection(updates[0].llmRegistry);
    expect(choices[0].disabled).toBe(true);
    expect(choices[0].checked).toBe(false);
    await act(async () => publishPluginList([plugin]));
    expect(choices[1].disabled).toBe(true);
    await act(async () => publishPluginList([{ ...plugin, hasModelKey: true }]));
    expect(choices[1].disabled).toBe(false);
    await act(async () => choices[1].click());
    expect(following[0]).toEqual({ llmRegistry: { ...registry, routingModelIds: [off.id, other.id] } });
    expect(llmListModels).not.toHaveBeenCalled();
    noDirectCredentials();
  });

  it('手机路由候选等待保存，失败可重试，沿用原模型和凭据', async () => {
    ipc.mockResolvedValue([{ ...plugin, hasModelKey: true }]);
    let reject!: (error: unknown) => void;
    const submit = vi.fn().mockImplementationOnce(() => new Promise<void>((_, fail) => { reject = fail; }));
    const registry = synced();
    await renderSection(registry, submit);
    await click(host.querySelector<HTMLButtonElement>('[aria-label="选择插件路由候选"]')!);
    const choice = host.querySelector<HTMLInputElement>('[aria-label="插件路由候选"] input')!;
    await act(async () => choice.click());
    expect(choice.disabled).toBe(true);
    await act(async () => reject({ kind: 'Io', message: '模拟写入失败' }));
    expect(choice.disabled).toBe(false);
    expect(choice.checked).toBe(false);
    expect(host.textContent).toContain('模拟写入失败');
    await act(async () => choice.click());
    expect(submit).toHaveBeenCalledTimes(2);
    expect(submit).toHaveBeenLastCalledWith({ llmRegistry: { ...registry, routingModelIds: [model.id] } }, []);
    expect(host.textContent).not.toContain('模拟写入失败');
    expect(llmListModels).not.toHaveBeenCalled();
    noDirectCredentials();
  });

  it('从已安装的授权插件列出模型，无密钥也可与同名普通模型并列保存', async () => {
    ipc.mockResolvedValue([plugin, { ...modelPlugin('disabled', '已停用'), enabled: false }]);
    const registry = emptyRegistry();
    registry.channels.push({ id: 'direct', name: '直连', enabled: true, baseUrl: 'https://direct.example.com' });
    registry.models.push(createModel('direct', 'kimi-k3'));
    registry.lastUsedModelId = registry.models[0].id;
    const updates = await renderSection(registry);
    await click('+ 添加渠道');
    await click('本机插件');
    expect(button('保存渠道').disabled).toBe(true);
    await click(picker()!);
    const options = [...document.querySelectorAll<HTMLButtonElement>('[role="radiogroup"][aria-label="模型插件"] [role="radio"]')];
    expect(options.map((el) => el.textContent)).toEqual(['本机示例local.demo']);
    await click(options[0]);
    expect(document.body.textContent).toContain('请先设置插件密钥');
    expect(document.querySelector('bdi')?.textContent).toBe(plugin.manifest.modelProvider?.endpoint);
    expect(document.body.textContent).toContain('系统提示');
    await click('获取列表');
    await click('kimi-k3');
    await click('保存');
    expect(updates).toEqual([]);
    await click('保存渠道');
    const saved = updates[updates.length - 1].llmRegistry!;
    const added = saved.channels[1];
    expect(added).toEqual({ ...channel, id: expect.any(String), name: plugin.manifest.name });
    expect(llmListModels).toHaveBeenCalledWith(added.id, channel.baseUrl, null);
    expect(saved.models[1]).toMatchObject({ channelId: added.id, modelName: 'kimi-k3' });
    expect(modelOptionsByChannel(saved).map((g) => g.label)).toEqual(['直连', plugin.manifest.name]);
    expect(saved.lastUsedModelId).toBe(registry.lastUsedModelId);
    noDirectCredentials();
  });

  it('没有默认渠道也能从手机选择额外供应商，只展示已获授权的模型入口', async () => {
    const current = multiModelPlugin();
    current.manifest.modelProvider = null;
    current.services!.accounts[0].needsLogin = true;
    ipc.mockResolvedValue([current]);
    const updates = await renderSection();
    await click('+ 添加渠道');
    await click('本机插件');
    await click(picker()!);
    const options = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="模型插件"] [role="radio"]')];
    expect(options.map((item) => item.textContent)).toEqual([
      '多渠道 · 团队local.multi · team', '多渠道 · 公共local.multi · public',
    ]);
    await click(options[1]);
    expect(document.querySelector('bdi')?.textContent).toBe('https://free.example.com/chat');
    expect(document.body.textContent).toContain('Marcel 不会附加密钥');
    expect(document.body.textContent).not.toContain('重新登录');
    expect(document.body.textContent).not.toContain('https://paid.example.com/chat');
    await click('获取列表');
    await click('kimi-k3');
    await click('保存');
    await click('保存渠道');
    const saved = updates[updates.length - 1].llmRegistry!;
    const baseUrl = 'https://marcel-plugin.invalid/marcel-model-v26-11-local.multi-public';
    expect(saved.channels).toEqual([{ ...channel, id: expect.any(String), name: '多渠道 · 公共', baseUrl }]);
    expect(saved.models[0]).toMatchObject({ channelId: saved.channels[0].id, modelName: 'kimi-k3' });
    expect(llmListModels).toHaveBeenCalledWith(saved.channels[0].id, baseUrl, null, {
      revision: current.revision, requestId: expect.any(String),
    });
    noDirectCredentials();
  });

  it('电脑同步来的供应商与手机授权不一致时保留原模型，恢复授权后才允许列模型', async () => {
    const current = multiModelPlugin();
    const imported = { ...channel, baseUrl: 'https://marcel-plugin.invalid/marcel-model-v26-11-local.multi-paid' };
    ipc.mockResolvedValue([current]);
    const updates = await renderSection({ ...synced(), channels: [imported] });
    expect(channelRow().textContent).toContain('多渠道 · 付费');
    expect(channelRow().textContent).toContain('尚未获得联网授权');
    await click(channelRow());
    expect(button('获取列表').disabled).toBe(true);
    expect(picker()).toBeNull();
    expect(document.body.textContent).toContain('local.multi · paid');
    expect(document.body.textContent).toContain('synced-model');
    expect(document.body.textContent).not.toContain(current.manifest.modelProvider!.endpoint);
    await act(async () => publishPluginList([{
      ...current, revision: 'authorized', grants: [...current.grants, 'network:billing'],
    }]));
    expect(channelRow().textContent).toContain('插件已就绪');
    expect(button('获取列表').disabled).toBe(false);
    expect(document.querySelector('bdi')?.textContent).toBe('https://paid.example.com/chat');
    expect(llmListModels).not.toHaveBeenCalled();
    await click('保存渠道');
    expect(updates[updates.length - 1].llmRegistry).toMatchObject({
      channels: [imported], models: [model], lastUsedModelId: model.id,
    });
    noDirectCredentials();
  });

  it('删除普通渠道前提示跨设备清理密钥和请求头，第一次点击不提交', async () => {
    ipc.mockResolvedValue([]);
    vi.mocked(getLlmChannelHeaders).mockResolvedValueOnce({});
    const registry = emptyRegistry();
    registry.channels.push({ id: 'direct', name: channel.name, enabled: true, baseUrl: 'https://direct.invalid' });
    const submit = vi.fn();
    await renderSection(registry, submit);
    await click(channelRow());
    await click('删除渠道');
    expect(document.body.textContent).toContain('密钥和自定义请求头都会被删除');
    expect(document.body.textContent).toContain('即使没开机密同步');
    expect(submit).not.toHaveBeenCalled();
  });

  it('仅在二次确认后删除插件渠道和对应路由候选，不操作普通渠道密钥', async () => {
    ipc.mockResolvedValue([]);
    const submit = vi.fn();
    await renderSection({ ...synced(), routingModelIds: [model.id] }, submit);
    await click(channelRow());
    await click('删除渠道');
    expect(submit).not.toHaveBeenCalled();
    await click('确认删除渠道？');
    expect(submit).toHaveBeenCalledWith(
      { llmRegistry: expect.objectContaining({ channels: [], models: [], routingModelIds: [] }) },
      [{ channelId: channel.id, removed: true, credentialVersion: 0 }],
    );
    noDirectCredentials();
  });

  it('未安装时渠道列表明确告知原因，允许保留配置，取消编辑和停用渠道都不会跨端借用凭据', async () => {
    ipc.mockResolvedValue([]);
    const updates = await renderSection({ ...synced(), routingModelIds: [model.id] });
    expect(channelRow().textContent).toContain('本机未安装该插件');
    await click(channelRow());
    expect(document.body.textContent).toContain('synced-model');
    expect(button('获取列表').disabled).toBe(true);
    expect(picker()).toBeNull();
    expect(document.querySelector('[aria-label="渠道来源"]')).toBeNull();
    const enabled = () => document.querySelector<HTMLButtonElement>('button[aria-label="启用渠道"]')!;
    await click(enabled());
    await click('关闭');
    expect(updates).toEqual([]);
    await click(channelRow());
    expect(enabled().getAttribute('aria-checked')).toBe('true');
    await click(enabled());
    await click('保存渠道');
    expect(updates[updates.length - 1]?.llmRegistry).toMatchObject({
      channels: [{ ...channel, enabled: false }], models: [model], lastUsedModelId: model.id,
      routingModelIds: [model.id],
    });
    expect(llmListModels).not.toHaveBeenCalled();
    noDirectCredentials();
  });

  it('模型请求出错时可以重试，关掉列表后返回的结果不会自动进入草稿', async () => {
    ipc.mockResolvedValue([plugin]);
    const updates = await renderSection(synced());
    let finish!: (models: { id: string }[]) => void;
    vi.mocked(llmListModels)
      .mockRejectedValueOnce({ kind: 'PluginError', message: '暂时无法读取模型' })
      .mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await click(channelRow());
    await click('获取列表');
    expect(document.body.textContent).toContain('暂时无法读取模型');
    await click('重试');
    expect(llmListModels).toHaveBeenCalledTimes(2);
    await closeTop();
    await act(async () => finish([{ id: 'late-model' }]));
    expect(document.body.textContent).not.toContain('late-model');
    await click('保存渠道');
    expect(updates[updates.length - 1]?.llmRegistry?.models).toEqual([model]);
    noDirectCredentials();
  });

  it('关闭并重开弹层只排队一次，列表返回后再次获取会刷新，密钥更新时不复用旧修订', async () => {
    ipc.mockResolvedValue([plugin]);
    const updates = await renderSection(synced());
    let finish!: (models: { id: string }[]) => void;
    vi.mocked(llmListModels).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await click(channelRow());
    await click('获取列表');
    expect(document.body.textContent).toContain('正在读取插件模型');
    await closeTop();
    await closeTop();
    await click(channelRow());
    await click('获取列表');
    expect(llmListModels).toHaveBeenCalledOnce();
    await act(async () => finish([{ id: 'shared-result' }]));
    expect(document.body.textContent).toContain('shared-result');
    await closeTop();
    vi.mocked(llmListModels).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await click('获取列表');
    expect(llmListModels).toHaveBeenCalledTimes(2);
    const keyed = { ...plugin, revision: 'two', hasModelKey: true };
    ipc.mockResolvedValueOnce(keyed).mockResolvedValue([keyed]);
    await act(async () => { await setPluginModelKey(plugin, 'test-value'); });
    expect(llmListModels).toHaveBeenCalledTimes(3);
    expect(channelRow().textContent).toContain('插件已就绪');
    await act(async () => finish([{ id: 'old-revision' }]));
    expect(document.body.textContent).not.toContain('old-revision');
    expect(document.body.textContent).toContain('kimi-k3');
    const disabled = { ...keyed, enabled: false };
    ipc.mockResolvedValueOnce(disabled).mockResolvedValue([disabled]);
    await act(async () => { await changePlugin(keyed, 'disable', [], 'disable'); });
    expect(channelRow().textContent).toContain('插件已停用');
    expect(document.body.textContent).not.toContain('kimi-k3');
    expect(updates).toEqual([]);
    noDirectCredentials();
  });

  it('关闭会联网的插件目录时撤销请求，重新打开不会复用旧任务', async () => {
    const current = accountPlugin();
    ipc.mockResolvedValue([current]);
    await renderSection(synced());
    await click(channelRow());
    expect(document.body.textContent).toContain('https://models.example.com/catalog');
    expect(document.body.textContent).not.toContain('https://usage.example.com/quota');
    let finish!: (models: { id: string }[]) => void;
    vi.mocked(llmListModels).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await click('获取列表');
    const args = vi.mocked(llmListModels).mock.calls[0][3]!;
    expect(args).toEqual({ revision: current.revision, requestId: expect.any(String) });
    ipc.mockResolvedValueOnce(true);
    await closeTop();
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: args.requestId });
    await click('获取列表');
    expect(vi.mocked(llmListModels).mock.calls[1][3]?.requestId).not.toBe(args.requestId);
    await act(async () => finish([{ id: 'old-account' }]));
    expect(document.body.textContent).toContain('kimi-k3');
    expect(document.body.textContent).not.toContain('old-account');
    noDirectCredentials();
  });
});

describe('Android 新增模型自动填充', () => {
  it.each([
    { apiProtocol: 'chat-completions', modelName: 'kimi-k3', contextWindow: 1_048_576, reasoningEfforts: ['low', 'high', 'max'] },
    { apiProtocol: 'responses', modelName: 'openai/gpt-6-luna:latest', contextWindow: 1_050_000, reasoningEfforts: ['none', 'low', 'medium', 'high', 'xhigh', 'max'] },
  ] as const)('$apiProtocol 从模型列表预选时立即填表', async ({ apiProtocol, modelName, contextWindow, reasoningEfforts }) => {
    const registry = emptyRegistry();
    registry.channels.push({ id: 'channel', name: '测试渠道', baseUrl: 'https://example.com/v1', enabled: true, apiProtocol });
    const updates = await renderSection(registry);
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent?.includes('测试渠道'))!.click());
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent === '获取列表')!.click());
    await act(async () => { await Promise.resolve(); });
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent === modelName)!.click());
    await act(async () => { vi.advanceTimersByTime(450); });
    const dialog = [...document.body.querySelectorAll('[role="dialog"]')].find((el) => el.textContent?.includes('API 模型名'))!;
    const context = dialog.querySelector<HTMLInputElement>('input[inputmode="numeric"]');
    expect(context?.value).toBe(String(contextWindow));
    await act(async () => [...dialog.querySelectorAll('button')].find((el) => el.textContent === '保存')!.click());
    // 模型先进入渠道草稿，保存渠道时才进入既有设置更新链路。
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent === '保存渠道')!.click());
    const model = updates[updates.length - 1]?.llmRegistry?.models[0];
    expect(model).toMatchObject({ modelName, contextWindow, vision: true, reasoningEfforts });
  });
});

describe('渠道接口协议', () => {
  it('手机端可把渠道切到 Responses，保存后写进设置；默认协议在渠道列表里不打标', async () => {
    const registry = emptyRegistry();
    registry.channels.push({ id: 'channel', name: 'OpenAI', baseUrl: 'https://api.openai.com/v1', enabled: true });
    const updates = await renderSection(registry);
    // 渠道列表：默认的 Chat Completions 不打标，界面上不出现「Responses」字样
    expect(document.body.textContent).not.toContain('Responses');

    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent?.includes('OpenAI'))!.click());
    await act(async () => { vi.advanceTimersByTime(450); });

    const trigger = () =>
      document.body.querySelector<HTMLButtonElement>('button[aria-haspopup="dialog"][aria-label^="接口协议"]')!;
    expect(trigger().textContent).toContain('Chat Completions');
    expect(document.body.textContent).toContain('https://api.openai.com/v1/chat/completions');

    await act(async () => { trigger().click(); });
    await act(async () => { vi.advanceTimersByTime(450); });
    const radios = [...document.body.querySelectorAll<HTMLButtonElement>('[role="radio"]')];
    expect(radios).toHaveLength(2);
    const responses = radios.find((el) => el.textContent?.startsWith('Responses'))!;
    await act(async () => { responses.click(); });
    expect(trigger().textContent).toContain('Responses');
    expect(document.body.textContent).toContain('https://api.openai.com/v1/responses');
    const advanced = document.body.querySelector('details:has([aria-label="Lite 工具增量声明"])')!;
    await act(async () => { advanced.querySelector('summary')!.click(); });
    for (const label of ['Lite 工具增量声明', '连接预热']) {
      const toggle = advanced.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!;
      expect(toggle.getAttribute('aria-checked')).toBe('false');
      await act(async () => { toggle.click(); });
    }

    await act(async () => { vi.advanceTimersByTime(450); });
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent === '保存渠道')!.click());
    const savedChannel = updates[updates.length - 1]?.llmRegistry?.channels[0];
    expect(savedChannel).toMatchObject({ id: 'channel', apiProtocol: 'responses' });
    expect(savedChannel?.responsesWs).toEqual({ liteTools: true, prewarm: true });
  });
});
