// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, afterAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import type { ChannelConfig, LlmRegistry, ModelEntry } from '@/lib/types';
import { createModel, emptyRegistry, pluginChannelUrl } from '@/lib/llmRegistry';
import { changePlugin, installPlugin, publishPluginList, setPluginModelKey } from '@/lib/localPlugins';
import { accountPlugin, modelPlugin, multiModelPlugin } from '@/lib/modelPlugin.test-fixture';
import { getLlmChannelHeaders, llmListModels } from '@/lib/tauri';
import ChannelEditModal from './ChannelEditModal';
import { useSettingsStore } from '@/stores/settingsStore';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@/lib/tauri', () => ({
  getLlmChannelHeaders: vi.fn(async () => ({})),
  llmListModels: vi.fn(async () => [{ id: 'local-chat' }, { id: 'local-fast' }]),
}));

let root: Root;
let host: HTMLDivElement;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.clearAllMocks();
  vi.mocked(invoke).mockReset();
  useSettingsStore.setState({ channelCredentialVersions: {}, channelRecovery: {} });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  document.body.querySelectorAll('[role="dialog"]').forEach((el) => el.remove());
  vi.unstubAllGlobals();
});

function button(label: string): HTMLButtonElement {
  return [...document.body.querySelectorAll('button')].find((el) => el.textContent === label) as HTMLButtonElement;
}

const nativeInputValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
function setInputValue(input: HTMLInputElement, value: string) {
  act(() => {
    nativeInputValue.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe('渠道 API Key 清除', () => {
  const channel: ChannelConfig = {
    id: 'c1',
    name: 'Kimi',
    baseUrl: 'https://api.kimi.com/v1',
    enabled: true,
  };
  const registry = (): LlmRegistry => ({ ...emptyRegistry(), channels: [channel] });

  it('删除前说明本机和同步设备的密钥清理，首次点击不提交', async () => {
    const onDelete = vi.fn();
    vi.mocked(getLlmChannelHeaders).mockResolvedValueOnce({});
    await act(async () => root.render(
      <ChannelEditModal open channel={channel} registry={registry()} channelHasKey
        onSave={vi.fn()} onDelete={onDelete} onClose={vi.fn()} />,
    ));
    await act(async () => button('删除渠道').click());
    expect(document.body.textContent).toContain('密钥和自定义请求头都会被删除');
    expect(document.body.textContent).toContain('即使没开机密同步');
    expect(onDelete).not.toHaveBeenCalled();
    await act(async () => button('确认删除渠道？').click());
    expect(onDelete).toHaveBeenCalledWith(channel, 0);
  });

  it('中断后只要求确认密钥时，不会顺带提交已读的请求头', async () => {
    const onSave = vi.fn();
    useSettingsStore.setState({ channelRecovery: { [channel.id]: { needConfirmKey: true } } });
    vi.mocked(getLlmChannelHeaders).mockResolvedValueOnce({ 'X-Example': 'fake-header' });
    await act(async () => root.render(
      <ChannelEditModal open channel={channel} registry={registry()} channelHasKey={false}
        onSave={onSave} onDelete={vi.fn()} onClose={vi.fn()} />,
    ));
    expect(document.body.textContent).toContain('已暂停使用和同步这些凭据。请先核对服务地址。');
    expect(document.body.textContent).not.toContain('请核对下方');
    await act(async () => button('保存渠道').click());
    expect(onSave).not.toHaveBeenCalled();
    await act(async () => button('清空密钥').click());
    await act(async () => button('撤销').click());
    await act(async () => button('保存渠道').click());
    expect(onSave).not.toHaveBeenCalled();
    setInputValue(document.querySelector<HTMLInputElement>('input[placeholder="请重新输入 API Key"]')!, 'fake-input');
    await act(async () => button('保存渠道').click());
    expect(onSave).toHaveBeenCalledWith(expect.objectContaining(channel), [], {
      channelId: channel.id, baseUrl: channel.baseUrl, apiKey: 'fake-input', credentialVersion: 0,
    });
  });

  it('中断后读取请求头尚未完成或结果异常时，不能把未读状态当成空对象确认', async () => {
    const onSave = vi.fn();
    useSettingsStore.setState({ channelRecovery: { [channel.id]: { needConfirmHeaders: true } } });
    let finish!: (headers: Record<string, string>) => void;
    vi.mocked(getLlmChannelHeaders)
      .mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }))
      .mockResolvedValueOnce({});
    await act(async () => root.render(
      <ChannelEditModal open channel={channel} registry={registry()} channelHasKey
        onSave={onSave} onDelete={vi.fn()} onClose={vi.fn()} />,
    ));
    await act(async () => button('保存渠道').click());
    expect(onSave).not.toHaveBeenCalled();
    await act(async () => finish(null as unknown as Record<string, string>));
    await act(async () => button('保存渠道').click());
    expect(onSave).not.toHaveBeenCalled();
    await act(async () => button('重试读取').click());
    expect(document.body.textContent).toContain('还没有自定义请求头');
    expect(onSave).not.toHaveBeenCalled();
    await act(async () => button('保存渠道').click());
    expect(onSave).toHaveBeenCalledWith(expect.objectContaining(channel), [], {
      channelId: channel.id, baseUrl: channel.baseUrl, headers: {}, credentialVersion: 0,
    });
  });

  it('点「清除」后保存渠道只交回清除意图，输入框本身可清空', async () => {
    const onSave = vi.fn();
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={channel}
        registry={registry()}
        channelHasKey
        onSave={onSave}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });

    const keyInput = document.querySelector<HTMLInputElement>('input[type="password"]')!;
    expect(document.body.textContent).not.toContain('请先核对当前地址');
    expect(keyInput.value).toBe('');
    expect(keyInput.placeholder).toContain('已保存密钥');

    await act(async () => button('清除').click());
    expect(onSave).not.toHaveBeenCalled();

    await act(async () => { button('保存渠道').click(); });
    expect(onSave).toHaveBeenCalledWith(expect.objectContaining(channel), [], {
      channelId: channel.id, baseUrl: channel.baseUrl, clearApiKey: true, credentialVersion: 0,
    });
    expect(onSave.mock.calls[0][0]).not.toHaveProperty('apiKey');
    expect(invoke).not.toHaveBeenCalled();
  });

  it('清除后取消编辑不删密钥', async () => {
    const onSave = vi.fn();
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={channel}
        registry={registry()}
        channelHasKey
        onSave={onSave}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });
    await act(async () => button('清除').click());
    await act(async () => button('取消').click());
    expect(onSave).not.toHaveBeenCalled();
    expect(invoke).not.toHaveBeenCalled();
  });

  it('再打开已保存的渠道可撤销之前暂存的清除操作，不覆盖待清空的请求头', async () => {
    const onSave = vi.fn();
    const edit = { channelId: channel.id, baseUrl: channel.baseUrl, headers: {}, credentialVersion: 3 };
    useSettingsStore.setState({ channelCredentialVersions: { [channel.id]: 7 } });
    await act(async () => root.render(
      <ChannelEditModal open channel={channel} registry={registry()} channelHasKey
        pending={{ ...edit, clearApiKey: true }} onSave={onSave} onDelete={vi.fn()} onClose={vi.fn()} />,
    ));
    expect(getLlmChannelHeaders).not.toHaveBeenCalled();
    await act(async () => button('撤销').click());
    await act(async () => button('保存渠道').click());
    expect(onSave).toHaveBeenCalledWith(expect.objectContaining(channel), [], edit);
  });

  it('新建未提交的渠道重新编辑时只从草稿还原凭据', async () => {
    const onSave = vi.fn();
    const pending = { channelId: channel.id, baseUrl: channel.baseUrl, apiKey: 'fake-draft' };
    await act(async () => root.render(
      <ChannelEditModal open channel={channel} registry={registry()} channelHasKey={false} persisted={false}
        pending={pending} onSave={onSave} onDelete={vi.fn()} onClose={vi.fn()} />,
    ));
    expect(getLlmChannelHeaders).not.toHaveBeenCalled();
    expect(document.querySelector<HTMLInputElement>('input[type="password"]')?.value).toBe('fake-draft');
    await act(async () => button('保存渠道').click());
    expect(onSave).toHaveBeenCalledWith(expect.objectContaining(channel), [], pending);
  });
});

