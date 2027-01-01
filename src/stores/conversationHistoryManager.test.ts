import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@/lib/tauri', () => ({
  agentListConversationsByConnection: vi.fn(),
  agentLoadConversation: vi.fn(),
  agentLoadMessageWindow: vi.fn(),
  agentLoadLaterMessages: vi.fn(),
  agentSearchConversations: vi.fn(),
  agentCancelConversationSearch: vi.fn().mockResolvedValue(true),
  agentRenameConversation: vi.fn(),
  agentSetConversationPinned: vi.fn(),
  agentDeleteConversation: vi.fn(),
  agentCreateConversation: vi.fn(),
  agentLoadActiveMessages: vi.fn().mockResolvedValue({ messages: [], hasEarlier: false, checkpointId: null }),
  agentLoadEarlierMessages: vi.fn().mockResolvedValue([]),
  agentLoadPlansByConversation: vi.fn(),
  agentGetConversation: vi.fn(),
  agentTruncateConversation: vi.fn(),
  agentArchiveConversation: vi.fn().mockResolvedValue(undefined),
  agentUnarchiveConversation: vi.fn().mockResolvedValue(undefined),
}));

import {
  useConversationHistoryStore,
  groupSearchResultsByConnection,
  formatMatchCountLabel,
} from './conversationHistoryManager';
import { useConversationStore } from './conversationStore';
import * as tauri from '@/lib/tauri';
import type { SavedConnection, ConversationSearchResult, StoredMessage } from '@/lib/types';

