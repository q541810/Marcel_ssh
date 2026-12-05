import { create } from 'zustand';
import type {
  SavedConnection,
  AgentConversation,
  AgentMessage,
  ConversationSearchResult,
  OrphanConversationGroup,
} from '@/lib/types';
import * as tauri from '@/lib/tauri';
import {
  storedMessageToAgentMessage,
  clearIntermediateReasoning,
} from './messageConversion';
import { useTaskStore } from './taskStore';
import { useConversationStore } from './conversationStore';
import { getErrorMessage } from '@/lib/errors';
import {
  MESSAGE_PAGE_SIZE,
  appendStoredPage,
  prependStoredPage,
} from '@/lib/messagePaging';
import { useTurnFoldStore } from './turnFoldStore';

export interface GroupedSearchResults {
  connectionId: string;
  label: string;
  items: ConversationSearchResult[];
}

export interface ConversationHistoryState {
  // 1. 全局连接与会话索引
  conversationsByConn: Record<string, AgentConversation[]>;
  loadingConvs: boolean;

  // 2. 当前选中连接与会话详情
  selectedConnId: string | null;
  selectedConvId: string | null;
  selectedConv: AgentConversation | null;
  messages: AgentMessage[];
  loadingMsgs: boolean;
  /** 当前只读窗口前后是否仍有未读消息；普通打开与搜索定位共用。 */
  hasEarlierMessages: boolean;
  hasLaterMessages: boolean;
  /** 同一窗口内的分页不整份重载；切换命中 / 会话才显示 loadingMsgs。 */
  pagingDirection: 'earlier' | 'later' | null;

  // 3. 全文检索状态
  searchInput: string;
  debouncedQuery: string;
  searchResults: ConversationSearchResult[];
  loadingSearch: boolean;

  // 4. 搜索结果匹配项定位与高亮导航
  activeMatchIds: string[];
  matchIndex: number;
  highlightMessageId: string | null;

  // 5. 重命名操作状态（移动端/桌面端通用）
  renameTarget: AgentConversation | null;
  renameInput: string;

  // 6. 归档视图：搜索与列表是否包含归档会话
  showArchived: boolean;

  // 7. 已删除的服务器：删服务器时它的对话被归档留库，这里是它们的入口。
  // 对话单独放一份而不进 conversationsByConn——后者每次重载都整体替换。
  orphanGroups: OrphanConversationGroup[];
  orphanConversations: Record<string, AgentConversation[]>;
}

export interface ConversationHistoryActions {
  // 索引加载
  loadAllConnections: (connections: SavedConnection[]) => Promise<void>;
  loadConnectionConversations: (connectionId: string) => Promise<AgentConversation[]>;

  // 视图选择与消息拉取
  setSelectedConnId: (connId: string | null) => void;
  selectConversation: (conv: AgentConversation | string | null, connId?: string | null) => Promise<void>;
  openSearchResult: (result: ConversationSearchResult) => Promise<void>;
  loadEarlier: () => Promise<void>;
  loadLater: () => Promise<void>;
  clearSelectedConversation: () => void;

  // 搜索相关
  setSearchInput: (input: string) => void;
  performSearch: (query: string) => Promise<void>;
  clearSearch: () => void;

  // 搜索匹配定位与导航
  goMatch: (delta: number) => Promise<void>;
  setMatchIndex: (index: number) => Promise<void>;

  // 重命名与删除（保持四层一致性）
  startRename: (conv: AgentConversation) => void;
  setRenameInput: (input: string) => void;
  cancelRename: () => void;
  confirmRename: (convId?: string, newTitle?: string) => Promise<boolean>;
  /** 置顶/取消置顶会话，同步历史侧列表与选中项；失败返回 false 且不改本地。 */
  setConversationPinned: (conversationId: string, pinned: boolean) => Promise<boolean>;
  deleteConversation: (conversationId: string) => Promise<void>;
  /** 归档/恢复是否出现在搜索与列表里（归档视图开关）。 */
  setShowArchived: (value: boolean) => void;
  /** 归档会话：调 live store 后把历史侧列表与搜索结果同步移除。失败向上抛。 */
  archiveConversation: (conversationId: string) => Promise<void>;
  /** 恢复归档会话：调 live store 后重新加载该连接的会话列表。失败向上抛。 */
  unarchiveConversation: (conversationId: string, connectionId: string) => Promise<void>;
  /** 永久删除归档会话（仅归档视图）：硬删 + 清理选中/搜索结果。 */
  deleteArchivedConversation: (conversationId: string) => Promise<void>;

