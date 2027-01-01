// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import * as tauri from '@/lib/tauri';
import { useSettingsStore } from '@/stores/settingsStore';
import type { AppSettings, ChannelKeyStatus } from '@/lib/types';
import type { ChannelEdit } from '@/lib/channelCredentials';
import Settings from './Settings';

vi.mock('@/lib/tauri', () => ({
  getSettings: vi.fn(),
  saveSettings: vi.fn(),
  getLlmChannelHeaders: vi.fn(async () => ({})),
}));

const probe = vi.hoisted(() => ({
  actions: null as null | {
    settings: AppSettings;
    update: (patch: Partial<AppSettings>, edits?: ChannelEdit[]) => void;
    channelEdits?: readonly ChannelEdit[];
    saveError: string | null;
  },
  dirty: false,
  showModelSection: false,
  save: () => {},
  reset: () => {},
}));

// 设置页的两块子界面各换成最小替身：一个把草稿的 settings / update 暴露出来，
// 一个暴露「保存」按钮与 dirty 标记。要测的是 Settings.tsx 本身的草稿 ↔ store 对齐逻辑。
vi.mock('./SettingsContent', async () => {
  const { useSettingsActions } = await import('@/hooks/SettingsActionsContext');
  const { ModelServiceSection } = await import('./ModelServiceSection');
  return {
    SettingsContent: () => {
      probe.actions = useSettingsActions();
      return probe.showModelSection ? <ModelServiceSection /> : null;
    },
  };
});
vi.mock('./SettingsSidebar', () => ({
  SettingsSidebar: (props: { dirty: boolean; onSave: () => void; onReset: () => void }) => {
    probe.dirty = props.dirty;
    probe.save = props.onSave;
    probe.reset = props.onReset;
    return null;
  },
}));

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
// jsdom 没有 ResizeObserver（设置页用它量外框宽度做响应式布局）
(globalThis as Record<string, unknown>).ResizeObserver = class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

const saveSettings = vi.mocked(tauri.saveSettings);
const getSettings = vi.mocked(tauri.getSettings);
let disk: AppSettings;

/**
 * 桌面设置页的「草稿 + 保存」流与跨设备同步的交互：
 * 打开草稿 → 远端（别的设备）改了字段 A → 用户改字段 B 保存 → 结果 A 是远端值、B 是用户值。
 */
