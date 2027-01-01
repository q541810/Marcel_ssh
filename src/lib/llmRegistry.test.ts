import { describe, it, expect } from 'vitest';
import {
  emptySlots,
  emptyRegistry,
  createChannel,
  createModel,
  effectiveDefaultModel,
  effectiveModel,
  currentVision,
  removeModel,
  removeChannel,
  modelReasoningEfforts,
  effortValidForModel,
  dedupeModelEntries,
  mergeChannelModels,
  shiftChannel,
  API_PROTOCOL_CHAT,
  API_PROTOCOL_OPTIONS,
  API_PROTOCOL_PLUGIN,
  API_PROTOCOL_RESPONSES,
  apiProtocolEndpoint,
  channelApiProtocol,
  isPluginAddress,
  isPluginChannel,
  modelOptionsByChannel,
  pluginChannelBinding,
  pluginChannelId,
  pluginChannelUrl,
} from './llmRegistry';
import type { ChannelConfig, LlmRegistry, ModelEntry } from './types';
import { modelPlugin, multiModelPlugin } from './modelPlugin.test-fixture';
import { modelPluginOptions, pluginChannelStatus } from './useModelPlugins';

function regWithTwoModels(): LlmRegistry {
  const r = emptyRegistry();
  const ch = createChannel('DeepSeek', 'https://api.deepseek.com/v1');
  r.channels.push(ch);
  const m1 = createModel(ch.id, 'deepseek-chat');
  const m2 = createModel(ch.id, 'deepseek-reasoner');
  m1.displayName = 'DeepSeek Chat';
  m2.displayName = 'Reasoner';
  r.models.push(m1, m2);
  return r;
}

describe('llmRegistry model routing (session memory → lastUsed → first)', () => {
  it('emptySlots has no defaultModelId (removed mechanism)', () => {
    expect(emptySlots()).toEqual({
      modelApprovalModelId: '',
      summarizerModelId: '',
      memoryModelId: '',
    });
  });

  it('effectiveDefaultModel falls back to lastUsedModelId then first model', () => {
    const r = regWithTwoModels();
    // 无 lastUsed → 第一个模型
    expect(effectiveDefaultModel(r)?.id).toBe(r.models[0].id);
    // 有 lastUsed → 用它
    r.lastUsedModelId = r.models[1].id;
    expect(effectiveDefaultModel(r)?.id).toBe(r.models[1].id);
    // lastUsed 失效（被删）→ 回落第一个
    r.lastUsedModelId = 'ghost';
    expect(effectiveDefaultModel(r)?.id).toBe(r.models[0].id);
  });

  it('effectiveModel prefers session memory over lastUsed', () => {
    const r = regWithTwoModels();
    r.lastUsedModelId = r.models[0].id;
    expect(effectiveModel(r, r.models[1].id)?.id).toBe(r.models[1].id);
    // 会话记忆失效 → 回落 lastUsed
    expect(effectiveModel(r, 'ghost')?.id).toBe(r.models[0].id);
    // 无会话记忆 → lastUsed
    expect(effectiveModel(r, null)?.id).toBe(r.models[0].id);
  });

  it('currentVision follows the session-effective model', () => {
    const r = regWithTwoModels();
    r.models[0].vision = false;
    r.models[1].vision = true;
    r.lastUsedModelId = r.models[0].id;
    expect(currentVision(r)).toBe(false);
    expect(currentVision(r, r.models[1].id)).toBe(true);
  });

  it('removeModel clears lastUsedModelId and slot references', () => {
    const r = regWithTwoModels();
    r.lastUsedModelId = r.models[0].id;
    r.slots.summarizerModelId = r.models[0].id;
    r.slots.modelApprovalModelId = r.models[1].id;
    const next = removeModel(r, r.models[0].id);
    expect(next.lastUsedModelId).toBe('');
    expect(next.slots.summarizerModelId).toBe('');
    expect(next.slots.modelApprovalModelId).toBe(r.models[1].id);
    expect(next.models).toHaveLength(1);
  });

  it('removeChannel cascades and clears lastUsed + slots', () => {
    const r = regWithTwoModels();
    r.lastUsedModelId = r.models[0].id;
    const chId = r.channels[0].id;
    const next = removeChannel(r, chId);
    expect(next.channels).toHaveLength(0);
    expect(next.models).toHaveLength(0);
    expect(next.lastUsedModelId).toBe('');
    expect(next.slots).toEqual(emptySlots());
  });
});

