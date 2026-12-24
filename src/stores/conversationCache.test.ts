import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentMessage, StoredMessage } from '@/lib/types';
import { MESSAGE_PAGE_SIZE } from '@/lib/messagePaging';
import { initConversationCache } from './conversationCache';
import { useConversationStore } from './conversationStore';
import { useTaskStore } from './taskStore';
import { mapJob, useJobStore } from './jobStore';
import { useAgentQueueStore } from './agentQueueStore';
import { draftKeyFor, resetAgentDrafts, useAgentDraftStore } from './agentDraftStore';
import { storedMessageToAgentMessage } from './messageConversion';
import { useSessionStore } from './sessionStore';
import { sessionConversationBindingManager } from './sessionConversationBindingManager';
import { cleanupStreamState, handleCompactionDone, handleCompactionStart } from './agentStreamHandlers';
import { createDefaultStreamHandler } from './storeStreamAdapter';

const api = vi.hoisted(() => ({
  agentListConversationsByConnection: vi.fn(),
  agentStartTask: vi.fn<typeof import('@/lib/tauri').agentStartTask>(),
  agentCompactConversation: vi.fn<typeof import('@/lib/tauri').agentCompactConversation>(),
  agentLoadActiveMessages: vi.fn(),
  agentLoadFullActiveMessages: vi.fn(),
  agentLoadEarlierMessages: vi.fn(),
  agentTruncateConversation: vi.fn(),
  agentLoadPlansByConversation: vi.fn(async () => []),
}));
vi.mock('@/lib/tauri', () => api);
vi.mock('@/components/terminal/TerminalInstanceManager', () => ({ terminalInstanceManager: {} }));
vi.mock('./agentStreamManager', () => ({
  attachStreamListener: vi.fn(),
  attachPlanListener: vi.fn(),
  cleanupTaskListeners: vi.fn(),
}));

const now = '2026-01-01T00:00:00Z';
const get = useConversationStore.getState;
const tick = () => vi.advanceTimersByTime(60_000);
let detach: () => void;

function history(id: string, count: number): StoredMessage[] {
  return Array.from({ length: count }, (_, i) => ({
    id: id + '-' + i, conversationId: id, role: 'user', content: '消息' + i,
    createdAt: now, timestamp: now,
  }));
}

function seed(id: string, count = 1, parentConversationId?: string) {
  const rows = history(id, count).map(storedMessageToAgentMessage);
  useConversationStore.setState((s) => ({
    conversations: {
      ...s.conversations,
      [id]: { id, connectionId: 'host', title: id, createdAt: now, updatedAt: now, parentConversationId },
    },
    messages: { ...s.messages, [id]: rows },
    historyCoverage: { ...s.historyCoverage, [id]: 'complete' as const },
    hasEarlierMessages: { ...s.hasEarlierMessages, [id]: false },
  }));
  return rows;
}

/** 同一台机器再开一个标签，自动分配到之前闲置的对话，走复用缓存的路径。 */
async function reconnectIdleConversation(id: string) {
  seed('other');
  useConversationStore.setState({
    activeConversationId: 'other',
    activeConversationBySession: { first: 'other' },
  });
  tick();
  tick();
  const session = { connectionId: 'host', configId: 'host', status: 'connected' as const, createdAt: now };
  useSessionStore.setState({
    activeSessionId: 'second',
    sessions: { first: { ...session, id: 'first' }, second: { ...session, id: 'second' } },
  });
  api.agentListConversationsByConnection.mockResolvedValueOnce(Object.values(get().conversations));
  expect(await sessionConversationBindingManager.onSessionConnected('host', 'second')).toBe(id);
  expect(get().activeConversationId).toBe(id);
  expect(get().messages[id]).toHaveLength(MESSAGE_PAGE_SIZE);
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.resetAllMocks();
  api.agentLoadPlansByConversation.mockResolvedValue([]);
  useSessionStore.setState(useSessionStore.getInitialState());
  useConversationStore.setState(useConversationStore.getInitialState());
  useTaskStore.setState(useTaskStore.getInitialState());
  useJobStore.setState(useJobStore.getInitialState());
  useAgentQueueStore.setState(useAgentQueueStore.getInitialState());
  detach = initConversationCache();
});