describe('Settings 草稿与同步落地的改动合并', () => {
  let container: HTMLDivElement;
  let root: Root | null = null;

  beforeEach(() => {
    probe.showModelSection = false;
    const initial = useSettingsStore.getInitialState().settings;
    disk = JSON.parse(JSON.stringify(initial));
    useSettingsStore.setState({
      settings: initial, loaded: true, preview: null, channelKeyStatus: {}, channelCredentialVersions: {}, channelRecovery: {},
    });
    saveSettings.mockReset().mockImplementation(async (s) => {
      disk = JSON.parse(JSON.stringify(s));
    });
    getSettings.mockReset().mockImplementation(async () => ({
      settings: JSON.parse(JSON.stringify(disk)),
      hasApiKey: false,
    }));
    container = document.createElement('div');
    document.body.appendChild(container);
    const created = createRoot(container);
    root = created;
    act(() => {
      created.render(<Settings />);
    });
  });

  afterEach(() => {
    const current = root;
    if (current) act(() => current.unmount());
    root = null;
    container.remove();
    vi.restoreAllMocks();
  });

  async function remoteApplies(patch: Partial<AppSettings>) {
    disk = { ...disk, ...patch };
    await act(async () => {
      await useSettingsStore.getState().refreshFromBackend();
    });
  }

  async function clickSave() {
    await act(async () => {
      probe.save();
    });
  }

  const channel = { id: 'one', name: '示例', enabled: true, baseUrl: 'https://example.invalid' };
  const target = { channelId: channel.id, baseUrl: channel.baseUrl };
  const registry = () => ({ ...disk.llmRegistry, channels: [channel] });

  it('模型设置支持按序勾选、重置和保存路由候选，不改变会话选择或辅助用途', async () => {
    probe.showModelSection = true;
    const source = {
      ...registry(), lastUsedModelId: 'a', routingModelIds: undefined,
      models: ['a', 'b'].map((id) => ({ id, modelName: id, channelId: channel.id })),
      subagentModels: [{ modelId: 'b', description: '测试' }],
      slots: { ...registry().slots, summarizerModelId: 'a' },
    };
    await remoteApplies({ llmRegistry: source });
    const expand = container.querySelector<HTMLButtonElement>('[aria-label="选择插件路由候选"]')!;
    expect(container.textContent).toContain('仅此设备，其他设备需单独选择');
    expect(expand.textContent).toContain('仅当前模型');
    act(() => expand.click());
    const choices = container.querySelectorAll<HTMLInputElement>('[aria-label="插件路由候选"] input');
    expect([...choices].map((input) => input.checked)).toEqual([false, false]);
    act(() => choices[1].click());
    act(() => choices[0].click());
    expect(probe.actions!.settings.llmRegistry).toEqual({ ...source, routingModelIds: ['b', 'a'] });
    expect(choices[1].closest('label')!.textContent).toContain('候选 1');
    expect(choices[0].closest('label')!.textContent).toContain('候选 2');
    expect(saveSettings).not.toHaveBeenCalled();
    act(() => probe.reset());
    expect(probe.dirty).toBe(false);
    expect(choices[0].checked).toBe(false);
    act(() => choices[1].click());
    await clickSave();
    expect(disk.llmRegistry).toEqual({ ...source, routingModelIds: ['b'] });
    expect(saveSettings.mock.calls[0].slice(2)).toEqual([undefined, undefined]);
  });

  it('勾选新候选期间，本机已撤销的候选和同步删除的模型不会因保存草稿而恢复', async () => {
    probe.showModelSection = true;
    const source = {
      ...registry(), routingModelIds: ['a'],
      models: ['a', 'b', 'c', 'd'].map((id) => ({ id, modelName: id, channelId: channel.id })),
    };
    await remoteApplies({ llmRegistry: source });
    act(() => container.querySelector<HTMLButtonElement>('[aria-label="选择插件路由候选"]')!.click());
    const choices = container.querySelectorAll<HTMLInputElement>('[aria-label="插件路由候选"] input');
    act(() => choices[1].click());
    act(() => choices[2].click());
    expect(probe.actions!.settings.llmRegistry.routingModelIds).toEqual(['a', 'b', 'c']);
    await remoteApplies({ llmRegistry: {
      ...source, models: source.models.filter(({ id }) => id !== 'c'), routingModelIds: ['d'],
    } });
    expect(probe.actions!.settings.llmRegistry.routingModelIds).toEqual(['b', 'd']);
    expect(choices[0].checked).toBe(false);
    await clickSave();
    expect(disk.llmRegistry.routingModelIds).toEqual(['b', 'd']);
  });

  it('未保存的勾选不会跟着同步转到新地址或新模型，保留只改了显示名称的选择', async () => {
    probe.showModelSection = true;
    const other = { ...channel, id: 'two', name: '其他' };
    const source = {
      ...registry(), channels: [channel, other], routingModelIds: [],
      models: [
        { id: 'a', modelName: 'A', channelId: channel.id },
        { id: 'b', modelName: 'B', channelId: other.id },
        { id: 'c', modelName: 'C', channelId: other.id },
      ],
    };
    await remoteApplies({ llmRegistry: source });
    act(() => container.querySelector<HTMLButtonElement>('[aria-label="选择插件路由候选"]')!.click());
    const choices = container.querySelectorAll<HTMLInputElement>('[aria-label="插件路由候选"] input');
    for (const input of choices) act(() => input.click());
    expect(probe.actions!.settings.llmRegistry.routingModelIds).toEqual(['a', 'b', 'c']);
    await remoteApplies({ llmRegistry: {
      ...source, channels: [{ ...channel, baseUrl: 'https://changed.invalid' }, other],
      models: [source.models[0], { ...source.models[1], modelName: 'other' }, { ...source.models[2], displayName: '新名称' }],
    } });
    expect([...choices].map((input) => input.checked)).toEqual([false, false, true]);
    await clickSave();
    expect(disk.llmRegistry.routingModelIds).toEqual(['c']);
    expect(disk.llmRegistry.channels[0].baseUrl).toBe('https://changed.invalid');
  });

  it('候选可按渠道或实际模型名检索，拒绝用高级参数改投别的模型', async () => {
    probe.showModelSection = true;
    await remoteApplies({ llmRegistry: {
      ...registry(),
      models: [
        { id: 'a', modelName: 'vision-a', channelId: channel.id, displayName: '看图', vision: true },
        { id: 'b', modelName: 'text-b', channelId: channel.id, extraBody: { model: 'other-model' } },
      ],
    } });
    act(() => container.querySelector<HTMLButtonElement>('[aria-label="选择插件路由候选"]')!.click());
    const search = container.querySelector<HTMLInputElement>('[aria-label="搜索路由候选"]')!;
    const list = container.querySelector('[aria-label="插件路由候选"]')!;
    const filter = (value: string) => act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, value);
      search.dispatchEvent(new Event('input', { bubbles: true }));
    });
    filter(' VISION ');
    expect(list.textContent).toContain('看图');
    expect(list.querySelectorAll('input')).toHaveLength(1);
    act(() => list.querySelector('input')!.click());
    filter(channel.name);
    expect(list.querySelectorAll('input')).toHaveLength(2);
    const blocked = list.querySelectorAll('input')[1];
    expect(blocked.disabled).toBe(true);
    expect(list.textContent).toContain('自定义请求参数覆盖了模型名称');
    expect(list.textContent).not.toContain('other-model');
    act(() => blocked.click());
    expect(probe.actions!.settings.llmRegistry.routingModelIds).toEqual(['a']);
  });

  it('中断提示随同步刷新，普通保存不确认，明确保存渠道后请求头才进入桌面草稿', async () => {
    probe.showModelSection = true;
    await remoteApplies({ llmRegistry: registry() });
    const saved = { channelId: channel.id, hasKey: true, credentialVersion: 7 };
    const interrupted = { ...saved, needConfirmHeaders: true };
    const refresh = async (status: ChannelKeyStatus) => {
      getSettings.mockResolvedValueOnce({ settings: disk, hasApiKey: false, channelKeyStatus: [status] });
      await act(async () => useSettingsStore.getState().refreshFromBackend());
    };
    await refresh(saved);
    expect(document.body.textContent).not.toContain('凭据待确认');
    await refresh(interrupted);
    expect(document.body.textContent).toContain('凭据待确认');
    expect(probe.dirty).toBe(false);
    act(() => probe.actions!.update({ fontSize: 23 }));
    saveSettings.mockResolvedValueOnce([interrupted]);
    await clickSave();
    expect(saveSettings.mock.calls[0][2]).toBeUndefined();
    expect(document.body.textContent).toContain('凭据待确认');
    const headers = { 'X-Example': 'fake-header' };
    const readHeaders = vi.mocked(tauri.getLlmChannelHeaders);
    readHeaders.mockClear().mockResolvedValueOnce(headers);
    const click = async (label: string) => {
      const button = [...document.body.querySelectorAll('button')].find((el) => el.textContent === label)!;
      await act(async () => button.click());
    };
    await click('编辑');
    expect(document.body.textContent).toContain('请核对下方的自定义请求头');
    expect(document.querySelector<HTMLInputElement>('input[placeholder="值"]')?.type).toBe('password');
    expect(probe.dirty).toBe(false);
    await click('保存渠道');
    expect(document.body.textContent).toContain('凭据待保存');
    expect(saveSettings).toHaveBeenCalledTimes(1);
    expect(probe.dirty).toBe(true);
    await click('编辑');
    await click('保存渠道');
    expect(readHeaders).toHaveBeenCalledOnce();
    expect(JSON.stringify(probe.actions?.settings)).not.toContain('fake-header');
    saveSettings.mockResolvedValueOnce([{ ...saved, credentialVersion: 8 }]);
    await clickSave();
    expect(saveSettings.mock.calls[1][2]).toEqual([{ channelId: channel.id, headers }]);
    expect(document.body.textContent).not.toContain('凭据待确认');
    expect(document.body.textContent).not.toContain('凭据待保存');
    expect(probe.dirty).toBe(false);
  });

  it('桌面提交渠道时不能再打开编辑器，返回后可继续编辑，避免旧版本覆盖新值', async () => {
    probe.showModelSection = true;
    await remoteApplies({ llmRegistry: registry() });
    act(() => useSettingsStore.setState({ channelKeyStatus: { one: true }, channelCredentialVersions: { one: 9 } }));
    const button = (label: string) =>
      [...document.body.querySelectorAll('button')].find((el) => el.textContent === label)!;
    await act(async () => button('编辑').click());
    await act(async () => button('清除').click());
    await act(async () => button('保存渠道').click());
    expect(saveSettings).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('密钥待清除');
    let finish!: (status: ChannelKeyStatus[]) => void;
    saveSettings.mockImplementationOnce(() => new Promise<ChannelKeyStatus[]>((resolve) => { finish = resolve; }));
    await clickSave();
    expect(button('编辑').disabled).toBe(true);
    expect(button('+ 添加渠道').disabled).toBe(true);
    expect(saveSettings.mock.calls[0].slice(1)).toEqual([
      [{ id: channel.id, baseUrl: channel.baseUrl, credentialVersion: 9 }],
      [{ channelId: channel.id, clearApiKey: true }], undefined,
    ]);
    await act(async () => finish([{ channelId: channel.id, hasKey: false, credentialVersion: 10 }]));
    expect(button('编辑').disabled).toBe(false);
    expect(button('+ 添加渠道').disabled).toBe(false);
    expect(probe.dirty).toBe(false);
    expect(useSettingsStore.getState().channelCredentialVersions.one).toBe(10);
  });

  it('回滚失败时立即提示重新确认，旧草稿保留原版本，撤销后可从实际状态重新编辑', async () => {
    probe.showModelSection = true;
    await remoteApplies({ llmRegistry: registry() });
    act(() => useSettingsStore.setState({ channelKeyStatus: { one: true }, channelCredentialVersions: { one: 2 } }));
    const click = async (label: string) => {
      const button = [...document.body.querySelectorAll('button')].find((el) => el.textContent === label)!;
      await act(async () => button.click());
    };
    await click('编辑');
    await click('清除');
    await click('保存渠道');
    saveSettings.mockRejectedValueOnce({ kind: 'Io', message: '模拟回滚失败' });
    getSettings.mockResolvedValueOnce({
      settings: disk, hasApiKey: false,
      channelKeyStatus: [{ channelId: 'one', hasKey: false, credentialVersion: 3, needConfirmKey: true }],
    });
    await clickSave();
    expect(probe.actions?.saveError).toContain('模拟回滚失败');
    expect(document.body.textContent).toContain('请撤销草稿后重新确认');
    expect(probe.actions?.channelEdits).toMatchObject([{ credentialVersion: 2, clearApiKey: true }]);
    act(() => probe.reset());
    expect(probe.actions?.saveError).toBeNull();
    expect(document.body.textContent).toContain('凭据待确认');
    await click('编辑');
    await click('清空密钥');
    await click('保存渠道');
    expect(probe.actions?.channelEdits).toMatchObject([{ credentialVersion: 3, clearApiKey: true }]);
    saveSettings.mockResolvedValueOnce([{ channelId: 'one', hasKey: false, credentialVersion: 4 }]);
    await clickSave();
    expect(probe.dirty).toBe(false);
    expect(useSettingsStore.getState().channelRecovery).toEqual({});
  });

  it('只清除凭据也会提示待保存，重置设置或删除尚未保存的新渠道会丢弃草稿', async () => {
    const original = disk.llmRegistry;
    const llmRegistry = registry();
    act(() => probe.actions!.update({ llmRegistry }, [{ ...target, apiKey: 'fake-draft' }]));
    expect(probe.actions?.settings.llmRegistry.channels[0]).not.toHaveProperty('apiKey');
    act(() => probe.actions!.update({ llmRegistry: original }, [{ channelId: channel.id, removed: true }]));
    expect(probe.dirty).toBe(false);
    expect(probe.actions?.channelEdits).toEqual([]);
    await remoteApplies({ llmRegistry });
    act(() => probe.actions!.update({ llmRegistry }, [{ ...target, clearApiKey: true, headers: {} }]));
    expect(probe.dirty).toBe(true);
    act(() => probe.reset());
    expect(probe.actions?.channelEdits).toEqual([]);
    expect(probe.dirty).toBe(false);
    await clickSave();
    expect(saveSettings).not.toHaveBeenCalled();
  });

  it('提交失败不丢待保存的请求头，重试后普通设置不会再次提交', async () => {
    const llmRegistry = registry();
    await remoteApplies({ llmRegistry });
    const headers = { 'X-Example': 'fake-header' };
    act(() => probe.actions!.update({ llmRegistry }, [{ ...target, headers }]));
    expect(probe.dirty).toBe(true);
    expect(JSON.stringify(probe.actions?.settings)).not.toContain('fake-header');
    expect(saveSettings).not.toHaveBeenCalled();
    saveSettings.mockRejectedValueOnce({ kind: 'Io', message: '保存失败' });
    await clickSave();
    expect(probe.actions?.saveError).toBe('保存失败');
    expect(probe.dirty).toBe(true);
    await clickSave();
    const edits = [{ channelId: channel.id, headers }];
    expect(saveSettings.mock.calls.map((call) => call[2])).toEqual([edits, edits]);
    expect(probe.dirty).toBe(false);
    expect(probe.actions?.channelEdits).toEqual([]);
    act(() => probe.actions!.update({ fontSize: 21 }));
    await clickSave();
    expect(saveSettings.mock.calls[2][2]).toBeUndefined();
  });

  it('等候提交时新编辑的凭据保留，后续确认删除只提交要移除的渠道 ID', async () => {
    const llmRegistry = registry();
    await remoteApplies({ llmRegistry });
    let finish!: () => void;
    saveSettings.mockImplementationOnce(() => new Promise<void>((resolve) => { finish = resolve; }));
    act(() => probe.actions!.update({ llmRegistry }, [{ ...target, apiKey: 'fake-first' }]));
    await clickSave();
    act(() => probe.actions!.update({ llmRegistry }, [{ ...target, apiKey: 'fake-second' }]));
    await act(async () => { finish(); });
    expect(probe.dirty).toBe(true);
    expect(probe.actions?.channelEdits).toMatchObject([{ apiKey: 'fake-second' }]);
    act(() => probe.actions!.update({ llmRegistry: { ...llmRegistry, channels: [] } }, [
      { channelId: channel.id, removed: true },
    ]));
    await clickSave();
    expect(saveSettings.mock.calls[1].slice(1)).toEqual([
      [{ id: channel.id, baseUrl: channel.baseUrl }], undefined, [channel.id],
    ]);
    expect(probe.dirty).toBe(false);
  });

  it('改名并暂存密钥后，另一端删除了该渠道，不带着密钥复活旧地址', async () => {
    const original = disk.llmRegistry;
    const llmRegistry = registry();
    await remoteApplies({ llmRegistry });
    act(() => probe.actions!.update({
      llmRegistry: { ...llmRegistry, channels: [{ ...channel, name: '本地改名' }] },
    }, [{ ...target, apiKey: 'fake-draft' }]));
    await remoteApplies({ llmRegistry: original });
    await clickSave();
    expect(probe.actions?.saveError).toContain('渠道已删除');
    // 再打开本地改名行原样保存，也不能把旧凭据误认成新建渠道。
    act(() => probe.actions!.update({ llmRegistry: probe.actions!.settings.llmRegistry }, [
      { ...target, apiKey: 'fake-draft' },
    ]));
    await clickSave();
    expect(probe.actions?.saveError).toContain('渠道已删除');
    expect(saveSettings).not.toHaveBeenCalled();
    act(() => probe.reset());
    expect(probe.dirty).toBe(false);
  });

  it('手机换了同地址密钥后，电脑暂存的清除及再次编辑均使用原版本，重置后才使用新版本', async () => {
    const llmRegistry = registry();
    await remoteApplies({ llmRegistry });
    const clear = { ...target, clearApiKey: true, credentialVersion: 9 };
    act(() => probe.actions!.update({ llmRegistry }, [clear]));
    act(() => useSettingsStore.setState({ channelCredentialVersions: { one: 10 } }));
    act(() => probe.actions!.update({ llmRegistry }, [{ ...clear, credentialVersion: 10 }]));
    saveSettings.mockRejectedValueOnce({ kind: 'Io', message: '密钥已更新' });
    await clickSave();
    expect(saveSettings.mock.calls[0][1]).toEqual([{ id: channel.id, baseUrl: channel.baseUrl, credentialVersion: 9 }]);
    expect(probe.actions?.saveError).toContain('密钥已更新');
    expect(probe.dirty).toBe(true);
    act(() => probe.reset());
    act(() => probe.actions!.update({ fontSize: 21 }));
    await clickSave();
    expect(saveSettings.mock.calls[1].slice(1)).toEqual([
      [{ id: channel.id, baseUrl: channel.baseUrl, credentialVersion: 10 }], undefined, undefined,
    ]);
  });

  it('保存后清除草稿已提交的 Key，下一次修改不会重新提交旧凭据', async () => {
    const registry = useSettingsStore.getState().settings.llmRegistry;
    const channel = { id: 'one', name: '示例', enabled: true, baseUrl: 'https://example.invalid', apiKey: 'fake-first' };
    act(() => probe.actions?.update({ llmRegistry: { ...registry, channels: [channel] } }));
    await clickSave();
    expect(saveSettings.mock.calls[0][0].llmRegistry.channels[0].apiKey).toBe('fake-first');
    expect(probe.dirty).toBe(false);
    expect(probe.actions?.settings.llmRegistry.channels[0]).not.toHaveProperty('apiKey');
    act(() => probe.actions?.update({ fontSize: 21 }));
    await clickSave();
    expect(saveSettings.mock.calls[1][0].llmRegistry.channels[0]).not.toHaveProperty('apiKey');
  });

  it('保存尚未返回时新输入的 Key 仍可再次保存', async () => {
    const registry = useSettingsStore.getState().settings.llmRegistry;
    const edit = (apiKey: string) => {
      const channel = { id: 'one', name: '示例', enabled: true, baseUrl: 'https://example.invalid', apiKey };
      act(() => probe.actions?.update({ llmRegistry: { ...registry, channels: [channel] } }));
    };
    let finish!: () => void;
    saveSettings.mockImplementationOnce(() => new Promise<void>((resolve) => { finish = resolve; }));
    edit('fake-first');
    await clickSave();
    edit('fake-second');
    await act(async () => { finish(); });
    expect(probe.dirty).toBe(true);
    expect(probe.actions?.settings.llmRegistry.channels[0].apiKey).toBe('fake-second');
    await clickSave();
    expect(saveSettings.mock.calls[1][0].llmRegistry.channels[0].apiKey).toBe('fake-second');
    expect(probe.dirty).toBe(false);
  });

  it('远端改了 A、用户改了 B：草稿先跟进 A，保存后两边都在', async () => {
    act(() => probe.actions?.update({ fontSize: 22 }));
    expect(probe.dirty).toBe(true);

    await remoteApplies({ fontFamily: 'Remote Mono' });
    // 草稿里没动过的 A 跟进成远端值，动过的 B 保留
    expect(probe.actions?.settings.fontFamily).toBe('Remote Mono');
    expect(probe.actions?.settings.fontSize).toBe(22);

    await clickSave();
    const saved = saveSettings.mock.calls[saveSettings.mock.calls.length - 1][0] as AppSettings;
    expect(saved.fontFamily).toBe('Remote Mono');
    expect(saved.fontSize).toBe(22);
    expect(disk.fontFamily).toBe('Remote Mono');
    // 保存完草稿与 store 对齐，不残留「未保存的更改」
    expect(probe.dirty).toBe(false);
  });

  it('改的是同一个对象里不同子字段：两个都保留（旧版按顶层字段合并会丢掉远端那个）', async () => {
    const am = useSettingsStore.getState().settings.agentModeSettings;
    act(() => probe.actions?.update({ agentModeSettings: { ...am, maxToolRounds: 321 } }));

    await remoteApplies({ agentModeSettings: { ...am, listMode: 'allowlist' } });
    expect(probe.actions?.settings.agentModeSettings.listMode).toBe('allowlist');
    expect(probe.actions?.settings.agentModeSettings.maxToolRounds).toBe(321);

    await clickSave();
    expect(disk.agentModeSettings.listMode).toBe('allowlist');
    expect(disk.agentModeSettings.maxToolRounds).toBe(321);
  });

  it('同一个字段两边都改了：用户刚改的赢，保存后不再被同步改回去', async () => {
    act(() => probe.actions?.update({ fontSize: 22 }));
    await remoteApplies({ fontSize: 18 });
    expect(probe.actions?.settings.fontSize).toBe(22);
    await clickSave();
    expect(disk.fontSize).toBe(22);
  });

  it('没有未保存改动时，远端改动直接跟进，不出现「未保存的更改」', async () => {
    await remoteApplies({ fontFamily: 'Remote Mono' });
    expect(probe.actions?.settings.fontFamily).toBe('Remote Mono');
    expect(probe.dirty).toBe(false);
  });
});