describe('渠道模型草稿重名校验', () => {
  const channel: ChannelConfig = {
    id: 'c1',
    name: 'DeepSeek',
    baseUrl: 'https://api.deepseek.com/v1',
    enabled: true,
  };
  const modelName = 'deepseek-v4.1-flash';

  async function addModel() {
    await act(async () => button('+ 添加模型').click());
    const dialogs = document.body.querySelectorAll<HTMLElement>('[role="dialog"]');
    const dialog = dialogs[dialogs.length - 1];
    setInputValue(dialog.querySelector<HTMLInputElement>('input[type="text"]')!, modelName);
    await act(async () => button('保存').click());
  }

  it('删除草稿模型后可立即添加同名模型并保存', async () => {
    const original = createModel(channel.id, modelName);
    const registry: LlmRegistry = {
      ...emptyRegistry(),
      channels: [channel],
      models: [original],
    };
    const saved: ModelEntry[][] = [];
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={channel}
        registry={registry}
        channelHasKey={false}
        onSave={(_, models) => { saved.push(models); }}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });

    await act(async () => button('删除').click());
    await addModel();
    expect(document.body.textContent).not.toContain(`该渠道下模型「${modelName}」已存在`);
    await act(async () => button('保存渠道').click());
    expect(saved[0]).toHaveLength(1);
    expect(saved[0][0]).toMatchObject({ channelId: channel.id, modelName });
    expect(saved[0][0].id).not.toBe(original.id);
  });

  it('尚未保存渠道的同名模型草稿也不能重复添加', async () => {
    const registry: LlmRegistry = { ...emptyRegistry(), channels: [channel] };
    const saved: ModelEntry[][] = [];
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={channel}
        registry={registry}
        channelHasKey={false}
        onSave={(_, models) => { saved.push(models); }}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });

    await addModel();
    await addModel();
    expect(document.body.textContent).toContain(`该渠道下模型「${modelName}」已存在`);
    await act(async () => button('保存渠道').click());
    expect(saved[0]).toHaveLength(1);
  });
});

// `ui/Select` 展开后会把当前项滚进视野；jsdom 没有这个方法，补一个空实现。
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
    configurable: true,
    value: vi.fn(),
  });
});
afterAll(() => {
  delete (HTMLElement.prototype as Partial<HTMLElement>).scrollIntoView;
});

