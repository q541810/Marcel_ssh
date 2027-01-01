import { beforeEach, describe, expect, it, vi } from 'vitest';
import * as tauri from '@/lib/tauri';
import { useSettingsStore } from '@/stores/settingsStore';
import { pluginChannelUrl } from '@/lib/llmRegistry';
import type { AppSettings } from '@/lib/types';

vi.mock('@/lib/tauri', () => ({
  getSettings: vi.fn(),
  saveSettings: vi.fn(),
}));

const saveSettings = vi.mocked(tauri.saveSettings);
const getSettings = vi.mocked(tauri.getSettings);

/** 模拟后端「磁盘上的真值」：saveSettings 写入、getSettings 读出。 */
let disk: AppSettings;

function lastSaved(): AppSettings {
  return saveSettings.mock.calls[saveSettings.mock.calls.length - 1][0] as AppSettings;
}

/** 模拟跨设备同步把别的设备的改动落到本机：磁盘变了，store 经 refreshFromBackend 跟上。 */
async function remoteApplies(patch: Partial<AppSettings>) {
  disk = { ...disk, ...patch };
  await useSettingsStore.getState().refreshFromBackend();
}

describe('settingsStore 与跨设备同步', () => {
  beforeEach(() => {
    const initial = useSettingsStore.getInitialState().settings;
    disk = JSON.parse(JSON.stringify(initial));
    useSettingsStore.setState({
      settings: initial, loaded: true, preview: null, channelKeyStatus: {}, channelCredentialVersions: {},
    });
    saveSettings.mockReset().mockImplementation(async (s) => {
      disk = JSON.parse(JSON.stringify(s));
    });
    getSettings.mockReset().mockImplementation(async () => ({
      settings: JSON.parse(JSON.stringify(disk)),
      hasApiKey: false,
    }));
  });

  it('同步只更改模型，保留本机候选次序并排除已删除的模型，包括排队保存的勾选', async () => {
    const store = useSettingsStore.getState();
    const llmRegistry = {
      ...store.settings.llmRegistry,
      channels: [{ id: 'one', name: '本机插件', enabled: true, apiProtocol: 'plugin', baseUrl: pluginChannelUrl('local.demo') }],
      models: ['a', 'b', 'c', 'd', 'e'].map((id) => ({ id, modelName: id, channelId: 'one' })),
      routingModelIds: ['b', 'missing', '', 'b', 'a'],
    };
    disk = { ...disk, llmRegistry };
    await store.refreshFromBackend();
    const current = useSettingsStore.getState().settings.llmRegistry;
    expect(current.routingModelIds).toEqual(['b', 'a']);
    const refreshing = remoteApplies({ llmRegistry: {
      ...current, channels: [{ ...current.channels[0], enabled: false }],
      models: current.models.filter(({ id }) => id !== 'd'),
    } });
    const saving = store.update({ llmRegistry: { ...current, routingModelIds: ['b', 'd', 'c'] } }, []);
    await Promise.all([refreshing, saving]);
    expect(lastSaved().llmRegistry.channels[0].enabled).toBe(false);
    expect(lastSaved().llmRegistry.routingModelIds).toEqual(['b', 'c']);
    expect(useSettingsStore.getState().settings.llmRegistry.routingModelIds).toEqual(['b', 'c']);
    expect(saveSettings.mock.calls[0].slice(2)).toEqual([undefined, undefined]);
  });

  it.each(['save', 'update'] as const)('%s 只提交一次渠道 Key，普通设置保存不会覆盖刚同步来的凭据', async (method) => {
    const store = useSettingsStore.getState();
    const channel = { id: 'one', name: '示例', enabled: true, baseUrl: 'https://example.invalid', apiKey: 'fake-local' };
    const llmRegistry = { ...store.settings.llmRegistry, channels: [channel] };
    if (method === 'save') {
      await store.save({ ...store.settings, llmRegistry }, store.settings);
    } else {
      await store.update({ llmRegistry });
    }
    expect(lastSaved().llmRegistry.channels[0].apiKey).toBe('fake-local');
    expect(useSettingsStore.getState().settings.llmRegistry.channels[0]).not.toHaveProperty('apiKey');
    // 机密同步已落地，刷新事件还没到。此时修改别的设置不能重写 Key。
    await store.update({ fontSize: 22 });
    expect(lastSaved().llmRegistry.channels[0]).not.toHaveProperty('apiKey');
    getSettings.mockResolvedValueOnce({
      settings: lastSaved(),
      hasApiKey: false,
      channelKeyStatus: [{ channelId: channel.id, hasKey: false }],
    });
    useSettingsStore.setState({ channelKeyStatus: { one: true } });
    await store.refreshFromBackend();
    expect(useSettingsStore.getState().channelKeyStatus.one).toBe(false);
  });

  describe('渠道和凭据共同提交', () => {
    const channel = { id: 'one', name: '示例', enabled: true, baseUrl: 'https://one.invalid' };
    const other = { id: 'two', name: '插件', enabled: true, baseUrl: pluginChannelUrl('example.plugin'), apiProtocol: 'plugin' };
    const target = { channelId: channel.id, baseUrl: channel.baseUrl };

    it('同步后修改其他设置保留默认和额外供应商的独立绑定，不允许向额外供应商写入普通凭据', async () => {
      const store = useSettingsStore.getState();
      const provider = {
        ...other, id: 'three', name: '团队', baseUrl: 'https://marcel-plugin.invalid/marcel-model-v26-14-example.plugin-team',
      };
      await remoteApplies({ llmRegistry: { ...store.settings.llmRegistry, channels: [channel, other, provider] } });
      await store.update({ fontSize: 22 });
      expect(lastSaved().llmRegistry.channels).toEqual([channel, other, provider]);
      expect(lastSaved().fontSize).toBe(22);
      await expect(store.update({}, [{
        channelId: provider.id, baseUrl: provider.baseUrl, apiKey: 'fake-key', headers: { 'X-Fake': 'value' },
      }])).rejects.toThrow();
      expect(saveSettings).toHaveBeenCalledOnce();
    });

    it('失败后重读状态也出错时仍保留原错误及密钥标记，不阻塞后续保存', async () => {
      const store = useSettingsStore.getState();
      const llmRegistry = { ...store.settings.llmRegistry, channels: [channel] };
      useSettingsStore.setState({
        settings: { ...store.settings, llmRegistry },
        channelKeyStatus: { one: true }, channelCredentialVersions: { one: 9 },
      });
      const failure = { kind: 'Io', message: '模拟保存失败' };
      saveSettings.mockRejectedValueOnce(failure);
      getSettings.mockRejectedValueOnce({ kind: 'Io', message: '模拟刷新失败' });
      await expect(store.update({ llmRegistry }, [{ ...target, clearApiKey: true }])).rejects.toBe(failure);
      expect(getSettings).toHaveBeenCalledOnce();
      expect(useSettingsStore.getState().channelKeyStatus.one).toBe(true);
      expect(useSettingsStore.getState().channelCredentialVersions.one).toBe(9);
      await store.update({ fontSize: 22 });
      expect(lastSaved().fontSize).toBe(22);
    });

    it('引导首次添加时旧列表为空，凭据只提交一次，状态在成功后更新', async () => {
      const store = useSettingsStore.getState();
      const llmRegistry = { ...store.settings.llmRegistry, channels: [channel] };
      const headers = { 'X-Example': 'fake-header' };
      const edits = [{ ...target, apiKey: 'fake-key', headers }];
      saveSettings.mockRejectedValueOnce({ kind: 'Io', message: '模拟保存失败' });
      await expect(store.update({ llmRegistry }, edits)).rejects.toMatchObject({ kind: 'Io' });
      expect(useSettingsStore.getState().settings.llmRegistry.channels).toEqual([]);
      expect(useSettingsStore.getState().channelKeyStatus).toEqual({});
      await store.update({ llmRegistry }, edits);
      expect(saveSettings.mock.calls[1].slice(1)).toEqual([[], [{ channelId: 'one', headers }], undefined]);
      expect(lastSaved().llmRegistry.channels).toEqual([{ ...channel, apiKey: 'fake-key' }]);
      expect(useSettingsStore.getState().channelKeyStatus).toEqual({ one: true });
      expect(useSettingsStore.getState().settings.llmRegistry.channels).toEqual([channel]);
      expect(JSON.stringify(useSettingsStore.getState().settings)).not.toContain('fake-header');
      await store.update({ fontSize: 23 });
      expect(lastSaved().llmRegistry.channels).toEqual([channel]);
      expect(saveSettings.mock.calls[2].slice(1)).toEqual([
        [{ id: 'one', baseUrl: channel.baseUrl }], undefined, undefined,
      ]);
    });

    it('队列中同步新增的渠道保留，删除意图只列出用户确认的旧渠道', async () => {
      const store = useSettingsStore.getState();
      const llmRegistry = { ...store.settings.llmRegistry, channels: [channel] };
      await remoteApplies({ llmRegistry });
      const refreshing = remoteApplies({ llmRegistry: { ...llmRegistry, channels: [channel, other] } });
      const removing = store.update(
        { llmRegistry: { ...llmRegistry, channels: [] } },
        [{ channelId: 'one', removed: true }],
      );
      await Promise.all([refreshing, removing]);
      expect(lastSaved().llmRegistry.channels).toEqual([other]);
      expect(saveSettings.mock.calls[0].slice(1)).toEqual([
        [{ id: 'one', baseUrl: channel.baseUrl }, { id: 'two', baseUrl: other.baseUrl }], undefined, ['one'],
      ]);
      await store.update({ llmRegistry: { ...llmRegistry, channels: [] } }, [{ channelId: 'two', removed: true }]);
      expect(saveSettings.mock.calls[1][3]).toEqual(['two']);
    });

    it('远端同时修改了被删渠道时保留远端修改，绝不提交该渠道的删除授权', async () => {
      const store = useSettingsStore.getState();
      const llmRegistry = { ...store.settings.llmRegistry, channels: [channel] };
      await remoteApplies({ llmRegistry });
      const base = useSettingsStore.getState().settings;
      const changed = { ...channel, name: '远程改名' };
      await remoteApplies({ llmRegistry: { ...llmRegistry, channels: [changed] } });
      const mine = { ...base, llmRegistry: { ...llmRegistry, channels: [] } };
      await expect(store.save(mine, base, [{ channelId: channel.id, removed: true }])).rejects.toThrow('重新确认删除');
      expect(saveSettings).not.toHaveBeenCalled();
      // 不带删除意图的旧快照也不能被误认成手动确认。后端将拒绝这类缺失渠道的写入。
      saveSettings.mockRejectedValueOnce({ kind: 'Io', message: '未确认删除' });
      await expect(store.save(mine)).rejects.toMatchObject({ kind: 'Io' });
      expect(saveSettings.mock.calls[0][3]).toBeUndefined();
      expect(useSettingsStore.getState().settings.llmRegistry.channels).toEqual([changed]);
    });

    it('地址被同步更改时拒绝旧草稿，插件地址不能接收普通渠道凭据', async () => {
      const store = useSettingsStore.getState();
      const llmRegistry = { ...store.settings.llmRegistry, channels: [channel, other] };
      await remoteApplies({ llmRegistry });
      const base = useSettingsStore.getState().settings;
      const moved = { ...channel, baseUrl: 'https://new.invalid' };
      await remoteApplies({ llmRegistry: { ...llmRegistry, channels: [moved, other] } });
      await expect(store.save(base, base, [{ ...target, clearApiKey: true }])).rejects.toThrow('地址已更改');
      await expect(store.update({}, [{ channelId: other.id, baseUrl: other.baseUrl, headers: {} }])).rejects.toThrow();
      useSettingsStore.setState({ loaded: false });
      await expect(store.update({}, [])).rejects.toThrow('尚未加载');
      expect(saveSettings).not.toHaveBeenCalled();
    });

    it('同地址密钥更换后保留编辑器的旧版本，拒绝过期删除；成功后使用后端权威状态', async () => {
      const store = useSettingsStore.getState();
      const llmRegistry = { ...store.settings.llmRegistry, channels: [channel, other] };
      const settings = { ...store.settings, llmRegistry };
      const status = (version: number) => ({
        settings, hasApiKey: false,
        channelKeyStatus: [
          { channelId: channel.id, hasKey: true, credentialVersion: version },
          { channelId: other.id, hasKey: false, credentialVersion: version + 1 },
        ],
      });
      getSettings.mockResolvedValueOnce(status(3)).mockResolvedValueOnce(status(4));
      await store.load(true);
      const oldVersion = useSettingsStore.getState().channelCredentialVersions.one;
      expect(oldVersion).toBe(3);
      await store.refreshFromBackend();
      expect(useSettingsStore.getState().channelCredentialVersions.one).toBe(4);
      saveSettings.mockRejectedValueOnce({ kind: 'Io', message: '渠道凭据已更新' });
      await expect(store.update({ llmRegistry: { ...llmRegistry, channels: [other] } }, [
        { channelId: 'one', removed: true, credentialVersion: oldVersion },
      ])).rejects.toMatchObject({ message: '渠道凭据已更新' });
      expect(saveSettings.mock.calls[0][1]).toEqual([
        { id: channel.id, baseUrl: channel.baseUrl, credentialVersion: 3 },
        { id: other.id, baseUrl: other.baseUrl, credentialVersion: 5 },
      ]);
      expect(useSettingsStore.getState().channelKeyStatus.one).toBe(true);
      saveSettings.mockResolvedValueOnce([{ channelId: 'one', hasKey: false, credentialVersion: 5 }]);
      await store.update({ llmRegistry }, [{ ...target, apiKey: 'fake-input', credentialVersion: 4 }]);
      expect(useSettingsStore.getState().channelCredentialVersions).toEqual({ one: 5 });
      expect(useSettingsStore.getState().channelKeyStatus).toEqual({ one: false });
    });
  });

  describe('refreshFromBackend', () => {
    it('把后端的新值读进 store，并保留进行中的 preview', async () => {
      useSettingsStore.getState().setPreview({ fontSize: 30 });
      await remoteApplies({ fontFamily: 'Remote Mono' });
      const state = useSettingsStore.getState();
      expect(state.settings.fontFamily).toBe('Remote Mono');
      expect(state.preview).toEqual({ fontSize: 30 });
    });

    it('内容没变不换引用（下游 effect 不白跑）', async () => {
      const before = useSettingsStore.getState().settings;
      await useSettingsStore.getState().refreshFromBackend();
      expect(useSettingsStore.getState().settings).toBe(before);
    });

    it('读取失败只记日志，保留内存里的设置', async () => {
      const spy = vi.spyOn(console, 'error').mockImplementation(() => {});
      getSettings.mockRejectedValueOnce({ kind: 'Io', message: '读配置失败' });
      const before = useSettingsStore.getState().settings;
      await expect(useSettingsStore.getState().refreshFromBackend()).resolves.toBeUndefined();
      expect(useSettingsStore.getState().settings).toBe(before);
      spy.mockRestore();
    });

    it('还没加载完设置时不动', async () => {
      useSettingsStore.setState({ loaded: false });
      await useSettingsStore.getState().refreshFromBackend();
      expect(getSettings).not.toHaveBeenCalled();
    });
  });

  describe('save(draft, base)：草稿流只落用户真正改过的字段', () => {
    it('打开草稿 → 远端改了 A → 用户改 B 保存 → A 是远端值、B 是用户值', async () => {
      const base = useSettingsStore.getState().settings;
      const draft: AppSettings = { ...base, fontSize: 22 }; // 用户在草稿里改 B
      await remoteApplies({ fontFamily: 'Remote Mono' }); // 别的设备同步来 A（草稿还没来得及跟进）

      await useSettingsStore.getState().save(draft, base);

      expect(lastSaved().fontFamily).toBe('Remote Mono');
      expect(lastSaved().fontSize).toBe(22);
      expect(useSettingsStore.getState().settings.fontFamily).toBe('Remote Mono');
      expect(useSettingsStore.getState().settings.fontSize).toBe(22);
    });

    it('同一个对象里的不同子字段也各取各的（顶层字段粒度会丢掉远端的）', async () => {
      const base = useSettingsStore.getState().settings;
      const draft: AppSettings = {
        ...base,
        agentModeSettings: { ...base.agentModeSettings, maxToolRounds: 123 },
      };
      await remoteApplies({
        agentModeSettings: { ...base.agentModeSettings, listMode: 'allowlist' },
      });

      await useSettingsStore.getState().save(draft, base);

      expect(lastSaved().agentModeSettings.listMode).toBe('allowlist');
      expect(lastSaved().agentModeSettings.maxToolRounds).toBe(123);
    });

    it('不传 base = 整份覆盖（旧行为，仅限确定这份就是最新的场景）', async () => {
      const base = useSettingsStore.getState().settings;
      await remoteApplies({ fontFamily: 'Remote Mono' });
      await useSettingsStore.getState().save({ ...base, fontSize: 22 });
      expect(lastSaved().fontFamily).toBe(base.fontFamily);
    });

    it('保存失败：不改 store', async () => {
      const base = useSettingsStore.getState().settings;
      saveSettings.mockRejectedValueOnce({ kind: 'Io', message: '写盘失败' });
      await expect(
        useSettingsStore.getState().save({ ...base, fontSize: 22 }, base),
      ).rejects.toBeDefined();
      expect(useSettingsStore.getState().settings.fontSize).toBe(base.fontSize);
    });
  });

  describe('update(patch)：合并到执行时的最新设置', () => {
    it('远端先落地、随后本机 update：远端的字段不被改回去', async () => {
      await remoteApplies({ fontFamily: 'Remote Mono' });
      await useSettingsStore.getState().update({ fontSize: 19 });
      expect(lastSaved().fontFamily).toBe('Remote Mono');
      expect(lastSaved().fontSize).toBe(19);
    });

    it('update 在途时远端落地：刷新排在保存之后，谁的改动都不丢', async () => {
      let releaseSave: () => void = () => {};
      saveSettings.mockImplementationOnce(
        (s) =>
          new Promise<void>((resolve) => {
            releaseSave = () => {
              // 后端自己串行：本机这次保存先落盘，紧接着远端的同步改动落盘。
              disk = { ...JSON.parse(JSON.stringify(s)), fontFamily: 'Remote Mono' };
              resolve();
            };
          }),
      );
      const updating = useSettingsStore.getState().update({ fontSize: 19 });
      // 保存还没完成时收到 sync-data-applied：刷新必须等保存结束，否则会读到落盘前的旧值，
      // 或者被保存完成后的 set 盖回去。
      const refreshing = useSettingsStore.getState().refreshFromBackend();
      expect(getSettings).not.toHaveBeenCalled();
      releaseSave();
      await Promise.all([updating, refreshing]);

      const state = useSettingsStore.getState().settings;
      expect(state.fontSize).toBe(19);
      expect(state.fontFamily).toBe('Remote Mono');
    });

    it('两次几乎同时的 update 不互相覆盖（旧实现各拿同一份旧设置，后完成的盖掉先完成的）', async () => {
      await Promise.all([
        useSettingsStore.getState().update({ fontSize: 19 }),
        useSettingsStore.getState().update({ fontFamily: 'Consolas' }),
      ]);
      const state = useSettingsStore.getState().settings;
      expect(state.fontSize).toBe(19);
      expect(state.fontFamily).toBe('Consolas');
      expect(disk.fontSize).toBe(19);
      expect(disk.fontFamily).toBe('Consolas');
    });

    it('排队中的 update 用的是调用时看到的基准：只落自己改的，不把前一个改回去', async () => {
      const first = useSettingsStore.getState().update({
        agentModeSettings: {
          ...useSettingsStore.getState().settings.agentModeSettings,
          maxToolRounds: 7,
        },
      });
      // 第二个 update 基于「第一个还没落地」的旧 agentModeSettings 算出整个子对象
      const stale = useSettingsStore.getState().settings.agentModeSettings;
      const second = useSettingsStore.getState().update({
        agentModeSettings: { ...stale, listMode: 'allowlist' },
      });
      await Promise.all([first, second]);
      const am = useSettingsStore.getState().settings.agentModeSettings;
      expect(am.maxToolRounds).toBe(7);
      expect(am.listMode).toBe('allowlist');
    });

    it('上一个保存失败不会卡死队列', async () => {
      saveSettings.mockRejectedValueOnce({ kind: 'Io', message: '写盘失败' });
      await expect(useSettingsStore.getState().update({ fontSize: 19 })).rejects.toBeDefined();
      await useSettingsStore.getState().update({ fontSize: 21 });
      expect(useSettingsStore.getState().settings.fontSize).toBe(21);
    });
  });
});
