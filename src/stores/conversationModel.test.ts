import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createMainConversation } from './conversationModels';
import type { LlmRegistry } from '@/lib/types';
import { useConversationStore } from './conversationStore';
import { useSettingsStore } from './settingsStore';
import { useTaskStore } from './taskStore';
import { useSessionStore } from './sessionStore';
import { sessionConversationBindingManager as bindings } from './sessionConversationBindingManager';
import { effectiveModelId, pluginChannelUrl } from '@/lib/llmRegistry';

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));

const {
  agentListConversationsByConnection,
  agentLoadActiveMessages,
  agentLoadPlansByConversation,
  agentGetSessionEffort,
  agentSetSessionModel,
  agentStartTask,
  agentCreateConversation,
} = vi.hoisted(() => ({
  agentListConversationsByConnection: vi.fn(),
  agentLoadActiveMessages: vi.fn(),
  agentLoadPlansByConversation: vi.fn(),
  agentGetSessionEffort: vi.fn(),
  agentSetSessionModel: vi.fn(),
  agentStartTask: vi.fn(),
  agentCreateConversation: vi.fn(),
}));

vi.mock('@/lib/tauri', () => ({
  agentListConversationsByConnection,
  agentLoadActiveMessages,
  agentLoadPlansByConversation,
  agentGetSessionEffort,
  agentSetSessionModel,
  agentStartTask,
  agentCreateConversation,
  agentDeleteConversation: vi.fn(async () => {}),
}));

