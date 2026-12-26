import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentConversation, StoredMessage } from '@/lib/types';
import { useConversationStore } from './conversationStore';
import { sessionConversationBindingManager as binding } from './sessionConversationBindingManager';
import { useSessionStore } from './sessionStore';
import { createDefaultStreamHandler } from './storeStreamAdapter';
import { useTaskStore } from './taskStore';

const api = vi.hoisted(() => ({
  agentListConversationsByConnection: vi.fn(),
  agentLoadActiveMessages: vi.fn(),
  agentLoadEarlierMessages: vi.fn(),
  agentLoadFullActiveMessages: vi.fn(),
  agentLoadPlansByConversation: vi.fn(),
}));
vi.mock('@/lib/tauri', () => api);
vi.mock('@/components/terminal/TerminalInstanceManager', () => ({ terminalInstanceManager: {} }));

const get = useConversationStore.getState;
const now = '2026-01-01T00:00:00Z';
function conversation(id: string, connectionId = 'host'): AgentConversation {
  return { id, title: id, connectionId, createdAt: now, updatedAt: now };
}
function stored(conversationId: string, id = conversationId): StoredMessage {
  return { id, conversationId, role: 'user', content: id, createdAt: now, timestamp: now };
}

beforeEach(() => {
  vi.resetAllMocks();
  api.agentLoadPlansByConversation.mockResolvedValue([]);
  useConversationStore.setState(useConversationStore.getInitialState());
  useTaskStore.setState(useTaskStore.getInitialState());
  useSessionStore.setState({
    ...useSessionStore.getInitialState(),
    sessions: {
      tab: { id: 'tab', status: 'connected', configId: 'host', connectionId: 'host', createdAt: now },
    },
    activeSessionId: 'tab',
  });
  api.agentListConversationsByConnection.mockResolvedValue([
    conversation('first'), conversation('cold'), conversation('empty'),
  ]);
  api.agentLoadActiveMessages.mockImplementation(async (id: string) => ({
    messages: id === 'empty' ? [] : [stored(id)],
    hasEarlier: id === 'cold',
    activeTruncated: id === 'cold',
  }));
});

describe('连接历史列表按需缓存消息', () => {
  it('首连只为当前对话加载正文，流式更新不再复制未打开的历史条目', async () => {
    const list = Array.from({ length: 2000 }, (_, i) => conversation(`item-${i}`));
    api.agentListConversationsByConnection.mockResolvedValue(list);
    const id = await binding.onSessionConnected('host', 'tab');
    expect(Object.keys(get().conversations)).toHaveLength(list.length);
    expect(api.agentLoadActiveMessages).toHaveBeenCalledTimes(1);
    expect(get().getCurrentMessages()[0].content).toBe(id);

    const stream = createDefaultStreamHandler();
    stream.updateMessages(id, (rows) => [
      ...rows, { id: 'answer', role: 'assistant', content: '收到', timestamp: now },
    ]);
    expect(Object.keys(get().messages)).toHaveLength(1);
    const cache = get().messages;
    await get().loadConnectionConversations('host');
    expect(get().messages).toBe(cache);
    expect(get().getCurrentMessages()[1].content).toBe('收到');
  });

  it('清空后再次收到连接成功回调只补读当前对话，未打开的对话不会获得空缓存', async () => {
    await binding.onSessionConnected('host', 'tab');
    get().clearMessages();
    expect(get().historyCoverage.first).toBe('unloaded');
    await binding.onSessionConnected('host', 'tab');
    expect(get().getCurrentMessages()[0].content).toBe('first');
    expect(get().historyCoverage.first).toBe('complete');
    expect(Object.keys(get().messages)).toEqual(['first']);
  });

  it('后台连接只绑定，切回后能打开未读对话、向前翻页，刷新保留已读空记录', async () => {
    useSessionStore.setState({ activeSessionId: null });
    await binding.onSessionConnected('host', 'tab');
    expect(api.agentLoadActiveMessages).not.toHaveBeenCalled();
    expect(get().messages).toEqual({});
    useSessionStore.setState({ activeSessionId: 'tab' });
    await get().syncActiveToSession('tab', 'host');
    expect(get().getCurrentMessages()[0].content).toBe('first');

    await binding.selectOrJumpToConversation('empty', 'tab');
    const empty = get().messages.empty;
    expect(empty).toEqual([]);
    expect(get().historyCoverage.empty).toBe('complete');
    useTaskStore.getState().markConversationUnreadCompleted('cold');
    await get().loadConnectionConversations('host', () => false);
    expect(get().messages.cold).toBeUndefined();
    expect(get().messages.empty).toBe(empty);
    expect(useTaskStore.getState().unreadCompletedConversations).toEqual(['cold']);
    await binding.selectOrJumpToConversation('cold', 'tab');
    expect(useTaskStore.getState().unreadCompletedConversations).toEqual([]);
    expect(get().historyCoverage.cold).toBe('partial');
    api.agentLoadEarlierMessages.mockResolvedValue({ messages: [stored('cold', 'old')], hasMore: false });
    await get().loadEarlierHistory('cold');
    expect(get().getCurrentMessages().map((m) => m.id)).toEqual(['old', 'cold']);
    expect(get().historyCoverage.cold).toBe('complete');
  });

  it('刷新期间首次追加的消息能接上库中历史，清理消失的对话不影响子对话与其他连接', async () => {
    await get().loadConnectionConversations('host');
    get().registerSubConversation('child', 'host', '子任务', 'task', '检查', 'cold');
    api.agentListConversationsByConnection.mockResolvedValueOnce([conversation('other', 'remote')]);
    await get().loadConnectionConversations('remote', () => false);
    await get().loadConversation('other');

    api.agentListConversationsByConnection.mockResolvedValueOnce([conversation('cold'), conversation('empty')]);
    const refresh = get().loadConnectionConversations('host', () => false);
    get().appendMessages('cold', [{ id: 'live', role: 'user', content: '继续', timestamp: now }]);
    const before = get().messages;
    await refresh;
    expect(before.first).toHaveLength(1);
    expect(get().messages.first).toBeUndefined();
    expect(get().messages.empty).toBeUndefined();
    expect(get().messages.cold).toBe(before.cold);
    expect(get().messages.child).toBe(before.child);
    expect(get().messages.other).toBe(before.other);
    api.agentLoadFullActiveMessages.mockResolvedValue({ messages: [stored('cold')], hasEarlier: false });
    await get().prepareHistorySnapshot('cold');
    expect(get().messages.cold.map((m) => m.id)).toEqual(['cold', 'live']);
    get().clearConnectionConversations('host');
    expect(Object.keys(get().messages)).toEqual(['other']);
  });
});