  /** 拉「已删除的服务器」分组。失败当没有，不打断历史页的其它部分。 */
  loadOrphanGroups: () => Promise<OrphanConversationGroup[]>;
  /** 拉某台已删除服务器名下的对话（选中该分组时调用）。 */
  loadOrphanConversations: (connectionId: string) => Promise<AgentConversation[]>;
  /** 把一台已删除服务器的对话整体转移到现有服务器。失败向上抛。返回转移条数。 */
  reassignOrphan: (fromConnectionId: string, toConnectionId: string) => Promise<number>;
  /** 彻底删除一台已删除服务器的全部对话（不可恢复）。失败向上抛。 */
  deleteOrphan: (connectionId: string) => Promise<void>;

  // 重置全部状态（关闭历史面板时调用）
  reset: () => void;
}

export type ConversationHistoryStore = ConversationHistoryState & ConversationHistoryActions;

let searchTimer: ReturnType<typeof setTimeout> | null = null;
let searchSeq = 0;
let loadMsgsSeq = 0;
let loadConvsSeq = 0;
let pageInFlight: Promise<void> | null = null;

export const useConversationHistoryStore = create<ConversationHistoryStore>((set, get) => ({
  conversationsByConn: {},
  loadingConvs: false,

  selectedConnId: null,
  selectedConvId: null,
  selectedConv: null,
  messages: [],
  loadingMsgs: false,
  hasEarlierMessages: false,
  hasLaterMessages: false,
  pagingDirection: null,

  searchInput: '',
  debouncedQuery: '',
  searchResults: [],
  loadingSearch: false,

  activeMatchIds: [],
  matchIndex: 0,
  highlightMessageId: null,

  renameTarget: null,
  renameInput: '',

  showArchived: false,

  orphanGroups: [],
  orphanConversations: {},

  loadAllConnections: async (connections: SavedConnection[]) => {
    if (connections.length === 0) {
      set({ conversationsByConn: {}, loadingConvs: false });
      return;
    }
    set({ loadingConvs: true });
    const seq = ++loadConvsSeq;
    const byConn: Record<string, AgentConversation[]> = {};
    for (const conn of connections) {
      try {
        const convs = await tauri.agentListConversationsByConnection(conn.id);
        byConn[conn.id] = convs;
      } catch {
        byConn[conn.id] = [];
      }
    }
    if (seq === loadConvsSeq) {
      set({ conversationsByConn: byConn, loadingConvs: false });
    }
  },

  loadConnectionConversations: async (connectionId: string) => {
    try {
      const convs = await tauri.agentListConversationsByConnection(connectionId);
      set((state) => ({
        conversationsByConn: {
          ...state.conversationsByConn,
          [connectionId]: convs,
        },
      }));
      return convs;
    } catch (err) {
      console.error('[ConversationHistoryManager] loadConnectionConversations failed:', err);
      return [];
    }
  },

  setSelectedConnId: (connId: string | null) => {
    set({
      selectedConnId: connId,
      selectedConvId: null,
      selectedConv: null,
      messages: [],
      activeMatchIds: [],
      matchIndex: 0,
      highlightMessageId: null,
    });
  },

  selectConversation: async (convInput: AgentConversation | string | null, connId?: string | null) => {
    if (!convInput) {
      set({
        selectedConvId: null,
        selectedConv: null,
        messages: [],
        loadingMsgs: false,
        activeMatchIds: [],
        matchIndex: 0,
        highlightMessageId: null,
        ...(connId !== undefined ? { selectedConnId: connId } : {}),
      });
      return;
    }

    const state = get();
    const convId = typeof convInput === 'string' ? convInput : convInput.id;
    let conv: AgentConversation | null = typeof convInput === 'object' ? convInput : null;

    if (!conv) {
      const targetConnId = connId ?? state.selectedConnId;
      if (targetConnId && state.conversationsByConn[targetConnId]) {
        conv = state.conversationsByConn[targetConnId].find((c) => c.id === convId) || null;
      }
      if (!conv) {
        const searchItem = state.searchResults.find((r) => r.conversationId === convId);
        if (searchItem) {
          conv = {
            id: searchItem.conversationId,
            connectionId: searchItem.connectionId,
            title: searchItem.title,
            createdAt: searchItem.updatedAt,
            updatedAt: searchItem.updatedAt,
          };
        }
      }
      if (!conv) {
        conv = useConversationStore.getState().conversations[convId] || null;
      }
    }

    const nextConnId = conv?.connectionId ?? connId ?? state.selectedConnId;

    set({
      selectedConvId: convId,
      selectedConv: conv,
      selectedConnId: nextConnId,
      loadingMsgs: true,
      activeMatchIds: [],
      matchIndex: 0,
      highlightMessageId: null,
    });

    useTaskStore.getState().clearConversationUnreadCompleted(convId);

    const seq = ++loadMsgsSeq;
    try {
      const window = await tauri.agentLoadActiveMessages(convId);
      if (seq === loadMsgsSeq) {
        const msgs = clearIntermediateReasoning(window.messages.map(storedMessageToAgentMessage));
        set({
          messages: msgs,
          loadingMsgs: false,
          hasEarlierMessages: window.hasEarlier,
          hasLaterMessages: false,
          pagingDirection: null,
        });
      }
    } catch {
      if (seq === loadMsgsSeq) {
        set({ messages: [], loadingMsgs: false });
      }
    }
  },

  openSearchResult: async (result: ConversationSearchResult) => {
    const conv: AgentConversation = {
      id: result.conversationId,
      connectionId: result.connectionId,
      title: result.title,
      createdAt: result.updatedAt,
      updatedAt: result.updatedAt,
    };

    set({
      selectedConnId: result.connectionId,
      selectedConvId: result.conversationId,
      selectedConv: conv,
      activeMatchIds: result.matchedMessageIds,
      matchIndex: 0,
      highlightMessageId: null,
      loadingMsgs: true,
    });

    useTaskStore.getState().clearConversationUnreadCompleted(result.conversationId);

    const seq = ++loadMsgsSeq;
    try {
      const firstMatch = result.matchedMessageIds[0];
      const window = firstMatch
        ? await tauri.agentLoadMessageWindow(result.conversationId, firstMatch)
        : await tauri.agentLoadActiveMessages(result.conversationId).then((result) => ({
            messages: result.messages,
            hasEarlier: result.hasEarlier,
            hasLater: false,
          }));
      if (seq === loadMsgsSeq) {
        const msgs = clearIntermediateReasoning(window.messages.map(storedMessageToAgentMessage));
        set({
          messages: msgs,
          loadingMsgs: false,
          hasEarlierMessages: window.hasEarlier,
          hasLaterMessages: window.hasLater,
          highlightMessageId: firstMatch ?? null,
        });
      }
    } catch {
      if (seq === loadMsgsSeq) {
        set({ messages: [], loadingMsgs: false });
      }
    }
  },

  loadEarlier: async () => {
    const state = get();
    const conversationId = state.selectedConvId;
    const anchor = state.messages[0]?.dbId;
    if (!conversationId || !anchor || !state.hasEarlierMessages || state.loadingMsgs) return;
    if (pageInFlight) return pageInFlight;
    const seq = loadMsgsSeq;
    set({ pagingDirection: 'earlier' });
    pageInFlight = (async () => {
      try {
        const result = await tauri.agentLoadEarlierMessages(
          conversationId,
          anchor,
          MESSAGE_PAGE_SIZE,
        );
        if (seq !== loadMsgsSeq || get().selectedConvId !== conversationId) return;
        const current = get().messages;
        const page = prependStoredPage(result.messages, current, storedMessageToAgentMessage);
        if (!page.added) {
          set({ hasEarlierMessages: false });
          return;
        }
        if (page.expandedTurn) {
          useTurnFoldStore.getState().expandTurn(conversationId, page.expandedTurn);
        }
        set({
          messages: clearIntermediateReasoning(page.messages),
          hasEarlierMessages: result.hasMore,
        });
      } finally {
        if (seq === loadMsgsSeq) set({ pagingDirection: null });
      }
    })();
    try {
      await pageInFlight;
    } finally {
      pageInFlight = null;
    }
  },

  loadLater: async () => {
    const state = get();
    const conversationId = state.selectedConvId;
    const anchor = state.messages[state.messages.length - 1]?.dbId;
    if (!conversationId || !anchor || !state.hasLaterMessages || state.loadingMsgs) return;
    if (pageInFlight) return pageInFlight;
    const seq = loadMsgsSeq;
    set({ pagingDirection: 'later' });
    pageInFlight = (async () => {
      try {
        const result = await tauri.agentLoadLaterMessages(
          conversationId,
          anchor,
          MESSAGE_PAGE_SIZE,
        );
        if (seq !== loadMsgsSeq || get().selectedConvId !== conversationId) return;
        const current = get().messages;
        const merged = appendStoredPage(result.messages, current, storedMessageToAgentMessage);
        if (merged.length === current.length) {
          set({ hasLaterMessages: false });
          return;
        }
        set({
          messages: clearIntermediateReasoning(merged),
          hasLaterMessages: result.hasLater,
        });
      } finally {
        if (seq === loadMsgsSeq) set({ pagingDirection: null });
      }
    })();
    try {
      await pageInFlight;
    } finally {
      pageInFlight = null;
    }
  },

  clearSelectedConversation: () => {
    set({
      selectedConvId: null,
      selectedConv: null,
      messages: [],
      loadingMsgs: false,
      hasEarlierMessages: false,
      hasLaterMessages: false,
      pagingDirection: null,
      activeMatchIds: [],
      matchIndex: 0,
      highlightMessageId: null,
    });
  },

  setSearchInput: (input: string) => {
    set({ searchInput: input });

    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }

    const trimmed = input.trim();
    if (!trimmed) {
      set({
        debouncedQuery: '',
        searchResults: [],
        loadingSearch: false,
        activeMatchIds: [],
        matchIndex: 0,
        highlightMessageId: null,
      });
      return;
    }

    searchTimer = setTimeout(() => {
      void get().performSearch(trimmed);
    }, 300);
  },

  performSearch: async (query: string) => {
    const trimmed = query.trim();
    if (!trimmed) {
      set({
        debouncedQuery: '',
        searchResults: [],
        loadingSearch: false,
        activeMatchIds: [],
        matchIndex: 0,
        highlightMessageId: null,
      });
      return;
    }

    const seq = ++searchSeq;
    set({ debouncedQuery: trimmed, loadingSearch: true });

    try {
      // 归档视图打开时连带搜归档项（默认不搜，避免「搜得到但列表里没有」）
      const results = await tauri.agentSearchConversations(
        trimmed,
        undefined,
        get().showArchived,
      );
      if (seq === searchSeq) {
        set({ searchResults: results, loadingSearch: false });
      }
    } catch {
      if (seq === searchSeq) {
        set({ searchResults: [], loadingSearch: false });
      }
    }
  },

  clearSearch: () => {
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    searchSeq++;
    set({
      searchInput: '',
      debouncedQuery: '',
      searchResults: [],
      loadingSearch: false,
      activeMatchIds: [],
      matchIndex: 0,
      highlightMessageId: null,
    });
  },

  goMatch: async (delta: number) => {
    const { activeMatchIds, matchIndex } = get();
    if (activeMatchIds.length === 0) return;
    const next = matchIndex + delta;
    if (next < 0 || next >= activeMatchIds.length) return;
    await get().setMatchIndex(next);
  },

  setMatchIndex: async (index: number) => {
    const state = get();
    const { activeMatchIds, selectedConvId } = state;
    if (index < 0 || index >= activeMatchIds.length || !selectedConvId) return;
    const targetId = activeMatchIds[index];
    set({ matchIndex: index, highlightMessageId: targetId });
    if (state.messages.some((message) => message.dbId === targetId)) return;

    const seq = ++loadMsgsSeq;
    set({ loadingMsgs: true, pagingDirection: null });
    try {
      const window = await tauri.agentLoadMessageWindow(selectedConvId, targetId);
      if (seq !== loadMsgsSeq) return;
      set({
        messages: clearIntermediateReasoning(window.messages.map(storedMessageToAgentMessage)),
        hasEarlierMessages: window.hasEarlier,
        hasLaterMessages: window.hasLater,
        loadingMsgs: false,
      });
    } catch {
      if (seq === loadMsgsSeq) set({ loadingMsgs: false });
    }
  },

  startRename: (conv: AgentConversation) => {
    set({ renameTarget: conv, renameInput: conv.title });
  },

  setRenameInput: (input: string) => {
    set({ renameInput: input });
  },

  cancelRename: () => {
    set({ renameTarget: null, renameInput: '' });
  },

  confirmRename: async (convIdArg?: string, newTitleArg?: string) => {
    const state = get();
    const targetId = convIdArg ?? state.renameTarget?.id;
    const currentTitle = convIdArg
      ? state.conversationsByConn[state.selectedConnId ?? '']?.find((c) => c.id === convIdArg)?.title ?? ''
      : state.renameTarget?.title ?? '';
    const newTitle = (newTitleArg ?? state.renameInput).trim();

    if (!targetId || !newTitle || newTitle === currentTitle) {
      set({ renameTarget: null, renameInput: '' });
      return false;
    }

    try {
      await useConversationStore.getState().renameConversation(targetId, newTitle);
      const now = new Date().toISOString();

      set((s) => {
        const nextConvsByConn: Record<string, AgentConversation[]> = {};
        for (const [connId, convs] of Object.entries(s.conversationsByConn)) {
          nextConvsByConn[connId] = convs.map((c) =>
            c.id === targetId ? { ...c, title: newTitle, updatedAt: now } : c,
          );
        }

        const nextSearchResults = s.searchResults.map((r) =>
          r.conversationId === targetId ? { ...r, title: newTitle } : r,
        );

        const nextSelectedConv =
          s.selectedConv?.id === targetId
            ? { ...s.selectedConv, title: newTitle, updatedAt: now }
            : s.selectedConv;

        return {
          conversationsByConn: nextConvsByConn,
          searchResults: nextSearchResults,
          selectedConv: nextSelectedConv,
          renameTarget: null,
          renameInput: '',
        };
      });
      return true;
    } catch (err) {
      console.error('[ConversationHistoryManager] confirmRename failed:', getErrorMessage(err));
      set({ renameTarget: null, renameInput: '' });
      return false;
    }
  },

  /**
   * 置顶/取消置顶会话。与 `confirmRename` 同一模式：调 live store 的 action（它负责
   * await 后端 + 改 live 列表），成功后同步历史侧的三块状态。失败不改本地。
   */
  setConversationPinned: async (conversationId: string, pinned: boolean) => {
    try {
      await useConversationStore.getState().setConversationPinned(conversationId, pinned);

      set((s) => {
        const nextConvsByConn: Record<string, AgentConversation[]> = {};
        for (const [connId, convs] of Object.entries(s.conversationsByConn)) {
          nextConvsByConn[connId] = convs.map((c) =>
            c.id === conversationId ? { ...c, pinned } : c,
          );
        }

        const nextSelectedConv =
          s.selectedConv?.id === conversationId
            ? { ...s.selectedConv, pinned }
            : s.selectedConv;

        return {
          conversationsByConn: nextConvsByConn,
          // 搜索结果不动：ConversationSearchResult 里没有 pinned 字段，排序也按
          // 相关度/时间走，置顶不参与（与「置顶只影响列表顺序」的口径一致）。
          selectedConv: nextSelectedConv,
        };
      });
      return true;
    } catch (err) {
      console.error(
        '[ConversationHistoryManager] setConversationPinned failed:',
        getErrorMessage(err),
      );
      return false;
    }
  },

  deleteConversation: async (conversationId: string) => {
    try {
      await useConversationStore.getState().deleteConversation(conversationId);

      set((s) => {
        const nextConvsByConn: Record<string, AgentConversation[]> = {};
        for (const [connId, convs] of Object.entries(s.conversationsByConn)) {
          nextConvsByConn[connId] = convs.filter((c) => c.id !== conversationId);
        }

        const nextSearchResults = s.searchResults.filter((r) => r.conversationId !== conversationId);

        const isCurrentSelected = s.selectedConvId === conversationId;

        return {
          conversationsByConn: nextConvsByConn,
          searchResults: nextSearchResults,
          ...(isCurrentSelected
            ? {
                selectedConvId: null,
                selectedConv: null,
                messages: [],
                activeMatchIds: [],
                matchIndex: 0,
                highlightMessageId: null,
              }
            : {}),
        };
      });
    } catch (err) {
      console.error('[ConversationHistoryManager] deleteConversation failed:', getErrorMessage(err));
    }
  },

  setShowArchived: (value: boolean) => {
    set({ showArchived: value });
    // 搜索已有结果时立即按新口径重搜，不让用户手动再敲一遍
    if (get().debouncedQuery.trim()) {
      void get().performSearch(get().debouncedQuery);
    }
  },

  archiveConversation: async (conversationId: string) => {
    await useConversationStore.getState().archiveConversation(conversationId);
    set((s) => ({
      conversationsByConn: Object.fromEntries(
        Object.entries(s.conversationsByConn).map(([connId, convs]) => [
          connId,
          convs.filter((c) => c.id !== conversationId),
        ]),
      ),
      searchResults: s.searchResults.filter((r) => r.conversationId !== conversationId),
      ...(s.selectedConvId === conversationId
        ? {
            selectedConvId: null,
            selectedConv: null,
            messages: [],
            activeMatchIds: [],
            matchIndex: 0,
            highlightMessageId: null,
          }
        : {}),
    }));
  },

  unarchiveConversation: async (conversationId: string, connectionId: string) => {
    await useConversationStore.getState().unarchiveConversation(conversationId);
    // 恢复后重新拉该连接的默认列表（会话回到原日期分组，不自动选中）
    await get().loadConnectionConversations(connectionId);
  },

  deleteArchivedConversation: async (conversationId: string) => {
    await useConversationStore.getState().deleteArchivedConversation(conversationId);
    set((s) => ({
      searchResults: s.searchResults.filter((r) => r.conversationId !== conversationId),
      ...(s.selectedConvId === conversationId
        ? {
            selectedConvId: null,
            selectedConv: null,
            messages: [],
            activeMatchIds: [],
            matchIndex: 0,
            highlightMessageId: null,
          }
        : {}),
    }));
  },

  loadOrphanGroups: async () => {
    try {
      const groups = await tauri.agentListOrphanConversationGroups();
      set({ orphanGroups: groups });
      return groups;
    } catch (err) {
      console.error('[ConversationHistoryManager] loadOrphanGroups failed:', getErrorMessage(err));
      set({ orphanGroups: [] });
      return [];
    }
  },

  loadOrphanConversations: async (connectionId: string) => {
    try {
      const convs = await tauri.agentListOrphanConversations(connectionId);
      set((s) => ({ orphanConversations: { ...s.orphanConversations, [connectionId]: convs } }));
      return convs;
    } catch (err) {
      console.error(
        '[ConversationHistoryManager] loadOrphanConversations failed:',
        getErrorMessage(err),
      );
      return [];
    }
  },

  reassignOrphan: async (fromConnectionId: string, toConnectionId: string) => {
    const moved = await tauri.agentReassignOrphanConversations(fromConnectionId, toConnectionId);
    // 目标服务器的 live 列表（侧边抽屉）与归档缓存都要刷新，否则转过去的对话要重启才看得到。
    const live = useConversationStore.getState();
    await Promise.all([
      live.loadConnectionConversations(toConnectionId),
      live.loadArchivedConversations(toConnectionId),
    ]).catch((err) =>
      console.warn('[ConversationHistoryManager] 刷新目标服务器会话失败:', getErrorMessage(err)),
    );
    set((s) => {
      const orphanConversations = { ...s.orphanConversations };
      delete orphanConversations[fromConnectionId];
      const leaving = s.selectedConnId === fromConnectionId;
      return {
        orphanConversations,
        searchResults: s.searchResults.filter((r) => r.connectionId !== fromConnectionId),
        ...(leaving
          ? {
              selectedConnId: null,
              selectedConvId: null,
              selectedConv: null,
              messages: [],
              activeMatchIds: [],
              matchIndex: 0,
              highlightMessageId: null,
            }
          : {}),
      };
    });
    await Promise.all([get().loadOrphanGroups(), get().loadConnectionConversations(toConnectionId)]);
    return moved;
  },

  deleteOrphan: async (connectionId: string) => {
    await tauri.agentDeleteOrphanConversations(connectionId);
    set((s) => {
      const orphanConversations = { ...s.orphanConversations };
      delete orphanConversations[connectionId];
      const leaving = s.selectedConnId === connectionId;
      return {
        orphanConversations,
        searchResults: s.searchResults.filter((r) => r.connectionId !== connectionId),
        ...(leaving
          ? {
              selectedConnId: null,
              selectedConvId: null,
              selectedConv: null,
              messages: [],
              activeMatchIds: [],
              matchIndex: 0,
              highlightMessageId: null,
            }
          : {}),
      };
    });
    await get().loadOrphanGroups();
  },

  reset: () => {
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    searchSeq++;
    loadMsgsSeq++;
    loadConvsSeq++;

    set({
      conversationsByConn: {},
      loadingConvs: false,
      showArchived: false,
      orphanGroups: [],
      orphanConversations: {},

      selectedConnId: null,
      selectedConvId: null,
      selectedConv: null,
      messages: [],
      loadingMsgs: false,
      hasEarlierMessages: false,
      hasLaterMessages: false,
      pagingDirection: null,

      searchInput: '',
      debouncedQuery: '',
      searchResults: [],
      loadingSearch: false,

      activeMatchIds: [],
      matchIndex: 0,
      highlightMessageId: null,

      renameTarget: null,
      renameInput: '',
    });
  },
}));

