import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useConversationStore } from './conversationStore';
import { useSettingsStore } from './settingsStore';

const {
  agentListConversationsByConnection,
  agentLoadActiveMessages,
  agentLoadPlansByConversation,
  agentGetSessionEffort,
  agentSetSessionModel,
} = vi.hoisted(() => ({
  agentListConversationsByConnection: vi.fn(),
  agentLoadActiveMessages: vi.fn(),
  agentLoadPlansByConversation: vi.fn(),
  agentGetSessionEffort: vi.fn(),
  agentSetSessionModel: vi.fn(),
}));

vi.mock('@/lib/tauri', () => ({
  agentListConversationsByConnection,
  agentLoadActiveMessages,
  agentLoadPlansByConversation,
  agentGetSessionEffort,
  agentSetSessionModel,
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
    useConversationStore.setState({
      conversations: { a: conversation('a'), b: conversation('b') },
      messages: { a: [], b: [] },
      activeConversationId: 'a',
      activeConversationByConnection: { 'conn-1': 'a' },
      activeConversationBySession: {},
    });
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