afterEach(() => {
  detach();
  resetAgentDrafts();
  vi.useRealTimers();
});

describe('闲置对话回收', () => {
  it('只释放原消息和分页标记，重新打开和续聊可取回完整历史，草稿不变', async () => {
    const id = 'history';
    const count = MESSAGE_PAGE_SIZE * 4;
    const before = seed(id, count);
    const snapshot = get().snapshotHistory(id);
    const key = draftKeyFor(id, null);
    useAgentDraftStore.getState().setText(key, '没发出去的草稿');
    const meta = get().conversations;
    tick();
    expect(get().messages[id]).toBe(before);
    tick();
    expect(get().messages[id]).toBeUndefined();
    expect(get().historyCoverage[id]).toBeUndefined();
    expect(get().hasEarlierMessages[id]).toBeUndefined();
    expect(get().conversations).toBe(meta);
    expect(useAgentDraftStore.getState().getDraft(key).text).toBe('没发出去的草稿');
    expect(api.agentLoadActiveMessages).not.toHaveBeenCalled();
    const messages = history(id, count);
    api.agentLoadActiveMessages.mockResolvedValueOnce({
      messages: messages.slice(-MESSAGE_PAGE_SIZE), hasEarlier: true, activeTruncated: true,
    });
    api.agentLoadFullActiveMessages.mockResolvedValueOnce({ messages, hasEarlier: false });
    await get().switchConversation(id, 'ssh');
    expect(get().messages[id]).toHaveLength(MESSAGE_PAGE_SIZE);
    expect(await get().prepareHistorySnapshot(id)).toEqual(snapshot);
    expect(get().historyCoverage[id]).toBe('complete');
    expect(get().hasEarlierMessages[id]).toBe(false);
  });

  it('混合历史只裁已落库前缀，补齐时不丢也不重复实时消息', async () => {
    const id = 'mixed';
    const count = MESSAGE_PAGE_SIZE * 3;
    seed(id, count);
    const live: AgentMessage = { id: 'temp', role: 'assistant', content: '未落库', timestamp: now };
    get().appendMessages(id, [live]);
    const snapshot = get().snapshotHistory(id);
    tick();
    tick();
    expect(get().messages[id]).toHaveLength(MESSAGE_PAGE_SIZE);
    expect(get().messages[id][MESSAGE_PAGE_SIZE - 1]).toBe(live);
    expect(get().historyCoverage[id]).toBe('partial');
    expect(get().hasEarlierMessages[id]).toBe(true);
    api.agentLoadFullActiveMessages.mockResolvedValueOnce({ messages: history(id, count), hasEarlier: false });
    expect(await get().prepareHistorySnapshot(id)).toEqual(snapshot);
    expect(get().messages[id][count]).toBe(live);
  });

  it.each(['发送', '压缩'])('重绑后只翻了一页，%s前仍要补齐尚未看到的活跃历史', async (action) => {
    const id = 'mixed';
    const stored = history(id, MESSAGE_PAGE_SIZE * 4 + 1);
    seed(id, stored.length);
    get().appendMessages(id, [{ id: 'error', role: 'system', content: 'LLM 错误：网络中断', timestamp: now }]);
    await reconnectIdleConversation(id);
    const end = stored.length - MESSAGE_PAGE_SIZE + 1;
    api.agentLoadEarlierMessages.mockResolvedValueOnce({
      messages: stored.slice(end - MESSAGE_PAGE_SIZE, end), hasMore: true,
    });
    await get().loadEarlierHistory(id);
    api.agentLoadFullActiveMessages.mockResolvedValueOnce({ messages: stored, hasEarlier: false });
    if (action === '发送') {
      await useTaskStore.getState().startTask('second', '继续', 'host');
    } else {
      api.agentCompactConversation.mockResolvedValueOnce({
        compacted: true, summary: '摘要', shadowedMessages: stored.length, shadowedTokens: 5000,
        attempted: true, reason: null, tailDbId: stored[end].id,
      });
      await get().compactConversation(id);
    }
    const snapshot = action === '发送'
      ? api.agentStartTask.mock.calls[0][4]
      : api.agentCompactConversation.mock.calls[0][1];
    expect(snapshot.entries.filter((e) => e.kind === 'stored').map((e) => e.id))
      .toEqual(stored.map((row) => row.id));
    expect(snapshot.entries[stored.length]).toMatchObject({ kind: 'transient', message: { content: 'LLM 错误：网络中断' } });
  });

  it.each([0, 2])('手动压缩后又落库 %i 条，回收归档再重绑发送时只有一张摘要卡', async (count) => {
    const id = 'compressed';
    const rows = seed(id, MESSAGE_PAGE_SIZE * 3);
    const handler = createDefaultStreamHandler();
    handleCompactionStart(handler, 'manual', id, { type: 'compactionStart', trigger: 'manual' });
    handleCompactionDone(handler, 'manual', id, {
      type: 'compactionDone', summary: '摘要', shadowedMessages: rows.length, shadowedTokens: 5000,
      tailDbId: rows[rows.length - 1].dbId!,
    });
    cleanupStreamState('manual');
    const tail = history(id, count).map((m) => ({ ...m, id: 'after-' + m.id }));
    get().appendMessages(id, tail.map(storedMessageToAgentMessage));
    await reconnectIdleConversation(id);
    const before = get().messages[id];
    const card = { ...history(id, 1)[0], id: 'card', role: 'system', content: '【上下文已压缩】\n\n摘要' };
    api.agentLoadFullActiveMessages.mockResolvedValueOnce({ messages: [card, ...tail], hasEarlier: true });
    await useTaskStore.getState().startTask('second', '继续', 'host');
    expect(get().messages[id].filter((m) => m.compaction?.status === 'done')).toHaveLength(1);
    expect(get().messages[id].slice(0, before.length)).toEqual(before);
    expect(get().hasEarlierMessages[id]).toBe(true);
    expect(api.agentLoadFullActiveMessages).not.toHaveBeenCalled();
  });

  it('实时尾部超过一页也留一条翻页锚点，并保留已收到落库事件的中断输出', () => {
    const rows = seed('mixed', 4);
    const live = history('live', MESSAGE_PAGE_SIZE + 10).map((m) => ({ ...storedMessageToAgentMessage(m), dbId: undefined }));
    get().appendMessages('mixed', live);
    const interrupted = {
      ...seed('stopped')[0], id: 'ui-tool', role: 'tool' as const,
      toolResult: { toolName: 'bash', summary: '已中断', result: '中断前的日志', wasAborted: true, success: false, blocked: false },
    };
    get().updateConversationMessages('stopped', () => [interrupted]);
    tick();
    tick();
    expect(get().messages.mixed).toEqual([rows[rows.length - 1], ...live]);
    expect(get().messages.stopped[0]).toBe(interrupted);
  });

  it('跳过已绑定标签、前台、子对话、运行任务、压缩、队列和等待自动继续的作业', () => {
    for (const id of ['tab', 'current', 'busy', 'compact', 'queue', 'job', 'settled', 'cold']) seed(id);
    seed('child', 1, 'current');
    useConversationStore.setState({ activeConversationId: 'current', activeConversationBySession: { ssh: 'tab' } });
    useTaskStore.setState({ tasks: { task: {
      id: 'task', conversationId: 'busy', sessionId: 'ssh', createdAt: now,
      prompt: '执行', mode: 'agent', status: 'executing',
    } } });
    useTaskStore.getState().beginCompaction('compact');
    useAgentQueueStore.getState().enqueue({
      conversationId: 'queue', sessionId: 'ssh',
      draft: { text: '排队', images: [], textAttachments: [], skills: [], userInput: { version: 1, text: '排队', textAttachments: [] } },
    });
    for (const id of ['job', 'settled']) {
      useJobStore.getState().upsertJob(mapJob({
        jobId: id, ownerConversationId: id, status: id === 'job' ? 'running' : 'completed',
      }));
    }
    const before = get().messages;
    tick();
    tick();
    expect(get().messages.cold).toBeUndefined();
    for (const id of Object.keys(before).filter((k) => k !== 'cold')) {
      expect(get().messages[id]).toBe(before[id]);
    }
  });

  it('重新写入、切回、解除绑定与卸载都不会沿用过时的回收决定', () => {
    seed('changed');
    seed('focused');
    seed('bound');
    get().bindConversationToSession('tab', 'bound');
    tick();
    const updated = seed('changed', 2);
    useConversationStore.setState({ activeConversationId: 'focused' });
    get().unbindSessionConversation('tab');
    tick();
    expect(get().messages.changed).toBe(updated);
    expect(get().messages.bound).toBeDefined();
    expect(get().messages.focused).toBeDefined();
    tick();
    expect(Object.keys(get().messages)).toEqual(['focused']);
    detach();
    useConversationStore.setState({ activeConversationId: null });
    tick();
    tick();
    expect(get().messages.focused).toBeDefined();
  });

  it('翻页和撤回期间不会丢失旧游标或改变待撤回的位置', async () => {
    const a = seed('page');
    const b = seed('rollback', 2);
    tick();
    api.agentLoadEarlierMessages.mockResolvedValueOnce({ messages: history('older', 1), hasMore: false });
    api.agentTruncateConversation.mockResolvedValueOnce({ deletedMessages: 1 });
    const page = get().loadEarlierHistory('page');
    const rollback = get().rollbackToMessage('rollback', b[1].id);
    tick();
    tick();
    expect(get().messages.page).toBe(a);
    expect(get().messages.rollback).toBe(b);
    await Promise.all([page, rollback]);
    expect(get().messages.page).toHaveLength(2);
    expect(get().messages.rollback).toEqual([b[0]]);
  });

  it.each(['先翻页', '先撤回'])('同一对话%s返回，重新发送不丢前缀和未落库消息', async (order) => {
    const id = 'race';
    const stored = history(id, 4);
    seed(id, stored.length);
    const keep: AgentMessage = { id: 'live', role: 'assistant', content: '现场输出', timestamp: now };
    const target: AgentMessage = { id: 'local', role: 'user', content: '重新提问', timestamp: now };
    const tail: AgentMessage = { ...keep, id: 'reply', content: '应当撤回' };
    get().updateConversationMessages(id, () => [storedMessageToAgentMessage(stored[3]), keep, target, tail]);
    useConversationStore.setState({ historyCoverage: { [id]: 'partial' }, hasEarlierMessages: { [id]: true } });
    let finishPage!: () => void;
    let finishRollback!: () => void;
    api.agentLoadEarlierMessages.mockImplementationOnce(() => new Promise((resolve) => {
      finishPage = () => resolve({ messages: stored.slice(0, 3), hasMore: false });
    }));
    api.agentTruncateConversation.mockImplementationOnce(() => new Promise((resolve) => {
      finishRollback = () => resolve({ deletedMessages: 2 });
    }));
    const page = get().loadEarlierHistory(id);
    const rollback = get().rollbackToMessage(id, target.id);
    if (order === '先翻页') {
      finishPage();
      await page;
      finishRollback();
    } else {
      finishRollback();
      await rollback;
      finishPage();
    }
    await Promise.all([page, rollback]);
    expect(get().messages[id]).toEqual([...stored.map(storedMessageToAgentMessage), keep]);
    expect(get().historyCoverage[id]).toBe('complete');
    await useTaskStore.getState().startTask('second', '新问题', 'host', undefined, undefined, { conversationId: id });
    const sent = api.agentStartTask.mock.calls[0][4].entries;
    expect(sent.map((entry) => entry.kind === 'stored' ? entry.id : entry.message.content))
      .toEqual([...stored.map((m) => m.id), keep.content, '新问题', '']);
  });
});