/**
 * 辅助函数：将搜索结果按连接聚合分组
 */
export function groupSearchResultsByConnection(
  searchResults: ConversationSearchResult[],
  connNameById: Map<string, string>,
): GroupedSearchResults[] {
  const groups: GroupedSearchResults[] = [];
  const indexMap = new Map<string, number>();

  for (const r of searchResults) {
    let idx = indexMap.get(r.connectionId);
    if (idx === undefined) {
      idx = groups.length;
      indexMap.set(r.connectionId, idx);
      groups.push({
        connectionId: r.connectionId,
        label: connNameById.get(r.connectionId) || r.connectionId,
        items: [],
      });
    }
    groups[idx].items.push(r);
  }

  return groups;
}

/**
 * 格式化匹配数文案
 */
export function formatMatchCountLabel(count: number): string {
  return count > 200 ? '共 200+ 条匹配' : `共 ${count} 条匹配`;
}

export const conversationHistoryManager = {
  getState: () => useConversationHistoryStore.getState(),
  setState: useConversationHistoryStore.setState,
  subscribe: useConversationHistoryStore.subscribe,
  loadAllConnections: (connections: SavedConnection[]) =>
    useConversationHistoryStore.getState().loadAllConnections(connections),
  loadConnectionConversations: (connectionId: string) =>
    useConversationHistoryStore.getState().loadConnectionConversations(connectionId),
  selectConversation: (conv: AgentConversation | string | null, connId?: string | null) =>
    useConversationHistoryStore.getState().selectConversation(conv, connId),
  openSearchResult: (result: ConversationSearchResult) =>
    useConversationHistoryStore.getState().openSearchResult(result),
  setSearchInput: (input: string) =>
    useConversationHistoryStore.getState().setSearchInput(input),
  clearSearch: () =>
    useConversationHistoryStore.getState().clearSearch(),
  goMatch: (delta: number) =>
    useConversationHistoryStore.getState().goMatch(delta),
  startRename: (conv: AgentConversation) =>
    useConversationHistoryStore.getState().startRename(conv),
  confirmRename: (convId?: string, newTitle?: string) =>
    useConversationHistoryStore.getState().confirmRename(convId, newTitle),
  setConversationPinned: (conversationId: string, pinned: boolean) =>
    useConversationHistoryStore.getState().setConversationPinned(conversationId, pinned),
  deleteConversation: (conversationId: string) =>
    useConversationHistoryStore.getState().deleteConversation(conversationId),
  reset: () =>
    useConversationHistoryStore.getState().reset(),
};