vi.mock('./agentStreamManager', () => ({
  attachStreamListener: vi.fn(),
  attachPlanListener: vi.fn(),
  cleanupTaskListeners: vi.fn(),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

function conversation(id: string, modelId: string | null = null) {
  return {
    id,
    connectionId: 'conn-1',
    title: id,
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    modelId,
    reasoningEffort: null,
  };
}

function setupTwoModels() {
  const base = useSettingsStore.getInitialState().settings.llmRegistry;
  const model = {
    id: 'model-1',
    channelId: 'ch-1',
    modelName: 'model-1',
    displayName: '',
    vision: false,
    contextWindow: 0,
    extraBody: null,
    reasoningEfforts: [],
  };
  const update = vi.fn(async (patch: { llmRegistry?: typeof base }) => {
    if (patch.llmRegistry) {
      useSettingsStore.setState((state) => ({
        settings: { ...state.settings, llmRegistry: patch.llmRegistry! },
      }));
    }
  });
  useSettingsStore.setState({
    loaded: true,
    channelCredentialVersions: { 'ch-1': 1 },
    update,
    settings: {
      ...useSettingsStore.getInitialState().settings,
      llmRegistry: {
        ...base,
        channels: [{ id: 'ch-1', name: 'Channel', baseUrl: '', enabled: true }],
        models: [model, { ...model, id: 'model-2' }],
        lastUsedModelId: 'model-1',
      },
    },
  });
}

describe('conversation model isolation', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    setupTwoModels();
    agentLoadActiveMessages.mockResolvedValue({ messages: [], hasEarlier: false, checkpointId: null });
    agentLoadPlansByConversation.mockResolvedValue([]);
    agentSetSessionModel.mockResolvedValue(undefined);
    agentGetSessionEffort.mockResolvedValue(null);
    useTaskStore.setState({ tasks: {}, activeTaskId: null, compacting: {} });
    useSessionStore.setState({ sessions: {}, activeSessionId: null });
    useConversationStore.setState({
      conversations: { a: conversation('a'), b: conversation('b') },
      messages: { a: [], b: [] },
      historyCoverage: { a: 'complete', b: 'complete' },
      activeConversationId: 'a',
      activeConversationByConnection: { 'conn-1': 'a' },
      activeConversationBySession: {},
    });
  });

  describe('新建对话模块', () => {
    function patchRegistry(patch: Partial<LlmRegistry>) {
      useSettingsStore.setState(({ settings }) => ({
        settings: { ...settings, llmRegistry: { ...settings.llmRegistry, ...patch } },
      }));
    }

    beforeEach(() => {
      vi.stubGlobal('window', { __TAURI_INTERNALS__: {} });
      invoke.mockReset().mockResolvedValue({ candidate: 1 });
      agentCreateConversation.mockResolvedValue('new');
      const { models, channels } = useSettingsStore.getState().settings.llmRegistry;
      patchRegistry({
        channels: [{ ...channels[0], baseUrl: 'https://private.invalid' }, { ...channels[0], id: 'off', enabled: false }],
        models: [models[0], { ...models[1], vision: true }, { ...models[0], id: 'unapproved' },
          { ...models[0], id: 'disabled', channelId: 'off' }, { ...models[0], id: 'model-3' }],
        routingModelIds: ['deleted', 'model-1', 'disabled', 'model-2', 'model-2', 'model-3'],
      });
    });
    afterEach(() => { vi.unstubAllGlobals(); });

    it.each(['manual', 'send', 'replace'])('入口 %s 只传已授权且可用的视觉标记，结果只写新对话', async (entry) => {
      const store = useConversationStore.getState();
      const previous = useSettingsStore.getState().settings.llmRegistry;
      if (entry === 'manual') {
        agentListConversationsByConnection.mockImplementationOnce(async () =>
          Object.values(useConversationStore.getState().conversations));
        await store.newConversation('tab', 'private');
      } else if (entry === 'send') await store.ensureConversation('tab', 'private', '私密标题');
      else {
        const result = await bindings.prepareReplacementAfterRemoval('tab', 'private', () => true);
        expect(result?.conversation.modelId).toBe('model-2');
      }
      expect(invoke).toHaveBeenCalledOnce();
      expect(invoke).toHaveBeenCalledWith('plugin_module_call', {
        id: 'marcel.conversation.model', requestId: expect.any(String),
        arguments: { candidates: [{ vision: false }, { vision: true }, { vision: false }] },
      });
      expect(agentCreateConversation).toHaveBeenCalledWith('tab', entry === 'send' ? '私密标题' : undefined, 'model-2');
      if (entry !== 'replace') expect(useConversationStore.getState().conversations.new.modelId).toBe('model-2');
      expect(useConversationStore.getState().conversations.a.modelId).toBeNull();
      expect(useSettingsStore.getState().settings.llmRegistry).toBe(previous);
      expect(useSettingsStore.getState().update).not.toHaveBeenCalled();
    });

    it('只有默认模型也走模块；没有模型时不请求，保留原始空模型语义', async () => {
      patchRegistry({ routingModelIds: [] });
      invoke.mockResolvedValueOnce({ candidate: 0 });
      await expect(createMainConversation('tab', 'conn')).resolves.toMatchObject({ modelId: 'model-1' });
      expect(invoke.mock.calls[0][1].arguments).toEqual({ candidates: [{ vision: false }] });
      patchRegistry({ models: [] });
      await expect(createMainConversation('tab', 'conn')).resolves.toMatchObject({ modelId: null });
      expect(invoke).toHaveBeenCalledOnce();
    });

    it('最近选择尚未落盘或落盘失败时仍是 0 号，不重复列入额外候选', async () => {
      const store = useConversationStore.getState();
      let fail!: (err: unknown) => void;
      vi.mocked(useSettingsStore.getState().update).mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }));
      invoke.mockResolvedValue({ candidate: 0 });
      const change = store.setConversationModel('b', 'model-2');
      await vi.waitFor(() => expect(useSettingsStore.getState().update).toHaveBeenCalledOnce());
      try {
        await expect(createMainConversation('tab', 'conn')).resolves.toMatchObject({ modelId: 'model-2' });
        expect(invoke.mock.calls[0][1].arguments).toEqual({ candidates: [{ vision: true }, { vision: false }, { vision: false }] });
      } finally {
        fail(new Error('只读'));
        await change;
      }
      try {
        await expect(createMainConversation('tab', 'conn')).resolves.toMatchObject({ modelId: 'model-2' });
      } finally {
        await store.setConversationModel('b', 'model-1');
      }
    });

    it.each([null, -1, 1.5, 3, '1'])('非法序号 %s 不能触发创建，也不回退到默认模型', async (candidate) => {
      invoke.mockResolvedValueOnce({ candidate });
      await expect(createMainConversation('tab', 'conn')).rejects.toThrow('候选序号无效');
      expect(agentCreateConversation).not.toHaveBeenCalled();
    });

    it('插件渠道缺授权时排除；选中后供应商换版也不能按旧序号创建', async () => {
      const { models, channels } = useSettingsStore.getState().settings.llmRegistry;
      patchRegistry({
        channels: [...channels, { id: 'provider', name: '插件', apiProtocol: 'plugin',
          baseUrl: pluginChannelUrl('example.provider'), enabled: true }],
        models: models.map((m) => m.id === 'model-2' ? { ...m, channelId: 'provider' } : m),
      });
      const plugin = {
        manifest: { id: 'example.provider', name: '插件', modelProvider: { auth: 'none' },
          permissions: { required: ['model.provider'] } },
        enabled: true, grants: ['model.provider'], revision: 'v1',
      };
      invoke.mockResolvedValueOnce([{ ...plugin, grants: [] }]).mockResolvedValueOnce({ candidate: 1 });
      await expect(createMainConversation('tab', 'conn')).resolves.toMatchObject({ modelId: 'model-3' });
      expect(invoke.mock.calls[1][1].arguments).toEqual({ candidates: [{ vision: false }, { vision: false }] });
      invoke.mockResolvedValueOnce([plugin]).mockResolvedValueOnce({ candidate: 1 })
        .mockResolvedValueOnce([{ ...plugin, revision: 'v2' }]);
      await expect(createMainConversation('tab', 'conn')).rejects.toThrow('模型供应商已变化');
      expect(agentCreateConversation).toHaveBeenCalledOnce();
    });

    it('IPC 失败向调用方保留宿主提示，不创建、不改当前绑定且允许重试', async () => {
      invoke.mockRejectedValueOnce({ kind: 'PluginConflict', message: '授权已变化' });
      await expect(useConversationStore.getState().newConversation('tab', 'conn')).rejects.toThrow('授权已变化');
      expect(useConversationStore.getState().activeConversationId).toBe('a');
      expect(agentCreateConversation).not.toHaveBeenCalled();
      await expect(createMainConversation('tab', 'conn')).resolves.toMatchObject({ modelId: 'model-2' });
    });

    it.each(['remove', 'revoke', 'target', 'url', 'protocol', 'override', 'default', 'disable', 'credentials'])('选模期间 %s，撤销本次请求并拒绝迟到结果', async (change) => {
      let finish!: (value: unknown) => void;
      invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
      const pending = createMainConversation('tab', 'conn');
      const { requestId } = invoke.mock.calls[0][1];
      const { models, channels } = useSettingsStore.getState().settings.llmRegistry;
      if (change === 'remove') patchRegistry({ models: models.filter((m) => m.id !== 'model-2') });
      if (change === 'revoke') patchRegistry({ routingModelIds: ['model-3'] });
      if (change === 'target') patchRegistry({ models: models.map((m) => ({ ...m, modelName: 'replaced' })) });
      if (change === 'override') patchRegistry({ models: models.map((m) => ({ ...m, extraBody: { model: 'x' } })) });
      if (change === 'url') patchRegistry({ channels: channels.map((c) => ({ ...c, baseUrl: 'https://other.invalid' })) });
      if (change === 'protocol') patchRegistry({ channels: channels.map((c) => ({ ...c, apiProtocol: 'responses' })) });
      if (change === 'disable') patchRegistry({ channels: channels.map((c) => ({ ...c, enabled: false })) });
      if (change === 'default') patchRegistry({ lastUsedModelId: 'model-2' });
      if (change === 'credentials') useSettingsStore.setState({ channelCredentialVersions: { 'ch-1': 2 } });
      finish({ candidate: 1 });
      await expect(pending).rejects.toThrow('可选模型已变化');
      expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId });
      expect(agentCreateConversation).not.toHaveBeenCalled();
    });

    function twoTabs() {
      const session = { configId: 'conn-1', connectionId: 'host', status: 'connected' as const, createdAt: '' };
      useSessionStore.setState({
        activeSessionId: 'first',
        sessions: { first: { ...session, id: 'first' }, second: { ...session, id: 'second' } },
      });
      useConversationStore.setState({ activeConversationBySession: { first: 'a', second: 'b' } });
      agentListConversationsByConnection.mockImplementation(async () =>
        Object.values(useConversationStore.getState().conversations));
      return useConversationStore.getState();
    }

    it.each(['手动新建', '首次发送', '首次连接'])('%s选模期间切换标签，原标签仍绑定自己的新对话，当前标签不受影响', async (entry) => {
      const store = twoTabs();
      if (entry !== '手动新建') {
        useConversationStore.setState({
          activeConversationId: null, activeConversationBySession: { second: 'b' },
          conversations: { b: conversation('b') },
        });
      }
      let finish!: (value: unknown) => void;
      invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
      const pending = entry === '手动新建' ? store.newConversation('first', 'conn-1')
        : entry === '首次发送' ? useTaskStore.getState().startTask('first', '原始输入', 'conn-1')
          : bindings.onSessionConnected('conn-1', 'first');
      await vi.waitFor(() => expect(invoke).toHaveBeenCalledOnce());
      useSessionStore.setState({ activeSessionId: 'second' });
      await store.syncActiveToConnection('conn-1', 'second');
      useSettingsStore.setState({ channelCredentialVersions: { 'ch-1': 1, off: 2 } });
      finish({ candidate: 1 });
      const id = await pending;
      if (entry === '首次发送') {
        expect(useTaskStore.getState().tasks[id].conversationId).toBe('new');
        expect(useTaskStore.getState().activeTaskId).toBeNull();
        expect(agentStartTask.mock.calls[0][3]).toBe('new');
        expect(agentStartTask.mock.calls[0][6]).toBe('model-2');
      } else expect(id).toBe('new');
      expect(useConversationStore.getState()).toMatchObject({
        activeConversationId: 'b', activeConversationBySession: { first: 'new', second: 'b' },
        activeConversationByConnection: { 'conn-1': 'b' }, conversations: { new: { modelId: 'model-2' } },
      });
    });

    it.each(['选模', '建库'])('%s期间选择另一条历史，旧结果不抢当前绑定和焦点', async (stage) => {
      const store = twoTabs();
      useConversationStore.setState({ activeConversationBySession: { first: 'a' } });
      let finish!: (value: unknown) => void;
      const gate = new Promise((resolve) => { finish = resolve; });
      const delayed = stage === '选模' ? invoke : agentCreateConversation;
      delayed.mockReturnValueOnce(gate);
      const pending = store.newConversation('first', 'conn-1');
      await vi.waitFor(() => expect(delayed).toHaveBeenCalledOnce());
      await bindings.selectOrJumpToConversation('b', 'first');
      finish(stage === '选模' ? { candidate: 1 } : 'new');
      await pending;
      expect(agentCreateConversation).toHaveBeenCalledTimes(stage === '选模' ? 0 : 1);
      expect(useConversationStore.getState()).toMatchObject({
        activeConversationId: 'b', activeConversationBySession: { first: 'b' },
        activeConversationByConnection: { 'conn-1': 'b' },
      });
    });

    it('首次发送在选模期间改选历史，不建库、不把消息发送到后来选择的对话', async () => {
      const store = twoTabs();
      useConversationStore.setState({
        conversations: { b: conversation('b') }, activeConversationId: null,
        activeConversationBySession: { second: 'b' },
      });
      let finish!: (value: unknown) => void;
      invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
      const pending = useTaskStore.getState().startTask('first', '原始输入', 'conn-1');
      await vi.waitFor(() => expect(invoke).toHaveBeenCalledOnce());
      useConversationStore.setState(({ conversations }) => ({ conversations: { ...conversations, a: conversation('a') } }));
      await store.switchConversation('a', 'first');
      finish({ candidate: 0 });
      await expect(pending).rejects.toThrow('对话已切换');
      expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId: invoke.mock.calls[0][1].requestId });
      expect(agentCreateConversation).not.toHaveBeenCalled();
      expect(agentStartTask).not.toHaveBeenCalled();
      expect(useConversationStore.getState().activeConversationBySession.first).toBe('a');
    });

    it('已发出建库后原标签关闭，旧回执不能恢复绑定或抢焦点', async () => {
      const store = twoTabs();
      let finish!: (id: string) => void;
      agentCreateConversation.mockReturnValueOnce(new Promise<string>((resolve) => { finish = resolve; }));
      const pending = store.newConversation('first', 'conn-1');
      await vi.waitFor(() => expect(agentCreateConversation).toHaveBeenCalledOnce());
      useSessionStore.setState(({ sessions }) => ({ sessions: { second: sessions.second }, activeSessionId: 'second' }));
      store.unbindSessionConversation('first');
      await store.syncActiveToConnection('conn-1', 'second');
      finish('new');
      await pending;
      expect(useConversationStore.getState().activeConversationId).toBe('b');
      expect(useConversationStore.getState().activeConversationBySession).toEqual({ second: 'b' });
      expect(agentListConversationsByConnection).not.toHaveBeenCalled();
    });

    it('手动新建胜过先前尚在加载的历史，重复点击不作废首次新建', async () => {
      const store = twoTabs();
      useConversationStore.setState({ activeConversationBySession: { first: 'a' } });
      let loaded!: (value: unknown) => void;
      agentLoadActiveMessages.mockReturnValueOnce(new Promise((resolve) => { loaded = resolve; }));
      const history = store.switchConversation('b', 'first');
      const pending = store.newConversation('first', 'conn-1');
      await expect(store.newConversation('first', 'conn-1')).rejects.toThrow('正在新建对话');
      await pending;
      loaded({ messages: [] });
      await history;
      expect(agentCreateConversation).toHaveBeenCalledOnce();
      expect(useConversationStore.getState()).toMatchObject({
        activeConversationId: 'new', activeConversationBySession: { first: 'new' },
      });
    });

    it.each(['删除补位', '首次连接'])('%s正在选模时仍可手动新建，迟到的分配不建库', async (entry) => {
      const store = twoTabs();
      if (entry === '首次连接') {
        useConversationStore.setState({
          conversations: { b: conversation('b') }, activeConversationId: null,
          activeConversationBySession: { second: 'b' },
        });
      }
      let finish!: (value: unknown) => void;
      invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
      const allocating = entry === '删除补位' ? store.deleteConversation('a') : bindings.onSessionConnected('conn-1', 'first');
      await vi.waitFor(() => expect(invoke).toHaveBeenCalledOnce());
      try {
        await store.newConversation('first', 'conn-1');
      } finally {
        finish({ candidate: 0 });
        await allocating;
      }
      expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId: invoke.mock.calls[0][1].requestId });
      expect(agentCreateConversation.mock.calls).toEqual([['first', undefined, 'model-2']]);
      expect(useConversationStore.getState()).toMatchObject({
        activeConversationId: 'new', activeConversationBySession: { first: 'new', second: 'b' },
      });
    });

    it('同一标签不重复提交，不同标签独立；原连接重连后不能消费旧结果', async () => {
      const session = { id: 'one', configId: 'conn', connectionId: 'local', status: 'connected' as const, createdAt: '' };
      useSessionStore.setState({ sessions: { one: session } });
      let finish!: (value: unknown) => void;
      invoke.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
      const first = createMainConversation('one', 'conn');
      await expect(createMainConversation('one', 'conn')).rejects.toThrow('正在新建对话');
      await createMainConversation('two', 'conn');
      useSessionStore.setState({ sessions: { one: { ...session, connectionEpoch: 2 } } });
      finish({ candidate: 1 });
      await expect(first).rejects.toThrow('连接已变化');
      expect(agentCreateConversation.mock.calls).toEqual([['two', undefined, 'model-2']]);
    });
  });

  it('A 直接使用默认模型，B 改模型后切回 A，显示和再次发送都保留 A 的模型', async () => {
    const store = useConversationStore.getState();
    const shownModel = () => effectiveModelId(
      useSettingsStore.getState().settings.llmRegistry,
      useConversationStore.getState().conversations.a.modelId,
    );
    expect(shownModel()).toBe('model-1');
    await useTaskStore.getState().startTask('tab', '第一轮', 'conn-1');
    useTaskStore.setState({ tasks: {}, activeTaskId: null });
    await store.switchConversation('b', 'tab');
    await store.setConversationModel('b', 'model-2');
    await store.switchConversation('a', 'tab');

    expect(useSettingsStore.getState().settings.llmRegistry.lastUsedModelId).toBe('model-2');
    expect(shownModel()).toBe('model-1');
    await useTaskStore.getState().startTask('tab', '第二轮', 'conn-1');
    expect(agentStartTask.mock.calls[1][6]).toBe('model-1');
  });

  it('切换 SSH 标签时保留未发消息的 A，新建 C 继承 B，之后 B 再切换也不影响 C', async () => {
    useConversationStore.setState({ activeConversationBySession: { first: 'a', second: 'b' } });
    const store = useConversationStore.getState();
    await store.syncActiveToSession('second', 'conn-1');
    await store.setConversationModel('b', 'model-2');
    await store.syncActiveToSession('first', 'conn-1');
    expect(useConversationStore.getState().activeConversationId).toBe('a');
    expect(useConversationStore.getState().conversations.a.modelId).toBe('model-1');

    agentCreateConversation.mockResolvedValueOnce('c');
    agentListConversationsByConnection.mockImplementationOnce(async () =>
      Object.values(useConversationStore.getState().conversations));
    await store.newConversation('third', 'conn-1');
    expect(agentCreateConversation).toHaveBeenCalledWith('third', undefined, 'model-2');
    await store.setConversationModel('b', 'model-1');
    expect(useConversationStore.getState().conversations.c.modelId).toBe('model-2');
    expect(agentSetSessionModel.mock.calls).toEqual([['b', 'model-2'], ['b', 'model-1']]);
  });

  it.each([true, false])('桌面面板先于连接回调恢复时，同一服务器的两个标签仍各用各的模型（有空闲历史 %s）', async (free) => {
    const session = { configId: 'conn-1', connectionId: 'host', status: 'connected' as const, createdAt: '' };
    useSessionStore.setState({
      sessions: { first: { ...session, id: 'first' }, second: { ...session, id: 'second' } },
      activeSessionId: 'second',
    });
    useConversationStore.setState({
      activeConversationBySession: { first: 'a' },
      conversations: { a: conversation('a', 'model-1'), ...(free ? { b: conversation('b', 'model-1') } : {}) },
    });
    agentListConversationsByConnection.mockImplementation(async () =>
      Object.values(useConversationStore.getState().conversations));
    agentCreateConversation.mockResolvedValue('b');
    const store = useConversationStore.getState();
    // 临时标签和正式标签都可能先触发 AgentPanel 的 effect，之后才收到连接成功。
    await store.syncActiveToConnection('conn-1', 'opening');
    await store.syncActiveToConnection('conn-1', 'second');
    await bindings.onSessionConnected('conn-1', 'second');
    const active = useConversationStore.getState().activeConversationId!;
    await store.setConversationModel(active, 'model-2');
    useSessionStore.setState({ activeSessionId: 'first' });
    await store.syncActiveToConnection('conn-1', 'first');
    expect(useConversationStore.getState().activeConversationBySession).toEqual({ first: 'a', second: 'b' });
    expect(agentCreateConversation).toHaveBeenCalledTimes(free ? 0 : 1);
    expect(agentSetSessionModel).toHaveBeenCalledWith('b', 'model-2');
    expect(useConversationStore.getState().conversations.a.modelId).toBe('model-1');
    expect(useConversationStore.getState().activeConversationId).toBe('a');
  });

  it('保存最近选择失败，新建仍继承当前模型；改回已保存的模型后不再沿用失败值', async () => {
    const store = useConversationStore.getState();
    vi.mocked(useSettingsStore.getState().update).mockRejectedValueOnce({ kind: 'Io', message: '只读' });
    await store.setConversationModel('b', 'model-2');
    expect(useSettingsStore.getState().settings.llmRegistry.lastUsedModelId).toBe('model-1');
    expect(useConversationStore.getState().conversations.b.modelId).toBe('model-2');
    agentCreateConversation.mockResolvedValueOnce('c');
    await store.ensureConversation('third', 'conn-2', '新对话');
    expect(agentCreateConversation).toHaveBeenLastCalledWith('third', '新对话', 'model-2');
    await store.setConversationModel('b', 'model-1');
    agentCreateConversation.mockResolvedValueOnce('d');
    await store.ensureConversation('fourth', 'conn-3', '再建一条');
    expect(agentCreateConversation).toHaveBeenLastCalledWith('fourth', '再建一条', 'model-1');
    expect(useConversationStore.getState().conversations.c.modelId).toBe('model-2');
  });

  it('先前的保存迟到且失败时，仍按最后一次点选新建，不弹过期提示', async () => {
    const store = useConversationStore.getState();
    const warn = vi.fn();
    let fail!: () => void;
    const update = vi.mocked(useSettingsStore.getState().update);
    update.mockReturnValueOnce(new Promise<void>((_, reject) => {
      fail = () => reject({ kind: 'Io', message: '只读' });
    }));
    const first = store.setConversationModel('a', 'model-2', warn);
    await vi.waitFor(() => expect(update).toHaveBeenCalledOnce());
    const second = store.setConversationModel('b', 'model-1', warn);
    fail();
    await Promise.all([first, second]);
    expect(warn).not.toHaveBeenCalled();
    agentCreateConversation.mockResolvedValueOnce('c');
    await store.ensureConversation('third', 'conn-2', '新对话');
    expect(agentCreateConversation).toHaveBeenLastCalledWith('third', '新对话', 'model-1');
    expect(useConversationStore.getState().conversations.a.modelId).toBe('model-2');
  });

  it('组合切换只修改当前对话，写入期间和完成后新建仍沿用手选模型', async () => {
    let finish!: () => void;
    agentSetSessionModel.mockReturnValueOnce(new Promise<void>((resolve) => { finish = resolve; }));
    agentGetSessionEffort.mockResolvedValueOnce('high');
    agentCreateConversation.mockResolvedValueOnce('c').mockResolvedValueOnce('d');
    const store = useConversationStore.getState();
    const change = store.setConversationModel('b', 'model-2', undefined, 'conversationOnly');
    try {
      await store.ensureConversation('third', 'conn-2', '切换中');
    } finally {
      finish();
      await change;
    }
    await store.ensureConversation('fourth', 'conn-3', '切换后');
    expect(agentCreateConversation.mock.calls).toEqual([
      ['third', '切换中', 'model-1'], ['fourth', '切换后', 'model-1'],
    ]);
    expect(agentSetSessionModel).toHaveBeenCalledWith('b', 'model-2');
    expect(useConversationStore.getState().conversations.b).toMatchObject({ modelId: 'model-2', reasoningEffort: 'high' });
    expect(useConversationStore.getState().conversations.a.modelId).toBeNull();
    expect(useSettingsStore.getState().update).not.toHaveBeenCalled();
    await store.setConversationModel('b', 'model-2');
    expect(useSettingsStore.getState().settings.llmRegistry.lastUsedModelId).toBe('model-2');
  });

  it('最近选择还在保存时，首次发送自动创建的对话也继承最新模型', async () => {
    let finish!: () => void;
    const pending = new Promise<void>((resolve) => { finish = resolve; });
    const update = vi.fn(() => pending);
    useSettingsStore.setState({ update });
    const store = useConversationStore.getState();
    const change = store.setConversationModel('b', 'model-2');
    await vi.waitFor(() => expect(update).toHaveBeenCalledOnce());
    agentCreateConversation.mockResolvedValueOnce('c');
    try {
      await store.ensureConversation('third', 'conn-2', '新对话');
      expect(agentCreateConversation).toHaveBeenCalledWith('third', '新对话', 'model-2');
      expect(useConversationStore.getState().conversations.c.modelId).toBe('model-2');
    } finally {
      finish();
      await change;
    }
  });

  it('同一对话快速换回原模型，慢返回的旧思考档位不能把模型和档位一起改回去', async () => {
    let finish!: (effort: string) => void;
    agentGetSessionEffort.mockReturnValueOnce(new Promise<string>((resolve) => { finish = resolve; }));
    agentGetSessionEffort.mockResolvedValueOnce('low');
    const store = useConversationStore.getState();
    const first = store.setConversationModel('a', 'model-2');
    await vi.waitFor(() => expect(agentGetSessionEffort).toHaveBeenCalledOnce());
    await store.setConversationModel('a', 'model-1');
    finish('high');
    await first;
    expect(useConversationStore.getState().conversations.a).toMatchObject({
      modelId: 'model-1', reasoningEffort: 'low',
    });
    expect(useSettingsStore.getState().settings.llmRegistry.lastUsedModelId).toBe('model-1');
  });

  it('切换模型后直接发送，思考档位还在读取也会把消息交给新模型', async () => {
    useConversationStore.setState({ conversations: { a: conversation('a', 'model-1') } });
    let finish!: (effort: string) => void;
    agentGetSessionEffort.mockReturnValueOnce(new Promise<string>((resolve) => { finish = resolve; }));
    const change = useConversationStore.getState().setConversationModel('a', 'model-2');
    await vi.waitFor(() => expect(agentGetSessionEffort).toHaveBeenCalledOnce());
    try {
      await useTaskStore.getState().startTask('tab', '换完立即发', 'conn-1');
      expect(agentStartTask.mock.calls[0][6]).toBe('model-2');
    } finally {
      finish('high');
      await change;
    }
  });

  it('keeps each conversation model when switching A → B → A', async () => {
    const store = useConversationStore.getState();
    await store.setConversationModel('a', 'model-1');
    await store.switchConversation('b');
    await store.setConversationModel('b', 'model-2');
    await store.switchConversation('a');

    expect(useConversationStore.getState().conversations.a.modelId).toBe('model-1');
    expect(useConversationStore.getState().conversations.b.modelId).toBe('model-2');
  });

  it('keeps A on its selected model after B switches to another model while a stale list was loading', async () => {
    let finishList = (_value: ReturnType<typeof conversation>[]) => {};
    agentListConversationsByConnection.mockReturnValueOnce(new Promise((resolve) => {
      finishList = resolve;
    }));

    const refresh = useConversationStore.getState().loadConnectionConversations('conn-1');
    await useConversationStore.getState().setConversationModel('a', 'model-1');
    finishList([conversation('a'), conversation('b')]);
    await refresh;

    await useConversationStore.getState().switchConversation('b');
    expect(useConversationStore.getState().conversations.b.modelId).toBeNull();
    await useConversationStore.getState().setConversationModel('b', 'model-2');
    await useConversationStore.getState().switchConversation('a');

    expect(useSettingsStore.getState().settings.llmRegistry.lastUsedModelId).toBe('model-2');
    expect(useConversationStore.getState().conversations.a.modelId).toBe('model-1');
  });

  it('still applies backend model changes when no local model changed during loading', async () => {
    agentListConversationsByConnection.mockResolvedValueOnce([
      conversation('a', 'model-2'),
      conversation('b'),
    ]);

    await useConversationStore.getState().loadConnectionConversations('conn-1');

    expect(useConversationStore.getState().conversations.a.modelId).toBe('model-2');
  });

  it('keeps an explicit clear when a stale list returns the previous model', async () => {
    useConversationStore.setState((state) => ({
      conversations: {
        ...state.conversations,
        a: { ...state.conversations.a, modelId: 'model-1' },
      },
    }));
    let finishList = (_value: ReturnType<typeof conversation>[]) => {};
    agentListConversationsByConnection.mockReturnValueOnce(new Promise((resolve) => {
      finishList = resolve;
    }));

    const refresh = useConversationStore.getState().loadConnectionConversations('conn-1');
    await useConversationStore.getState().setConversationModel('a', null);
    finishList([conversation('a', 'model-1'), conversation('b')]);
    await refresh;

    expect(useConversationStore.getState().conversations.a.modelId).toBeNull();
  });
});