describe('ConversationHistoryManager', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useRealTimers();
    useConversationHistoryStore.getState().reset();
    useConversationStore.setState({
      conversations: {},
      messages: {},
      activeConversationId: null,
    });
  });

  it('loads conversations for all connections', async () => {
    const connections: SavedConnection[] = [
      { id: 'conn-1', name: 'Server 1', host: '1.1.1.1', port: 22, username: 'root', authMethod: '' },
      { id: 'conn-2', name: 'Server 2', host: '2.2.2.2', port: 22, username: 'root', authMethod: '' },
    ];

    (tauri.agentListConversationsByConnection as any).mockImplementation(async (connId: string) => {
      if (connId === 'conn-1') {
        return [
          { id: 'c1', connectionId: 'conn-1', title: 'Conv 1', createdAt: '', updatedAt: '' },
        ];
      }
      return [
        { id: 'c2', connectionId: 'conn-2', title: 'Conv 2', createdAt: '', updatedAt: '' },
      ];
    });

    await useConversationHistoryStore.getState().loadAllConnections(connections);

    const state = useConversationHistoryStore.getState();
    expect(state.conversationsByConn['conn-1']).toHaveLength(1);
    expect(state.conversationsByConn['conn-2']).toHaveLength(1);
    expect(state.conversationsByConn['conn-1'][0].title).toBe('Conv 1');
    expect(state.loadingConvs).toBe(false);
  });

  it('selects conversation and loads messages', async () => {
    const mockStored: StoredMessage[] = [
      {
        id: 'm1',
        conversationId: 'c1',
        role: 'user',
        content: 'hello',
        timestamp: '2026-01-01',
        createdAt: '2026-01-01',
      },
      {
        id: 'm2',
        conversationId: 'c1',
        role: 'assistant',
        content: 'hi',
        timestamp: '2026-01-01',
        createdAt: '2026-01-01',
      },
    ];
    (tauri.agentLoadActiveMessages as any).mockResolvedValue({
      messages: mockStored,
      hasEarlier: false,
      activeTruncated: false,
    });

    await useConversationHistoryStore.getState().selectConversation({
      id: 'c1',
      connectionId: 'conn-1',
      title: 'Conv 1',
      createdAt: '',
      updatedAt: '',
    });

    const state = useConversationHistoryStore.getState();
    expect(state.selectedConvId).toBe('c1');
    expect(state.selectedConv?.title).toBe('Conv 1');
    expect(state.messages).toHaveLength(2);
    expect(state.messages[0].content).toBe('hello');
    expect(state.loadingMsgs).toBe(false);
  });

  it('performs debounced search and sets results', async () => {
    vi.useFakeTimers();

    const mockResults: ConversationSearchResult[] = [
      {
        conversationId: 'c1',
        connectionId: 'conn-1',
        title: 'Conv 1',
        matchedSnippet: 'found text',
        matchCount: 3,
        matchedMessageIds: ['m1', 'm2', 'm3'],
        updatedAt: '2026-01-01',
      },
    ];
    (tauri.agentSearchConversations as any).mockResolvedValue(mockResults);

    useConversationHistoryStore.getState().setSearchInput('test query');
    expect(useConversationHistoryStore.getState().searchInput).toBe('test query');

    // 尚未触发防抖
    expect(tauri.agentSearchConversations).not.toHaveBeenCalled();

    // 快进 300ms
    await vi.advanceTimersByTimeAsync(300);

    // 第三个参数是 includeArchived：默认视图不搜归档项
    expect(tauri.agentSearchConversations).toHaveBeenCalledWith(
      'test query',
      undefined,
      false,
      expect.objectContaining({ offset: 0 }),
    );
    const state = useConversationHistoryStore.getState();
    expect(state.searchResults).toHaveLength(1);
    expect(state.searchResults[0].conversationId).toBe('c1');
    expect(state.loadingSearch).toBe(false);
  });

  const result = (id: string): ConversationSearchResult => ({
    conversationId: id, connectionId: 'srv', title: id, matchCount: 2,
    matchedMessageIds: ['m1','m2'], matchedSnippet: 'deploy', snippetIndex: 1, updatedAt: '2026-01-01',
  });

  it('输入新词、清空或退出后，旧请求都不能覆盖当前结果', async () => {
    const h = useConversationHistoryStore.getState();
    for (const cancel of [() => h.setSearchInput('new'), h.clearSearch, h.reset]) {
      let done!: (rows: ConversationSearchResult[]) => void;
      vi.mocked(tauri.agentSearchConversations).mockReturnValueOnce(new Promise(resolve => { done = resolve; }));
      const pending = h.performSearch('old');
      const { requestId } = vi.mocked(tauri.agentSearchConversations).mock.lastCall![3]!;
      expect(requestId).toBeTruthy();
      cancel();
      expect(tauri.agentCancelConversationSearch).toHaveBeenLastCalledWith(requestId);
      done([result('stale')]);
      await pending;
      expect(useConversationHistoryStore.getState().searchResults).toEqual([]);
      h.reset();
    }
  });

  it('下一页接在已有结果后', async () => {
    const h = useConversationHistoryStore.getState();
    const search = vi.mocked(tauri.agentSearchConversations);
    const page = Array.from({length:41}, (_,i) => result('c'+i));
    search.mockResolvedValueOnce(page).mockResolvedValueOnce([page[40]]);
    h.setFilter({connectionId:'srv'});
    await h.performSearch('old');
    expect(useConversationHistoryStore.getState().searchResults).toHaveLength(40);
    const requestId = search.mock.lastCall![3]!.requestId;
    await h.loadMoreResults();
    expect(search).toHaveBeenLastCalledWith('old','srv',false,expect.objectContaining({offset:40, requestId}));
    expect(useConversationHistoryStore.getState()).toMatchObject({
      searchResults: page,
      moreResults: false,
    });
  });

  it('翻页时服务或历史变化，重试用新标记从第一页重新搜索', async () => {
    const h = useConversationHistoryStore.getState();
    const search = vi.mocked(tauri.agentSearchConversations);
    search.mockResolvedValueOnce(Array.from({ length: 41 }, (_, i) => result('c' + i)))
      .mockRejectedValueOnce({ kind: 'PluginConflict', message: '请重新搜索' })
      .mockResolvedValueOnce([result('fresh')]);
    await h.performSearch('old');
    const original = search.mock.lastCall![3]!.requestId;
    await h.loadMoreResults();
    expect(useConversationHistoryStore.getState()).toMatchObject({
      searchResults: [], moreResults: false, loadingSearch: false, searchError: '请重新搜索',
    });
    expect(tauri.agentCancelConversationSearch).toHaveBeenCalledWith(original);
    await h.performSearch('old');
    expect(search.mock.lastCall![3]!.offset).toBe(0);
    expect(search.mock.lastCall![3]!.requestId).not.toBe(original);
    expect(useConversationHistoryStore.getState().searchResults).toEqual([result('fresh')]);
  });

  it('Ctrl+F 只搜索当前对话，自动打开命中消息', async () => {
    const h = useConversationHistoryStore.getState();
    const search = vi.mocked(tauri.agentSearchConversations);
    search.mockResolvedValueOnce([result('current')]);
    vi.mocked(tauri.agentLoadMessageWindow).mockResolvedValueOnce({
      messages: [], hasEarlier: true, hasLater: true,
    });
    await h.setFilter({ connectionId: 'srv', conversationId: 'current' });
    await h.performSearch('new');
    expect(search).toHaveBeenLastCalledWith('new', 'srv', false, expect.objectContaining({ conversationId: 'current' }));
    expect(tauri.agentLoadMessageWindow).toHaveBeenCalledWith('current', 'm2');
  });

  it('日期按本地零点包含结束日，失败允许重试', async () => {
    const h = useConversationHistoryStore.getState();
    const search = vi.mocked(tauri.agentSearchConversations);
    search.mockRejectedValueOnce({kind:'Db',message:'读取失败'}).mockResolvedValueOnce([result('c')]);
    await h.setFilter({from:'2026-06-02',through:'2026-06-02'});
    expect(search).toHaveBeenCalledWith('',undefined,false,expect.objectContaining({
      from:new Date(2026,5,2).toISOString(),until:new Date(2026,5,3).toISOString(),
    }));
    expect(useConversationHistoryStore.getState().searchError).toBe('读取失败');
    await h.performSearch('');
    expect(useConversationHistoryStore.getState()).toMatchObject({searchError:null,searchResults:[result('c')]});
  });

  it('opens search result and navigates matches', async () => {
    const mockResult: ConversationSearchResult = {
      conversationId: 'c1',
      connectionId: 'conn-1',
      title: 'Conv 1',
      matchedSnippet: 'snippet',
      matchCount: 2,
      matchedMessageIds: ['m1', 'm2'],
      updatedAt: '2026-01-01',
    };

    (tauri.agentLoadMessageWindow as any).mockResolvedValue({
      messages: [
        { id: 'm1', conversationId: 'c1', role: 'user', content: 'match 1', timestamp: '', createdAt: '' },
        { id: 'm2', conversationId: 'c1', role: 'user', content: 'match 2', timestamp: '', createdAt: '' },
      ],
      hasEarlier: false,
      hasLater: false,
    });

    await useConversationHistoryStore.getState().openSearchResult(mockResult);

    let state = useConversationHistoryStore.getState();
    expect(state.selectedConvId).toBe('c1');
    expect(state.activeMatchIds).toEqual(['m1', 'm2']);
    expect(state.matchIndex).toBe(0);
    expect(state.highlightMessageId).toBe('m1');

    // 下一条匹配
    await useConversationHistoryStore.getState().goMatch(1);
    state = useConversationHistoryStore.getState();
    expect(state.matchIndex).toBe(1);
    expect(state.highlightMessageId).toBe('m2');

    // 超出上限不越界
    await useConversationHistoryStore.getState().goMatch(1);
    state = useConversationHistoryStore.getState();
    expect(state.matchIndex).toBe(1);

    // 上一条匹配
    await useConversationHistoryStore.getState().goMatch(-1);
    state = useConversationHistoryStore.getState();
    expect(state.matchIndex).toBe(0);
    expect(state.highlightMessageId).toBe('m1');
  });

  it('搜索命中不在当前窗口时重新定位，前后翻页只补未加载的边界', async () => {
    const row = (id: string): StoredMessage => ({
      id,
      conversationId: 'c1',
      role: 'assistant',
      content: id,
      timestamp: '',
      createdAt: '',
    });
    (tauri.agentLoadMessageWindow as any).mockResolvedValue({
      messages: [row('m1')],
      hasEarlier: true,
      hasLater: true,
    });
    await useConversationHistoryStore.getState().openSearchResult({
      conversationId: 'c1', connectionId: 'conn-1', title: '长会话', matchedSnippet: '',
      matchCount: 3, matchedMessageIds: ['m1', 'm2', 'm3'], updatedAt: '',
    });
    expect(useConversationHistoryStore.getState().hasEarlierMessages).toBe(true);
    expect(useConversationHistoryStore.getState().hasLaterMessages).toBe(true);

    await useConversationHistoryStore.getState().setMatchIndex(1);
    expect(tauri.agentLoadMessageWindow).toHaveBeenLastCalledWith('c1', 'm2');
    expect(useConversationHistoryStore.getState().loadingMsgs).toBe(false);

    // 向后翻页按 dbId 去重后追加到当前窗口末尾。
    (tauri.agentLoadLaterMessages as any).mockResolvedValue({
      messages: [row('m2'), row('next')], hasEarlier: true, hasLater: false,
    });
    await useConversationHistoryStore.getState().loadLater();
    expect(useConversationHistoryStore.getState().messages.map((m) => m.dbId))
      .toEqual(['m1', 'm2', 'next']);
    expect(useConversationHistoryStore.getState().hasLaterMessages).toBe(false);

    (tauri.agentLoadEarlierMessages as any).mockResolvedValue({
      messages: [row('m0')], hasMore: false,
    });
    await useConversationHistoryStore.getState().loadEarlier();
    expect(useConversationHistoryStore.getState().messages.map((m) => m.dbId))
      .toEqual(['m0', 'm1', 'm2', 'next']);
    expect(useConversationHistoryStore.getState().hasEarlierMessages).toBe(false);
  });

  it('confirms rename and syncs conversationsByConn, searchResults and conversationStore', async () => {
    useConversationHistoryStore.setState({
      conversationsByConn: {
        'conn-1': [
          { id: 'c1', connectionId: 'conn-1', title: 'Old Title', createdAt: '', updatedAt: '' },
        ],
      },
      searchResults: [
        {
          conversationId: 'c1',
          connectionId: 'conn-1',
          title: 'Old Title',
          matchedSnippet: '',
          matchCount: 1,
          matchedMessageIds: ['m1'],
          updatedAt: '',
        },
      ],
      selectedConv: { id: 'c1', connectionId: 'conn-1', title: 'Old Title', createdAt: '', updatedAt: '' },
    });

    (tauri.agentRenameConversation as any).mockResolvedValue(undefined);

    const success = await useConversationHistoryStore.getState().confirmRename('c1', 'New Title');
    expect(success).toBe(true);
    expect(tauri.agentRenameConversation).toHaveBeenCalledWith('c1', 'New Title');

    const state = useConversationHistoryStore.getState();
    expect(state.conversationsByConn['conn-1'][0].title).toBe('New Title');
    expect(state.searchResults[0].title).toBe('New Title');
    expect(state.selectedConv?.title).toBe('New Title');
  });

  it('置顶同步历史侧列表与选中项，不动搜索结果', async () => {
    useConversationHistoryStore.setState({
      conversationsByConn: {
        'conn-1': [
          { id: 'c1', connectionId: 'conn-1', title: 'C1', createdAt: '', updatedAt: '' },
          { id: 'c2', connectionId: 'conn-1', title: 'C2', createdAt: '', updatedAt: '' },
        ],
      },
      searchResults: [
        {
          conversationId: 'c1',
          connectionId: 'conn-1',
          title: 'C1',
          matchedSnippet: '',
          matchCount: 1,
          matchedMessageIds: ['m1'],
          updatedAt: '',
        },
      ],
      selectedConv: { id: 'c1', connectionId: 'conn-1', title: 'C1', createdAt: '', updatedAt: '' },
    });
    useConversationStore.setState({
      conversations: {
        c1: { id: 'c1', connectionId: 'conn-1', title: 'C1', createdAt: '', updatedAt: '' },
      },
    });
    (tauri.agentSetConversationPinned as any).mockResolvedValue(undefined);

    const ok = await useConversationHistoryStore.getState().setConversationPinned('c1', true);
    expect(ok).toBe(true);
    expect(tauri.agentSetConversationPinned).toHaveBeenCalledWith('c1', true);

    const state = useConversationHistoryStore.getState();
    expect(state.conversationsByConn['conn-1'][0].pinned).toBe(true);
    expect(state.conversationsByConn['conn-1'][1].pinned).toBeUndefined();
    expect(state.selectedConv?.pinned).toBe(true);
    // 搜索结果没有 pinned 字段，排序也不参与置顶：保持原样
    expect(state.searchResults).toHaveLength(1);
  });

  it('置顶失败时不改本地并返回 false', async () => {
    useConversationHistoryStore.setState({
      conversationsByConn: {
        'conn-1': [
          { id: 'c1', connectionId: 'conn-1', title: 'C1', createdAt: '', updatedAt: '' },
        ],
      },
    });
    useConversationStore.setState({
      conversations: {
        c1: { id: 'c1', connectionId: 'conn-1', title: 'C1', createdAt: '', updatedAt: '' },
      },
    });
    (tauri.agentSetConversationPinned as any).mockRejectedValue(new Error('boom'));

    const ok = await useConversationHistoryStore.getState().setConversationPinned('c1', true);
    expect(ok).toBe(false);
    expect(
      useConversationHistoryStore.getState().conversationsByConn['conn-1'][0].pinned,
    ).toBeUndefined();
    expect(useConversationStore.getState().conversations.c1.pinned).toBeUndefined();
  });

  it('deletes conversation and removes from history state', async () => {
    useConversationHistoryStore.setState({
      conversationsByConn: {
        'conn-1': [
          { id: 'c1', connectionId: 'conn-1', title: 'Conv 1', createdAt: '', updatedAt: '' },
          { id: 'c2', connectionId: 'conn-1', title: 'Conv 2', createdAt: '', updatedAt: '' },
        ],
      },
      searchResults: [
        {
          conversationId: 'c1',
          connectionId: 'conn-1',
          title: 'Conv 1',
          matchedSnippet: '',
          matchCount: 1,
          matchedMessageIds: ['m1'],
          updatedAt: '',
        },
      ],
      selectedConvId: 'c1',
      selectedConv: { id: 'c1', connectionId: 'conn-1', title: 'Conv 1', createdAt: '', updatedAt: '' },
      messages: [{ id: 'm1', role: 'user', content: 'test', timestamp: '' }],
    });

    (tauri.agentDeleteConversation as any).mockResolvedValue(undefined);

    await useConversationHistoryStore.getState().deleteConversation('c1');

    const state = useConversationHistoryStore.getState();
    expect(state.conversationsByConn['conn-1']).toHaveLength(1);
    expect(state.conversationsByConn['conn-1'][0].id).toBe('c2');
    expect(state.searchResults).toHaveLength(0);
    expect(state.selectedConvId).toBeNull();
    expect(state.messages).toEqual([]);
  });

  it('correctly groups search results and formats match label', () => {
    const connNames = new Map([
      ['conn-1', 'Server Alpha'],
      ['conn-2', 'Server Beta'],
    ]);

    const results: ConversationSearchResult[] = [
      {
        conversationId: 'c1',
        connectionId: 'conn-1',
        title: 'Title 1',
        matchedSnippet: 'snippet 1',
        matchCount: 5,
        matchedMessageIds: ['m1'],
        updatedAt: '2026-01-01',
      },
      {
        conversationId: 'c2',
        connectionId: 'conn-1',
        title: 'Title 2',
        matchedSnippet: 'snippet 2',
        matchCount: 2,
        matchedMessageIds: ['m2'],
        updatedAt: '2026-01-01',
      },
      {
        conversationId: 'c3',
        connectionId: 'conn-2',
        title: 'Title 3',
        matchedSnippet: 'snippet 3',
        matchCount: 250,
        matchedMessageIds: ['m3'],
        updatedAt: '2026-01-01',
      },
    ];

    const grouped = groupSearchResultsByConnection(results, connNames);
    expect(grouped).toHaveLength(2);
    expect(grouped[0].connectionId).toBe('conn-1');
    expect(grouped[0].label).toBe('Server Alpha');
    expect(grouped[0].items).toHaveLength(2);

    expect(grouped[1].connectionId).toBe('conn-2');
    expect(grouped[1].label).toBe('Server Beta');
    expect(grouped[1].items).toHaveLength(1);

    expect(formatMatchCountLabel(5)).toBe('共 5 条匹配');
    expect(formatMatchCountLabel(250)).toBe('共 250 条匹配');
  });

  it('archives a conversation: list and search drop it, selection clears', async () => {
    const convA = {
      id: 'c1',
      connectionId: 'conn-1',
      title: 'Conv 1',
      createdAt: '',
      updatedAt: '',
    };
    const convB = { ...convA, id: 'c2', title: 'Conv 2' };
    useConversationHistoryStore.setState({
      conversationsByConn: { 'conn-1': [convA, convB] },
      searchResults: [
        {
          conversationId: 'c1',
          connectionId: 'conn-1',
          title: 'Conv 1',
          matchedSnippet: 'hit',
          matchCount: 1,
          matchedMessageIds: ['m1'],
          updatedAt: '',
        },
      ],
      selectedConvId: 'c1',
      selectedConv: convA,
    });
    useConversationStore.setState({
      conversations: { c1: convA },
      messages: { c1: [] },
    });

    await useConversationHistoryStore.getState().archiveConversation('c1');

    expect(tauri.agentArchiveConversation).toHaveBeenCalledWith('c1');
    const state = useConversationHistoryStore.getState();
    expect(state.conversationsByConn['conn-1'].map((c) => c.id)).toEqual(['c2']);
    expect(state.searchResults).toEqual([]);
    expect(state.selectedConvId).toBeNull();
    expect(useConversationStore.getState().conversations['c1']).toBeUndefined();
  });

  it('unarchives: reloads that connection list so the row comes back', async () => {
    (tauri.agentGetConversation as any).mockResolvedValue({
      id: 'c1',
      connectionId: 'conn-1',
      title: 'Conv 1',
      createdAt: '',
      updatedAt: '',
    });
    (tauri.agentListConversationsByConnection as any).mockResolvedValue([
      { id: 'c1', connectionId: 'conn-1', title: 'Conv 1', createdAt: '', updatedAt: '' },
    ]);

    await useConversationHistoryStore
      .getState()
      .unarchiveConversation('c1', 'conn-1');

    expect(tauri.agentUnarchiveConversation).toHaveBeenCalledWith('c1');
    expect(
      useConversationHistoryStore.getState().conversationsByConn['conn-1'],
    ).toHaveLength(1);
  });

  it('showArchived flips the search scope (third arg) and resets with reset()', async () => {
    (tauri.agentSearchConversations as any).mockResolvedValue([]);

    useConversationHistoryStore.getState().setShowArchived(true);
    expect(useConversationHistoryStore.getState().showArchived).toBe(true);
    await useConversationHistoryStore.getState().performSearch('q');
    expect(tauri.agentSearchConversations).toHaveBeenCalledWith('q', undefined, true, expect.objectContaining({ offset: 0 }));

    useConversationHistoryStore.getState().reset();
    expect(useConversationHistoryStore.getState().showArchived).toBe(false);
  });
});