describe('桌面本机模型插件渠道', () => {
  const ipc = vi.mocked(invoke);
  const plugin = modelPlugin();
  const other = modelPlugin('other.model', '另一个插件');
  const channel: ChannelConfig = {
    id: 'local', name: '工作模型', apiProtocol: 'plugin', enabled: true,
    baseUrl: pluginChannelUrl(plugin.manifest.id),
  };
  const picker = () => document.querySelector<HTMLButtonElement>('button[aria-label="模型插件"]');
  const click = async (label: string) => act(async () => button(label).click());
  const input = (placeholder: string) =>
    document.querySelector<HTMLInputElement>(`input[placeholder^="${placeholder}"]`)!;
  const name = () => input('选择插件后自动填写');

  async function edit(initial?: ChannelConfig, models: ModelEntry[] = []) {
    const onSave = vi.fn<(channel: ChannelConfig, models: ModelEntry[]) => void>();
    const onClose = vi.fn();
    const onDelete = vi.fn();
    const registry = { ...emptyRegistry(), channels: initial ? [initial] : [], models };
    const render = (open: boolean) => act(async () => root.render(
      <ChannelEditModal
        open={open} channel={initial} registry={registry} channelHasKey={!!initial}
        onSave={onSave} onClose={onClose} onDelete={onDelete}
      />,
    ));
    await render(true);
    return { onSave, onClose, onDelete, render };
  }

  async function selectPlugin(label: string) {
    await act(async () => picker()!.click());
    const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')]
      .find((el) => el.textContent?.startsWith(label))!;
    await act(async () => { option.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); });
  }

  function noDirectCredentials() {
    expect(getLlmChannelHeaders).not.toHaveBeenCalled();
    expect(document.querySelector('input[type="password"]')).toBeNull();
    expect(document.body.textContent).not.toContain('自定义请求头');
    expect(document.body.textContent).not.toContain('marcel-plugin.invalid');
    expect(document.body.textContent).not.toContain('marcel-model-v26-');
  }

  it('读插件失败可重试，安装前不允许保存，安装后只列已授权且可用的模型插件', async () => {
    ipc.mockRejectedValueOnce({ kind: 'PluginError', message: '插件目录不可用' }).mockResolvedValue([]);
    const { onSave } = await edit();
    expect(ipc).not.toHaveBeenCalled();
    await click('本机插件');
    expect(document.querySelector('[role="alert"]')?.textContent).toContain('插件目录不可用');
    await click('重试');
    expect(document.body.textContent).toContain('还没有可用的模型插件');
    expect(button('获取模型列表').disabled).toBe(true);
    expect(button('保存渠道').disabled).toBe(true);
    expect(picker()).toBeNull();
    setInputValue(name(), '我的模型');
    await click('+ 添加模型');
    const forms = document.querySelectorAll<HTMLElement>('[role="dialog"]');
    setInputValue(forms[forms.length - 1].querySelector<HTMLInputElement>('input[type="text"]')!, 'manual-before-binding');
    await click('保存');
    ipc.mockResolvedValueOnce(plugin).mockResolvedValue([
      plugin,
      { ...modelPlugin('disabled'), enabled: false },
      { ...modelPlugin('regrant'), needsRegrant: true },
      { ...modelPlugin('revoked'), grants: [] },
      { ...modelPlugin('obsolete'), problem: '当前版本不兼容' },
      { ...other, manifest: { ...other.manifest, modelProvider: null } },
    ]);
    await act(async () => {
      await installPlugin('sample.zip', {
        manifest: plugin.manifest, digest: plugin.digest, current: null, downgrade: false,
      }, plugin.grants, 'install');
    });
    await act(async () => picker()!.click());
    const options = [...document.querySelectorAll<HTMLElement>('[role="option"]')];
    expect(options.map((o) => o.textContent)).toEqual(['本机示例local.demo']);
    await act(async () => { options[0].dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); });
    expect(name().value).toBe('我的模型');
    expect(document.querySelector('li')?.textContent).toContain('manual-before-binding');
    expect(button('保存渠道').disabled).toBe(false);
    expect(onSave).not.toHaveBeenCalled();
    noDirectCredentials();
  });

  it('列模型和保存时不借用直连输入的 Key、请求头和模型，各来源各自恢复草稿', async () => {
    ipc.mockResolvedValue([plugin, other]);
    const { onSave, onClose } = await edit();
    setInputValue(input('DeepSeek 官方'), '直接渠道');
    setInputValue(input('https://api.deepseek'), 'https://direct.example.com');
    setInputValue(input('输入 API Key'), 'test-direct-key');
    await click('添加');
    await click('+ 添加一条');
    setInputValue(input('头名'), 'x-channel');
    setInputValue(input('值'), 'test-direct-header');
    await click('本机插件');
    await selectPlugin(plugin.manifest.name);
    expect(document.querySelector('bdi')?.textContent).toBe(plugin.manifest.modelProvider?.endpoint);
    expect(document.body.textContent).toContain('系统提示');
    expect(document.body.textContent).toContain('请先设置插件密钥');
    expect(name().value).toBe('本机示例');
    await click('获取模型列表');
    expect(llmListModels).toHaveBeenCalledWith(expect.any(String), channel.baseUrl, null);
    await click('local-chat');
    await click('保存');
    // 列表弹窗在退场动画结束前仍在 DOM 中，只检查渠道本身的草稿行。
    const draftModels = () => [...document.querySelectorAll('li')].map((el) => el.textContent);
    await selectPlugin(other.manifest.name);
    expect(name().value).toBe('另一个插件');
    expect(draftModels()).toEqual([]);
    await selectPlugin(plugin.manifest.name);
    expect(draftModels()).toEqual([expect.stringContaining('local-chat')]);
    await click('直接连接');
    expect(input('输入 API Key').value).toBe('test-direct-key');
    expect(input('DeepSeek 官方').value).toBe('直接渠道');
    expect(draftModels()).toEqual([]);
    await click('编辑（1）');
    expect(input('值').value).toBe('test-direct-header');
    await click('本机插件');
    expect(name().value).toBe('本机示例');
    await click('保存渠道');
    const [[saved, models]] = onSave.mock.calls;
    expect(saved).toEqual({ ...channel, name: plugin.manifest.name, id: expect.any(String) });
    expect(models).toMatchObject([{ channelId: saved.id, modelName: 'local-chat' }]);
    expect(llmListModels).toHaveBeenCalledWith(saved.id, channel.baseUrl, null);
    expect(onClose).toHaveBeenCalledOnce();
    noDirectCredentials();
  });

  it('同一插件逐个选择已授权供应商，按所选地址列模型并分别恢复草稿', async () => {
    const current = multiModelPlugin();
    const routes = current.manifest.services!.routes;
    routes.find((r) => r.id === 'work')!.queryKeys = ['分组'];
    routes.find((r) => r.id === 'billing')!.queryKeys = ['未授权参数'];
    ipc.mockResolvedValue([current]);
    const { onSave } = await edit();
    setInputValue(input('输入 API Key'), 'fake-direct-only');
    await click('本机插件');
    await selectPlugin('多渠道 · 团队');
    expect(name().value).toBe('多渠道 · 团队');
    expect(document.body.textContent).toContain('local.multi · team');
    const endpoints = () => [...document.querySelectorAll('bdi[dir="ltr"]')].map((node) => node.textContent);
    expect(endpoints()).toEqual([
      'https://work.example.com/chat', 'https://models.example.com/catalog', 'https://free.example.com/chat',
    ]);
    expect(document.body.textContent).toContain('使用当前账号。Marcel 会向此地址发送该账号的凭据');
    expect(document.body.textContent).toContain('固定地址后追加查询参数');
    expect(document.body.textContent).toContain('"分组"');
    expect(document.body.textContent).toContain('参数值可能写入服务日志');
    expect(document.body.textContent).not.toContain('未授权参数');
    expect(document.body.textContent).not.toContain('付费');
    setInputValue(name(), '团队渠道');
    await click('获取模型列表');
    const baseUrl = 'https://marcel-plugin.invalid/marcel-model-v26-11-local.multi-team';
    expect(llmListModels).toHaveBeenCalledWith(expect.any(String), baseUrl, null, {
      revision: current.revision, requestId: expect.any(String),
    });
    await click('local-chat');
    await click('保存');
    await selectPlugin('多渠道 · 公共');
    expect(name().value).toBe('多渠道 · 公共');
    expect(endpoints()[0]).toBe('https://free.example.com/chat');
    expect(document.body.textContent).toContain('Marcel 不会附加密钥');
    expect(document.querySelectorAll('li')).toHaveLength(0);
    await selectPlugin('多渠道 · 团队');
    expect(name().value).toBe('团队渠道');
    expect(document.querySelector('li')?.textContent).toContain('local-chat');
    await click('保存渠道');
    expect(onSave).toHaveBeenCalledWith(
      { id: expect.any(String), name: '团队渠道', baseUrl, enabled: true, apiProtocol: 'plugin' },
      [expect.objectContaining({ modelName: 'local-chat' })],
    );
    expect(llmListModels).toHaveBeenCalledOnce();
    noDirectCredentials();
  });

  it('供应商撤销授权会中断模型列表，同一插件其余授权不能顶替原目标', async () => {
    const current = multiModelPlugin();
    ipc.mockResolvedValue([current]);
    const { onSave } = await edit();
    await click('本机插件');
    await selectPlugin('多渠道 · 团队');
    let finish!: (models: { id: string }[]) => void;
    vi.mocked(llmListModels).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await click('获取模型列表');
    ipc.mockResolvedValueOnce(true);
    await act(async () => publishPluginList([{
      ...current, revision: 'revoked', grants: current.grants.filter((id) => id !== 'network:work'),
    }]));
    await act(async () => finish([{ id: 'stale' }]));
    expect(ipc).toHaveBeenCalledWith('plugin_cancel', { requestId: expect.any(String) });
    expect(document.body.textContent).toContain('此模型供应商尚未获得联网授权');
    expect(document.body.textContent).not.toContain('stale');
    expect(button('获取模型列表').disabled).toBe(true);
    expect(button('保存渠道').disabled).toBe(true);
    expect(llmListModels).toHaveBeenCalledOnce();
    expect(onSave).not.toHaveBeenCalled();
    noDirectCredentials();
  });

  it('保存或清除插件密钥会刷新当前状态，停用后不接收迟到的模型列表', async () => {
    ipc.mockResolvedValue([plugin]);
    const { onSave } = await edit(channel);
    expect(document.querySelector('[aria-label="渠道来源"]')).toBeNull();
    expect(picker()).toBeNull();
    setInputValue(name(), '尚未提交');
    const keyed = { ...plugin, revision: 'two', hasModelKey: true };
    ipc.mockResolvedValueOnce(keyed).mockResolvedValue([keyed]);
    await act(async () => { await setPluginModelKey(plugin, 'test-only'); });
    expect(document.body.textContent).toContain('此设备已保存密钥');
    expect(name().value).toBe('尚未提交');
    const cleared = { ...plugin, revision: 'three' };
    ipc.mockResolvedValueOnce(cleared).mockResolvedValue([cleared]);
    await act(async () => { await setPluginModelKey(keyed, null); });
    expect(document.body.textContent).toContain('请先设置插件密钥');
    let resolveList!: (models: { id: string }[]) => void;
    vi.mocked(llmListModels).mockReturnValueOnce(new Promise((resolve) => { resolveList = resolve; }));
    await click('获取模型列表');
    expect(document.body.textContent).toContain('正在读取插件模型');
    const disabled = { ...cleared, enabled: false };
    ipc.mockResolvedValueOnce(disabled).mockResolvedValue([disabled]);
    await act(async () => { await changePlugin(cleared, 'disable', [], 'disable'); });
    await act(async () => resolveList([{ id: 'stale-after-disable' }]));
    expect(document.body.textContent).toContain('插件已停用');
    expect(document.body.textContent).not.toContain('stale-after-disable');
    expect(button('获取模型列表').disabled).toBe(true);
    expect(onSave).not.toHaveBeenCalled();
    noDirectCredentials();
  });

  it('设备暂时读不到插件密钥时允许列模型，不误报为未设置或已保存', async () => {
    ipc.mockResolvedValue([{ ...plugin, modelKeyUnavailable: true }]);
    await edit(channel);
    expect(document.body.textContent).toContain('暂时无法读取插件密钥');
    expect(document.body.textContent).not.toContain('发送消息前需设置插件密钥');
    expect(document.body.textContent).not.toContain('此设备已保存密钥');
    expect(button('获取模型列表').disabled).toBe(false);
    await act(async () => publishPluginList([{ ...plugin, hasModelKey: true }]));
    expect(document.body.textContent).toContain('此设备已保存密钥');
    expect(document.body.textContent).not.toContain('暂时无法读取插件密钥');
    expect(ipc).toHaveBeenCalledOnce();
    noDirectCredentials();
  });

  it('仅披露已允许的额外服务。目录拒绝凭据后更新账号提示，不自动重发请求', async () => {
    const current = accountPlugin();
    const expired = {
      ...current, services: {
        ...current.services!, accounts: current.services!.accounts.map((account) => ({ ...account, needsLogin: true })),
      },
    };
    ipc.mockResolvedValueOnce([current]).mockResolvedValueOnce([expired]);
    await edit(channel);
    expect(document.body.textContent).toContain('https://models.example.com/catalog');
    expect(document.body.textContent).not.toContain('https://usage.example.com/quota');
    expect(document.body.textContent).toContain('当前账号 个人');
    expect(document.body.textContent).not.toContain('Bearer');
    vi.mocked(llmListModels).mockRejectedValueOnce({ kind: 'Other', message: '目录无法验证当前账号' });
    await click('获取模型列表');
    expect(llmListModels).toHaveBeenCalledWith(channel.id, channel.baseUrl, null, {
      revision: current.revision, requestId: expect.any(String),
    });
    expect(llmListModels).toHaveBeenCalledOnce();
    expect(ipc.mock.calls).toEqual([['plugin_list'], ['plugin_list']]);
    expect(document.body.textContent).toContain('目录无法验证当前账号');
    expect(document.body.textContent).toContain('请在「插件设置」重新登录');
    await click('重试');
    expect(llmListModels).toHaveBeenCalledTimes(2);
    expect(document.body.textContent).toContain('local-chat');
    noDirectCredentials();
  });

  it.each([false, true])('换包或切换账号后不自动向新服务发起目录请求（原先可联网 %s）', async (services) => {
    const original = services ? accountPlugin() : modelPlugin();
    const changed = { ...accountPlugin(), revision: 'updated' };
    ipc.mockResolvedValue([original]);
    await edit(channel);
    let finish!: (models: { id: string }[]) => void;
    vi.mocked(llmListModels).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await click('获取模型列表');
    if (services) ipc.mockResolvedValueOnce(true);
    await act(async () => publishPluginList([changed]));
    await act(async () => finish([{ id: 'stale' }]));
    expect(document.body.textContent).toContain('请核对服务后重试');
    expect(document.body.textContent).not.toContain('stale');
    expect(llmListModels).toHaveBeenCalledOnce();
    expect(ipc.mock.calls.filter(([cmd]) => cmd === 'plugin_cancel')).toHaveLength(services ? 1 : 0);
    await click('重试');
    expect(llmListModels).toHaveBeenLastCalledWith(channel.id, channel.baseUrl, null, {
      revision: changed.revision, requestId: expect.any(String),
    });
    expect(document.body.textContent).toContain('local-chat');
    noDirectCredentials();
  });

  it.each([
    { ...channel, apiProtocol: 'responses' },
    { ...channel, baseUrl: 'https://direct.example.com' },
    { ...channel, baseUrl: ' ' + channel.baseUrl },
    { ...channel, baseUrl: 'https://marcel-plugin.invalid/marcel-model-v26-010-local.demo-team' },
  ])('同步来的插件标记与地址错配，不能读取凭据、列模型或保存成另一来源 ($baseUrl)', async (invalid) => {
    ipc.mockResolvedValue([plugin]);
    const { onSave } = await edit(invalid);
    expect(document.body.textContent).toContain('插件绑定无效');
    expect(button('获取模型列表').disabled).toBe(true);
    await click('保存渠道');
    expect(onSave).not.toHaveBeenCalled();
    expect(llmListModels).not.toHaveBeenCalled();
    noDirectCredentials();
  });

  it('同步来的插件未安装时保留模型，允许改名和删除，不允许改绑或进入普通凭据', async () => {
    ipc.mockResolvedValue([other]);
    const models = [createModel(channel.id, 'portable-model')];
    const { onSave, onDelete } = await edit(channel, models);
    expect(document.body.textContent).toContain('本机未安装该插件');
    expect(document.body.textContent).toContain('portable-model');
    expect(button('获取模型列表').disabled).toBe(true);
    expect(picker()).toBeNull();
    setInputValue(name(), '已改名');
    await click('保存渠道');
    expect(onSave).toHaveBeenCalledWith({ ...channel, name: '已改名' }, models);
    await click('删除渠道');
    expect(onDelete).not.toHaveBeenCalled();
    await click('确认删除渠道？');
    expect(onDelete).toHaveBeenCalledWith(channel, 0);
    noDirectCredentials();
  });

  it('取消后重新新建不恢复先前的任何来源、凭据或模型', async () => {
    ipc.mockResolvedValue([plugin]);
    const { onSave, onClose, render } = await edit();
    setInputValue(input('输入 API Key'), 'uncommitted');
    await click('本机插件');
    await selectPlugin(plugin.manifest.name);
    await click('取消');
    expect(onClose).toHaveBeenCalledOnce();
    expect(onSave).not.toHaveBeenCalled();
    noDirectCredentials();
    await render(false);
    await render(true);
    expect(input('输入 API Key').value).toBe('');
    await click('本机插件');
    expect(name().value).toBe('');
    expect(button('保存渠道').disabled).toBe(true);
  });

  it('普通渠道不能切为插件或拿保留地址列模型，恢复合法地址后仍能更新 API Key 和请求头', async () => {
    const direct = { ...channel, apiProtocol: 'responses', baseUrl: 'https://direct.example.com' };
    vi.mocked(getLlmChannelHeaders).mockResolvedValueOnce({ 'x-demo': 'previous' });
    const { onSave } = await edit(direct);
    expect(document.querySelector('[aria-label="渠道来源"]')).toBeNull();
    expect(getLlmChannelHeaders).toHaveBeenCalledWith(direct.id);
    setInputValue(input('已保存密钥'), 'direct-test');
    await click('编辑（1）');
    setInputValue(input('值'), 'changed');
    setInputValue(input('https://api.deepseek'), channel.baseUrl);
    expect(button('获取模型列表').disabled).toBe(true);
    await click('保存渠道');
    expect(onSave).not.toHaveBeenCalled();
    setInputValue(input('https://api.deepseek'), direct.baseUrl);
    await click('保存渠道');
    expect(onSave).toHaveBeenCalledWith(expect.objectContaining(direct), [], {
      channelId: direct.id, baseUrl: direct.baseUrl, apiKey: 'direct-test', headers: { 'x-demo': 'changed' },
      credentialVersion: 0,
    });
    expect(onSave.mock.calls[0][0]).not.toHaveProperty('apiKey');
    expect(ipc).not.toHaveBeenCalled();
  });

  it('普通渠道读取请求头延迟时，保存其他设置不会误清空请求头', async () => {
    vi.mocked(getLlmChannelHeaders).mockReturnValueOnce(new Promise(() => {}));
    const direct = { ...channel, apiProtocol: 'responses', baseUrl: 'https://direct.example.com' };
    const { onSave } = await edit(direct);
    expect(document.body.textContent).toContain('正在读取自定义请求头');
    expect(button('添加')).toBeUndefined();
    await click('保存渠道');
    expect(onSave).toHaveBeenCalledOnce();
    expect(onSave).toHaveBeenCalledWith(expect.objectContaining(direct), [], {
      channelId: direct.id, baseUrl: direct.baseUrl, credentialVersion: 0,
    });
  });

  it('读头失败时禁止盲改，重试后可明确删除最后一条，且仍按打开时的版本提交', async () => {
    const direct = { ...channel, apiProtocol: 'responses', baseUrl: 'https://direct.example.com' };
    useSettingsStore.setState({ channelCredentialVersions: { [direct.id]: 2 } });
    vi.mocked(getLlmChannelHeaders)
      .mockRejectedValueOnce({ kind: 'Io', message: 'fake-sensitive-detail' })
      .mockResolvedValueOnce({ 'X-Example': 'fake-header' });
    const { onSave } = await edit(direct);
    expect(document.body.textContent).toContain('自定义请求头读取失败');
    expect(document.body.textContent).not.toContain('fake-sensitive-detail');
    expect(button('添加')).toBeUndefined();
    setInputValue(input('已保存密钥'), 'fake-input');
    act(() => useSettingsStore.setState({ channelCredentialVersions: { [direct.id]: 3 } }));
    await click('重试读取');
    await click('编辑（1）');
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="删除这条请求头"]')!.click());
    await click('保存渠道');
    expect(onSave).toHaveBeenCalledWith(expect.objectContaining(direct), [], {
      channelId: direct.id, baseUrl: direct.baseUrl, credentialVersion: 2, apiKey: 'fake-input', headers: {},
    });
  });
});