describe('本机模型插件跨端绑定', () => {
  const baseUrl = pluginChannelUrl('local.demo');
  const channel: ChannelConfig = {
    id: 'plugin-channel', name: '本地模型', enabled: true, apiProtocol: 'plugin', baseUrl,
  };

  it('严格识别未被改写的插件标识，直接连接协议菜单不提供插件', () => {
    expect(channelApiProtocol({ apiProtocol: ' plugin ' })).toBe(API_PROTOCOL_PLUGIN);
    expect(API_PROTOCOL_OPTIONS.map((o) => o.value)).not.toContain(API_PROTOCOL_PLUGIN);
    expect(baseUrl).toBe('https://marcel-plugin.invalid/local.demo');
    for (const id of ['a', 'local.demo', 'model-a_b.c1']) {
      expect(pluginChannelId(pluginChannelUrl(id))).toBe(id);
    }
    for (const id of ['', 'A', '1a', '_a', 'a.', 'a-', 'a_', 'a/b', 'a?b', 'a#b', 'a%2Eb', '../a', 'a ']) {
      expect(pluginChannelId(pluginChannelUrl(id))).toBeNull();
    }
    expect(isPluginAddress('https://marcel-plugin.invalid.example.com/a')).toBe(false);
    expect(isPluginAddress('https://example.com/marcel-plugin.invalid')).toBe(false);
  });

  it('2.5 接受单段地址，按完整标识查找时不会把供应商渠道投到默认模型', () => {
    // 固定复现 2.5 的地址校验与精确查找，避免新版解析器同时改动使兼容性测试失效。
    const legacyId = (url: string) => {
      const prefix = 'https://marcel-plugin.invalid/';
      const id = url.slice(prefix.length);
      return url.startsWith(prefix) && /^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/.test(id) ? id : null;
    };
    const installed = [modelPlugin()];
    const url = pluginChannelUrl('local.demo', 'a-b_c.d1');
    const id = 'marcel-model-v26-10-local.demo-a-b_c.d1';
    expect(url).toBe('https://marcel-plugin.invalid/' + id);
    expect(legacyId(url)).toBe(id);
    expect(legacyId(baseUrl + '/providers/a-b_c.d1')).toBeNull();
    expect(installed.find((p) => p.manifest.id === legacyId(baseUrl))).toBe(installed[0]);
    expect(installed.find((p) => p.manifest.id === legacyId(url))).toBeUndefined();
    expect(pluginChannelStatus({ ...channel, baseUrl: url }, { plugins: installed, error: null }).canList).toBe(false);
    expect(pluginChannelId(url)).toBe(id);
    expect(pluginChannelUrl(id)).toBe(url);
    expect(pluginChannelBinding(url)).toEqual({ id, pluginId: 'local.demo', providerId: 'a-b_c.d1' });
    expect(modelPluginOptions([modelPlugin(id)])).toEqual([]);
  });

  it('双方都有连字符时按标识长度区分，缺省插件保留原地址', () => {
    for (const [pluginId, providerId] of [['a', 'b-c'], ['a-b', 'c'], ['local-demo', 'x-y']]) {
      expect(pluginChannelBinding(pluginChannelUrl(pluginId, providerId))).toMatchObject({ pluginId, providerId });
      expect(pluginChannelBinding(pluginChannelUrl(pluginId))).toEqual({ id: pluginId, pluginId, providerId: undefined });
    }
    expect(pluginChannelUrl('a', 'b-c')).not.toBe(pluginChannelUrl('a-b', 'c'));
  });

  it('本机仍有与编码标识同名的旧包时，阻止添加或使用冲突渠道，不影响其他供应商', () => {
    const plugin = multiModelPlugin();
    const id = 'marcel-model-v26-11-local.multi-team';
    const oldPackage = { ...modelPlugin(id), enabled: false };
    const target = { ...channel, baseUrl: pluginChannelUrl(id) };
    for (const plugins of [[oldPackage, plugin], [plugin, oldPackage]]) {
      expect(pluginChannelStatus(target, { plugins, error: null })).toMatchObject({
        canList: false, issue: expect.stringContaining('旧插件标识冲突'),
      });
      expect(modelPluginOptions(plugins).map((entry) => entry.value)).toEqual([
        'local.multi', 'marcel-model-v26-11-local.multi-public',
      ]);
    }
  });

  it('保留前缀拒绝畸形长度、非规范 ID、多段路径和重复编码，永不回落到默认模型', () => {
    const nested = 'marcel-model-v26-1-a-b';
    for (const id of [
      'local.demo/providers/team', 'marcel-model-v26-', 'marcel-model-v26-1',
      ...['x-a-b', '01-a-b', '0-a-b', '1.0-a-b', '-1-a-b', '1e0-a-b', '2-a-b',
        '9007199254740993-a-b', '1-1-x', '1-a-1', '1-A-x', '1-a-', '1-a-b-', '1-a-b#c',
        '1-a-b?x=y', '1-a-%62', '1-a-β', '1-a-b\n', '1-a-b/', '1-a-../b',
      ].map((value) => 'marcel-model-v26-' + value),
    ]) {
      const url = pluginChannelUrl(id);
      expect(isPluginAddress(url)).toBe(true);
      expect(pluginChannelId(url)).toBeNull();
      expect(pluginChannelStatus({ ...channel, baseUrl: url }, { plugins: [modelPlugin(id)], error: null }))
        .toMatchObject({ canList: false, issue: '插件绑定无效，请重新添加渠道' });
    }
    expect(pluginChannelId(pluginChannelUrl('bad.', 'good'))).toBeNull();
    expect(pluginChannelId(pluginChannelUrl('good', ''))).toBeNull();
    expect(pluginChannelId(pluginChannelUrl(nested, 'good'))).toBeNull();
    expect(pluginChannelId(pluginChannelUrl('good', nested))).toBeNull();
  });

  it('默认和额外供应商各自绑定，独立检查账号、联网和模型授权', () => {
    const plugin = multiModelPlugin();
    const status = (id?: string) => pluginChannelStatus(
      { ...channel, baseUrl: pluginChannelUrl(plugin.manifest.id, id) }, { plugins: [plugin], error: null },
    );
    expect(modelPluginOptions([plugin]).map(({ value }) => value)).toEqual([
      'local.multi', 'marcel-model-v26-11-local.multi-team', 'marcel-model-v26-11-local.multi-public',
    ]);
    expect(status()).toMatchObject({ canList: true, label: '多渠道', provider: plugin.manifest.modelProvider });
    expect(status('team')).toMatchObject({
      canList: true, label: '多渠道 · 团队', issue: null,
      provider: { endpoint: 'https://work.example.com/chat', auth: 'account', route: { id: 'work' } },
    });
    expect(status('paid')).toMatchObject({ canList: false, issue: '此模型供应商尚未获得联网授权' });
    expect(status('unknown')).toMatchObject({ canList: false, issue: '当前插件版本不提供此模型供应商' });
    expect(status('unknown').provider).toBeUndefined();
    plugin.services!.accounts[0].needsLogin = true;
    expect(status('team')).toMatchObject({ canList: true, issue: expect.stringContaining('重新登录') });
    expect(status('public')).toMatchObject({ canList: true, issue: null, provider: { auth: 'none' } });
    plugin.manifest.modelProvider = null;
    expect(status().canList).toBe(false);
    expect(status('team').canList).toBe(true);
    plugin.grants = plugin.grants.filter((id) => id !== 'account.use');
    expect(status('team').canList).toBe(false);
    plugin.grants = plugin.grants.filter((id) => id !== 'model.provider');
    expect(modelPluginOptions([plugin])).toEqual([]);
    expect(status('public')).toMatchObject({ canList: false, issue: '插件需要重新授权' });
  });

  it('按需模型仅使用明确声明和获准的网络申请权，不继承同包固定地址或账号', () => {
    const plugin = multiModelPlugin();
    const { manifest } = plugin;
    const target = { ...channel, baseUrl: pluginChannelUrl(manifest.id, 'team') };
    const status = () => pluginChannelStatus(target, { plugins: [plugin], error: null });
    manifest.services!.modelProviders![0].route = '$network';
    manifest.modelProvider = null;
    manifest.permissions.required.push('network.request');
    expect(status().canList).toBe(false);
    manifest.services!.resources = ['network'];
    expect(status().canList).toBe(false);
    plugin.grants.push('network.request');
    plugin.services!.accounts[0].needsLogin = true;
    expect(status()).toMatchObject({ canList: true, issue: null });
    expect(status().provider).toEqual({ onDemand: true, auth: 'none' });
    expect(modelPluginOptions([plugin]).map(({ value }) => value)).toContain(pluginChannelId(target.baseUrl));
    plugin.grants = plugin.grants.filter((grant) => grant !== 'network.request');
    expect(status().canList).toBe(false);
    expect(modelPluginOptions([plugin]).map(({ value }) => value)).not.toContain(pluginChannelId(target.baseUrl));
  });

  it('迁移和换包后，原供应商缺失、路由失效或不兼容都不切到已授权的默认模型', () => {
    const plugin = multiModelPlugin();
    const target = { ...channel, baseUrl: pluginChannelUrl(plugin.manifest.id, 'team') };
    const status = (patch: Partial<typeof plugin>) =>
      pluginChannelStatus(target, { plugins: [{ ...plugin, ...patch }], error: null });
    expect(pluginChannelStatus(target, { plugins: [], error: null })).toMatchObject({
      canList: false, label: 'local.multi · team', issue: '本机未安装该插件',
    });
    expect(status({ enabled: false })).toMatchObject({ canList: false, issue: '插件已停用' });
    expect(status({ problem: '版本不兼容' })).toMatchObject({ canList: false, issue: '版本不兼容' });
    expect(status({ needsRegrant: true })).toMatchObject({ canList: false, issue: '插件需要重新授权' });
    const services = plugin.manifest.services!;
    services.modelProviders![0].route = 'models'; // 已授权的 GET 路由
    expect(status({}).canList).toBe(false);
    services.modelProviders![0].route = 'missing';
    expect(status({}).canList).toBe(false);
    services.modelProviders = [];
    expect(status({}).provider).toBeUndefined();
    expect(modelPluginOptions([plugin]).map(({ value }) => value)).toEqual(['local.multi']);
  });

  it('同名供应商使用标识区分，列表与当前所选渠道名称一致', () => {
    const plugin = multiModelPlugin();
    plugin.manifest.services!.modelProviders![1].name = '团队';
    const options = modelPluginOptions([plugin]);
    expect(options.map(({ label }) => label)).toEqual(['多渠道', '多渠道 · 团队 · team', '多渠道 · 团队 · public']);
    for (const { label, value } of options) {
      const target = { ...channel, baseUrl: pluginChannelUrl(value) };
      expect(pluginChannelStatus(target, { plugins: [plugin], error: null })).toMatchObject({ label, canList: true });
    }
  });

  it('协议或保留地址单边命中时隔离直连密钥，禁止按普通服务展示或列模型', () => {
    const catalog = { plugins: [modelPlugin()], error: null };
    for (const url of [
      'https://MARCEL-PLUGIN.invalid/local.demo',
      'http://marcel-plugin.invalid/local.demo',
      'https://marcel-plugin.invalid.:443/local.demo',
      'https://marcel-plugin.invalid/old/../local.demo',
      ' ' + baseUrl,
    ]) {
      expect(isPluginAddress(url)).toBe(true);
      expect(pluginChannelId(url)).toBeNull();
      expect(pluginChannelStatus({ ...channel, baseUrl: url }, catalog).canList).toBe(false);
    }
    for (const ch of [
      { ...channel, apiProtocol: undefined },
      { ...channel, apiProtocol: 'responses' },
      { ...channel, baseUrl: 'https://direct.example.com' },
    ]) {
      expect(isPluginChannel(ch)).toBe(true);
      expect(apiProtocolEndpoint(ch.baseUrl, channelApiProtocol(ch))).toBe('');
      expect(pluginChannelStatus(ch, catalog)).toMatchObject({
        canList: false, issue: '插件绑定无效，请重新添加渠道',
      });
    }
  });

  it('保留跨端所选模型，按本机安装、授权、版本和密钥分别显示可用状态', () => {
    const plugin = modelPlugin();
    const registry = regWithTwoModels();
    const model = createModel(channel.id, registry.models[0].modelName);
    const next = mergeChannelModels(registry, channel, [model]);
    expect(modelOptionsByChannel(next).map(({ label }) => label)).toEqual(['DeepSeek', channel.name]);
    expect(effectiveModel(next, model.id)).toBe(model);
    expect(effectiveDefaultModel(next)).toBe(model);
    const status = (patch: Partial<typeof plugin>) =>
      pluginChannelStatus(channel, { plugins: [{ ...plugin, ...patch }], error: null });
    expect(pluginChannelStatus(channel, { plugins: [], error: null })).toMatchObject({
      canList: false, issue: '本机未安装该插件',
    });
    expect(status({ enabled: false })).toMatchObject({ canList: false, issue: '插件已停用' });
    expect(status({ problem: '插件与本机版本不兼容' })).toMatchObject({ canList: false, issue: '插件与本机版本不兼容' });
    expect(status({ needsRegrant: true })).toMatchObject({ canList: false, issue: '插件需要重新授权' });
    expect(status({ grants: [] })).toMatchObject({ canList: false, issue: '插件需要重新授权' });
    expect(status({ manifest: { ...plugin.manifest, modelProvider: null } })).toMatchObject({
      canList: false, issue: '当前插件版本不提供模型',
    });
    expect(status({})).toMatchObject({ canList: true, issue: '请先设置插件密钥' });
    expect(status({ hasModelKey: true })).toMatchObject({ canList: true, issue: null });
    expect(status({
      manifest: { ...plugin.manifest, modelProvider: { ...plugin.manifest.modelProvider!, auth: 'none' } },
    })).toMatchObject({ canList: true, issue: null });
  });
});

