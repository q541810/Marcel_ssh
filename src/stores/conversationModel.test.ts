import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useConversationStore } from './conversationStore';
import { useSettingsStore } from './settingsStore';
import { useTaskStore } from './taskStore';
import { useSessionStore } from './sessionStore';
import { sessionConversationBindingManager as bindings } from './sessionConversationBindingManager';
import { effectiveModelId } from '@/lib/llmRegistry';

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