describe('渠道接口协议', () => {
  // 老渠道：没有 apiProtocol 字段
  const channel: ChannelConfig = {
    id: 'c1',
    name: 'OpenAI',
    baseUrl: 'https://api.openai.com/v1/',
    enabled: true,
  };
  const registry = (): LlmRegistry => ({ ...emptyRegistry(), channels: [channel] });

  async function openEditor(saved: ChannelConfig[], savedModels: ModelEntry[][] = [], initial = channel) {
    await act(async () => root.render(
      <ChannelEditModal
        open
        onClose={() => {}}
        channel={initial}
        registry={{ ...registry(), channels: [initial] }}
        channelHasKey={false}
        onSave={(ch, models) => {
          saved.push(ch);
          savedModels.push(models);
        }}
        onDelete={() => {}}
      />,
    ));
    await act(async () => { await Promise.resolve(); });
  }

  const protocolTrigger = () =>
    document.body.querySelector<HTMLButtonElement>('button[aria-label="接口协议"]')!;

  it('老渠道显示默认的 Chat Completions，并让人看到请求会发到哪；保存时写上默认值', async () => {
    const saved: ChannelConfig[] = [];
    await openEditor(saved);
    expect(protocolTrigger().textContent).toContain('Chat Completions');
    expect(document.querySelector('[aria-label="连接预热"]')).toBeNull();
    expect(document.body.textContent).toContain('https://api.openai.com/v1/chat/completions');
    await act(async () => { button('保存渠道').click(); });
    expect(saved[0].apiProtocol).toBe('chat-completions');
  });

  it('Responses 高级设置默认关闭，重新打开渠道后可以单独关闭预热', async () => {
    const saved: ChannelConfig[] = [];
    await openEditor(saved, [], { ...channel, apiProtocol: 'responses' });
    const advanced = document.body.querySelector('details:has([aria-label="Lite 工具增量声明"])')!;
    await act(async () => { advanced.querySelector('summary')!.click(); });
    for (const label of ['Lite 工具增量声明', '连接预热']) {
      const toggle = advanced.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!;
      expect(toggle.getAttribute('aria-checked')).toBe('false');
      await act(async () => { toggle.click(); });
    }
    await act(async () => { button('保存渠道').click(); });
    expect(saved[0].responsesWs).toEqual({ liteTools: true, prewarm: true });

    await openEditor(saved, [], saved[0]);
    const prewarm = document.querySelector<HTMLButtonElement>('[aria-label="连接预热"]')!;
    expect(prewarm.getAttribute('aria-checked')).toBe('true');
    await act(async () => { prewarm.click(); });
    for (const index of [0, 1]) {
      await act(async () => { protocolTrigger().click(); });
      const option = document.querySelectorAll<HTMLElement>('[role="option"]')[index];
      await act(async () => { option.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); });
      expect(Boolean(document.querySelector('[aria-label="连接预热"]'))).toBe(index === 1);
    }
    await act(async () => { button('保存渠道').click(); });
    expect(saved[1].responsesWs).toEqual({ liteTools: true, prewarm: false });
  });

  it('切到 Responses 后，用渠道草稿协议为新增的 GPT-6 自动填表', async () => {
    const saved: ChannelConfig[] = [];
    const savedModels: ModelEntry[][] = [];
    await openEditor(saved, savedModels);
    await act(async () => { protocolTrigger().click(); });
    const options = [...document.body.querySelectorAll<HTMLElement>('[role="option"]')];
    expect(options.map((el) => el.getAttribute('aria-selected'))).toEqual(['true', 'false']);
    // `ui/Select` 的选项在 pointerdown 时选中（和 `QuickCommandPanel` 的测试同一个手法）
    await act(async () => { options[1].dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); });
    expect(protocolTrigger().textContent).toContain('Responses');
    expect(document.body.textContent).toContain('https://api.openai.com/v1/responses');

    await act(async () => button('+ 添加模型').click());
    const dialogs = document.body.querySelectorAll<HTMLElement>('[role="dialog"]');
    const modelForm = dialogs[dialogs.length - 1];
    setInputValue(modelForm.querySelector<HTMLInputElement>('input[type="text"]')!, 'gpt-6.2-sol');
    await act(async () => button('保存').click());
    await act(async () => { button('保存渠道').click(); });
    expect(saved[0].apiProtocol).toBe('responses');
    expect(savedModels[0][0]).toMatchObject({
      modelName: 'gpt-6.2-sol',
      contextWindow: 1_050_000,
      vision: true,
      reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max'],
    });
  });
});