describe('modelReasoningEfforts / effortValidForModel', () => {
  it('createModel defaults to empty efforts (not enabled)', () => {
    const m = createModel('ch', 'deepseek-reasoner');
    expect(m.reasoningEfforts).toEqual([]);
    expect(modelReasoningEfforts(m)).toEqual([]);
  });

  it('createModel defaults demoteNonLeadingSystem to false (serde camelCase 契约)', () => {
    const m = createModel('ch', 'qwen3.8-27b');
    // 字段名与 Rust ModelEntry 的 serde rename_all=camelCase 对齐：
    // demote_non_leading_system ↔ demoteNonLeadingSystem，写错会静默丢配置。
    expect(m).toHaveProperty('demoteNonLeadingSystem', false);
  });

  it('normalizes whitespace and duplicates, keeps first order', () => {
    const m = createModel('ch', 'deepseek-reasoner');
    m.reasoningEfforts = [' low ', 'low', '', 'high', 'max'];
    expect(modelReasoningEfforts(m)).toEqual(['low', 'high', 'max']);
  });

  it('effortValidForModel only accepts declared efforts', () => {
    const m = createModel('ch', 'deepseek-reasoner');
    m.reasoningEfforts = ['low', 'high'];
    expect(effortValidForModel(m, 'high')).toBe(true);
    expect(effortValidForModel(m, 'max')).toBe(false);
    expect(effortValidForModel(m, null)).toBe(false);
    expect(effortValidForModel(m, undefined)).toBe(false);
    expect(effortValidForModel(undefined, 'high')).toBe(false);
  });
});

describe('dedupeModelEntries', () => {
  it('removes same-id duplicates keeping the last occurrence in original order', () => {
    const r = regWithTwoModels();
    const edited = { ...r.models[0], modelName: 'deepseek-chat-edited' };
    const out = dedupeModelEntries([r.models[0], r.models[1], edited]);
    // 保留最后出现者（用户最近的编辑），其余相对顺序不变
    expect(out).toHaveLength(2);
    expect(out[0].id).toBe(r.models[1].id);
    expect(out[1].id).toBe(r.models[0].id);
    expect(out[1].modelName).toBe('deepseek-chat-edited');
  });

  it('no duplicates → unchanged (same ids, same order)', () => {
    const r = regWithTwoModels();
    const out = dedupeModelEntries(r.models);
    expect(out).toHaveLength(2);
    expect(out.map((m) => m.id)).toEqual(r.models.map((m) => m.id));
  });

  it('entries without id are kept as-is', () => {
    const r = regWithTwoModels();
    const noId: ModelEntry = { ...r.models[0], id: '' };
    const out = dedupeModelEntries([r.models[0], r.models[0], noId]);
    expect(out).toHaveLength(2); // 同 id 两份保留一份；无 id 的保留
    expect(out.some((m) => m.id === '')).toBe(true);
  });
});

describe('mergeChannelModels (fix: no more same-id duplication on channel save)', () => {
  it('editing an existing channel replaces its models instead of appending duplicates', () => {
    const r = regWithTwoModels();
    const chId = r.channels[0].id;
    // 模拟用户加第三个模型后保存渠道：草稿 = 原有模型 + 新模型
    const draft: ModelEntry[] = [
      ...r.models,
      createModel(chId, 'gemini-3.7-flash'),
    ];
    const next = mergeChannelModels(r, r.channels[0], draft);
    expect(next.models).toHaveLength(3); // 不再翻倍成 5
    // 草稿里的旧模型保持原 id，没有同 id 重复
    const ids = next.models.map((m) => m.id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it('deleting a model from draft removes it from the registry', () => {
    const r = regWithTwoModels();
    const ch = r.channels[0];
    const draft = r.models.slice(1); // 删掉第一个模型
    const next = mergeChannelModels(r, ch, draft);
    expect(next.models).toHaveLength(1);
    expect(next.models[0].id).toBe(r.models[1].id);
  });

  it('clears slot/lastUsed references pointing at removed models', () => {
    const r = regWithTwoModels();
    const ch = r.channels[0];
    r.lastUsedModelId = r.models[0].id;
    r.slots.summarizerModelId = r.models[1].id;
    const draft = r.models.slice(0, 1); // 只保留第一个
    const next = mergeChannelModels(r, ch, draft);
    expect(next.lastUsedModelId).toBe(r.models[0].id);
    expect(next.slots.summarizerModelId).toBe(''); // 被删模型引用被清
  });

  it('new channel keeps other channels untouched and sets first-model lastUsed', () => {
    const r = emptyRegistry();
    const ch = createChannel('Google', 'https://generativelanguage.googleapis.com/v1beta/openai');
    const m = createModel(ch.id, 'gemini-3.7-flash');
    const next = mergeChannelModels(r, ch, [m]);
    expect(next.channels).toHaveLength(1);
    expect(next.models).toHaveLength(1);
    expect(next.lastUsedModelId).toBe(m.id);
  });

  it('heals pre-existing same-id duplicates while saving (keep last occurrence)', () => {
    const r = regWithTwoModels();
    // 历史 bug 遗留：store 里已有同 id 重复
    const edited = { ...r.models[0], modelName: 'deepseek-chat-edited' };
    const corrupt: LlmRegistry = {
      ...r,
      models: [...r.models, edited],
    };
    const next = mergeChannelModels(corrupt, corrupt.channels[0], corrupt.models);
    expect(next.models).toHaveLength(2);
    const ids = next.models.map((m) => m.id);
    expect(new Set(ids).size).toBe(ids.length);
  });
});

describe('插件路由候选', () => {
  it('修改模型、请求覆盖、协议或地址时须重新勾选，改显示名或暂时禁用时无需重选', () => {
    const r = regWithTwoModels();
    const [channel] = r.channels;
    const [first, second] = r.models;
    r.routingModelIds = [second.id, first.id];
    expect(mergeChannelModels(r, channel, [{ ...first, modelName: 'other' }, second]).routingModelIds)
      .toEqual([second.id]);
    expect(mergeChannelModels(r, channel, [{ ...first, extraBody: { model: 'other' } }, second]).routingModelIds)
      .toEqual([second.id]);
    expect(mergeChannelModels(r, { ...channel, apiProtocol: 'responses' }, r.models).routingModelIds).toEqual([]);
    expect(mergeChannelModels(r, { ...channel, baseUrl: 'https://other.invalid' }, r.models).routingModelIds).toEqual([]);
    expect(mergeChannelModels(r, { ...channel, name: '改名', enabled: false }, [
      { ...first, displayName: '别名', extraBody: { temperature: 0.5 } }, second,
    ]).routingModelIds).toEqual(r.routingModelIds);
    const legacy = { ...r, channels: [{ ...channel, apiProtocol: '' }] };
    expect(mergeChannelModels(legacy, channel, r.models).routingModelIds).toEqual(r.routingModelIds);
    const future = { ...r, channels: [{ ...channel, apiProtocol: 'another-protocol' }] };
    expect(mergeChannelModels(future, channel, r.models).routingModelIds).toEqual([]);
  });

  it('默认不授权，渠道调整保留次序，删除模型或渠道时只清理对应项', () => {
    const r = regWithTwoModels();
    expect(r.routingModelIds).toEqual([]);
    const other = createChannel('其他', 'https://other.invalid');
    const third = createModel(other.id, '同名模型');
    r.channels.push(other);
    r.models.push(third);
    const [first, second] = r.models;
    r.routingModelIds = [second.id, third.id, first.id];
    const disabled = mergeChannelModels(r, { ...r.channels[0], enabled: false }, [first, second]);
    expect(disabled.routingModelIds).toEqual(r.routingModelIds);
    expect(shiftChannel(disabled, other.id, -1).routingModelIds).toEqual(r.routingModelIds);
    expect(mergeChannelModels(disabled, r.channels[0], [second]).routingModelIds)
      .toEqual([second.id, third.id]);
    expect(removeModel(disabled, second.id).routingModelIds).toEqual([third.id, first.id]);
    expect(removeChannel(disabled, first.channelId).routingModelIds).toEqual([third.id]);
    expect(r.routingModelIds).toEqual([second.id, third.id, first.id]);
  });
});

describe('subagentModels cascade cleanup (子agent 候选随模型/渠道删除级联)', () => {
  function regWithChoices(): LlmRegistry {
    const r = regWithTwoModels();
    r.subagentModels = [
      { modelId: r.models[0].id, description: '小模型，适合搜索' },
      { modelId: r.models[1].id, description: '' },
    ];
    return r;
  }

  it('removeModel removes choices pointing at it, keeps the rest', () => {
    const r = regWithChoices();
    const next = removeModel(r, r.models[0].id);
    expect(next.subagentModels).toHaveLength(1);
    expect(next.subagentModels?.[0].modelId).toBe(r.models[1].id);
  });

  it('removeChannel cascades choices of that channel away', () => {
    const r = regWithChoices();
    const next = removeChannel(r, r.channels[0].id);
    expect(next.subagentModels).toHaveLength(0);
  });

  it('mergeChannelModels drops choices of models removed from the draft', () => {
    const r = regWithChoices();
    const ch = r.channels[0];
    // 草稿里只保留第二个模型（第一个被删）
    const next = mergeChannelModels(r, ch, [r.models[1]]);
    expect(next.subagentModels).toHaveLength(1);
    expect(next.subagentModels?.[0].modelId).toBe(r.models[1].id);
  });

  it('emptyRegistry defaults to an empty choice list (feature off)', () => {
    const r = emptyRegistry();
    expect(r.subagentModels).toEqual([]);
  });
});

describe('subagentModels cross-channel retention', () => {
  it('mergeChannelModels keeps choices pointing at models of OTHER channels', () => {
    const r = emptyRegistry();
    const chA = createChannel('A', 'https://a.example.com');
    const chB = createChannel('B', 'https://b.example.com');
    r.channels.push(chA, chB);
    const ma = createModel(chA.id, 'model-a');
    const mb = createModel(chB.id, 'model-b');
    r.models.push(ma, mb);
    r.subagentModels = [{ modelId: mb.id, description: 'B 渠道的候选' }];
    // 编辑 A 渠道（其模型 id 不变、内容替换），B 渠道的候选必须原样保留
    const next = mergeChannelModels(r, chA, [{ ...createModel(chA.id, 'model-a2'), id: ma.id }]);
    expect(next.subagentModels).toHaveLength(1);
    expect(next.subagentModels?.[0].modelId).toBe(mb.id);
  });
});

describe('shiftChannel — 渠道手动排序', () => {
  function regWith3(): LlmRegistry {
    const r = emptyRegistry();
    r.channels.push(
      createChannel('A', 'https://a'),
      createChannel('B', 'https://b'),
      createChannel('C', 'https://c'),
    );
    return r;
  }

  it('下移一位：中间项与下一项交换', () => {
    const r = regWith3();
    const [a, b, c] = r.channels;
    const next = shiftChannel(r, a.id, 1);
    expect(next.channels.map((x) => x.id)).toEqual([b.id, a.id, c.id]);
    // 原 registry 不被修改（不可变）
    expect(r.channels.map((x) => x.id)).toEqual([a.id, b.id, c.id]);
  });

  it('上移一位：中间项与上一项交换', () => {
    const r = regWith3();
    const [a, b, c] = r.channels;
    const next = shiftChannel(r, c.id, -1);
    expect(next.channels.map((x) => x.id)).toEqual([a.id, c.id, b.id]);
  });

  it('顶/底边界原样返回（同引用，不触发落盘）', () => {
    const r = regWith3();
    const [a, , c] = r.channels;
    expect(shiftChannel(r, a.id, -1)).toBe(r);
    expect(shiftChannel(r, c.id, 1)).toBe(r);
  });

  it('id 不存在时原样返回', () => {
    const r = regWith3();
    expect(shiftChannel(r, 'ghost', 1)).toBe(r);
  });

  it('排序不影响 slots / lastUsedModelId / models / subagentModels', () => {
    const r = regWith3();
    const [a, b] = r.channels;
    const m = createModel(a.id, 'm1');
    r.models.push(m);
    r.lastUsedModelId = m.id;
    r.slots.summarizerModelId = m.id;
    r.subagentModels = [{ modelId: m.id, description: 'd' }];
    const next = shiftChannel(r, b.id, -1);
    expect(next.lastUsedModelId).toBe(m.id);
    expect(next.slots.summarizerModelId).toBe(m.id);
    expect(next.models).toEqual(r.models);
    expect(next.subagentModels).toEqual(r.subagentModels);
  });
});

describe('渠道接口协议', () => {
  const channelWith = (apiProtocol?: string): ChannelConfig => ({
    id: 'c',
    name: 'n',
    baseUrl: 'https://x/v1',
    enabled: true,
    ...(apiProtocol === undefined ? {} : { apiProtocol }),
  });

  it('缺失、空串、不认识的取值都当 Chat Completions（与后端 from_config_value 同口径）', () => {
    expect(channelApiProtocol(undefined)).toBe(API_PROTOCOL_CHAT);
    expect(channelApiProtocol(channelWith())).toBe(API_PROTOCOL_CHAT);
    expect(channelApiProtocol(channelWith(''))).toBe(API_PROTOCOL_CHAT);
    // 别的设备用更新的版本写来的取值：不炸，当默认
    expect(channelApiProtocol(channelWith('anthropic-messages'))).toBe(API_PROTOCOL_CHAT);
    expect(channelApiProtocol(channelWith('chat-completions'))).toBe(API_PROTOCOL_CHAT);
    expect(channelApiProtocol(channelWith('responses'))).toBe(API_PROTOCOL_RESPONSES);
    // 后端 from_config_value 会 trim；前端必须同口径，否则编辑保存会静默改协议。
    expect(channelApiProtocol(channelWith(' responses '))).toBe(API_PROTOCOL_RESPONSES);
    expect(channelApiProtocol(channelWith(' chat-completions '))).toBe(API_PROTOCOL_CHAT);
  });

  it('新建渠道默认 Chat Completions', () => {
    expect(createChannel('DeepSeek', 'https://api.deepseek.com/v1').apiProtocol).toBe(
      API_PROTOCOL_CHAT,
    );
  });

  it('下拉两个协议各一项、取值与后端同值、都带一句「选了会怎样」', () => {
    expect(API_PROTOCOL_OPTIONS.map((o) => o.value)).toEqual([
      'chat-completions',
      'responses',
    ]);
    for (const option of API_PROTOCOL_OPTIONS) {
      expect(option.label).toBeTruthy();
      expect(option.hint).toBeTruthy();
    }
  });

  it('给人看的请求地址 = Base URL 去尾斜杠 + 协议路径', () => {
    expect(apiProtocolEndpoint('https://api.openai.com/v1/', 'responses')).toBe(
      'https://api.openai.com/v1/responses',
    );
    expect(apiProtocolEndpoint(' https://api.deepseek.com/v1// ', 'chat-completions')).toBe(
      'https://api.deepseek.com/v1/chat/completions',
    );
    // Base URL 还没填：只显示路径，不凭空拼出主机名
    expect(apiProtocolEndpoint('', 'responses')).toBe('/responses');
  });
});
