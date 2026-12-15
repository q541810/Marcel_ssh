import type { StateCreator } from 'zustand';
import { agentSearchConversations } from '@/lib/tauri';
import { getErrorMessage } from '@/lib/errors';
import type { ConversationHistoryStore } from './conversationHistoryManager';

export interface HistoryFilter {
  connectionId?: string;
  conversationId?: string;
  from?: string;
  through?: string;
}

export interface HistorySearchState {
  filter: HistoryFilter;
  moreResults: boolean;
  searchError: string | null;
}

export interface HistorySearchActions {
  setFilter: (patch: HistoryFilter) => void | Promise<void>;
  loadMoreResults: () => Promise<void>;
  resetSearch: () => void;
  enterCurrentSearch: (conversationId: string) => () => void;
}

const PAGE = 40;

// 日期控件给的是本地日历日。截止日包含当天，下一天的零点不计，跨夏令时也一样。
function boundary(day?: string, next = false) {
  if (!day) return undefined;
  const date = new Date(day + 'T00:00:00');
  if (next) date.setDate(date.getDate() + 1);
  return date.toISOString();
}

export function hasSearch(query: string, filter: HistoryFilter) {
  return !!(query.trim() || filter.from || filter.through);
}

type Actions = HistorySearchActions &
  Pick<
    ConversationHistoryStore,
    'setSearchInput' | 'performSearch' | 'clearSearch' | 'setShowArchived'
  >;

export const createHistorySearch: (
  set: Parameters<StateCreator<ConversationHistoryStore>>[0],
  get: () => ConversationHistoryStore,
) => HistorySearchState & Actions = (set, get) => {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let revision = 0;
  function invalidate() {
    clearTimeout(timer);
    revision++;
    get().clearSelectedConversation();
    set({ searchResults: [], searchError: null, moreResults: false, loadingSearch: false });
  }

  async function run(query: string, append = false) {
    const { filter, showArchived, searchResults } = get();
    const token = ++revision;
    const previous = append ? searchResults : [];
    set({ loadingSearch: true, searchError: null, debouncedQuery: query });
    try {
      if (filter.from && filter.through && filter.from > filter.through) {
        throw new Error('结束日期不能早于开始日期');
      }
      const page = await agentSearchConversations(query, filter.connectionId, showArchived, {
        conversationId: filter.conversationId,
        from: boundary(filter.from),
        until: boundary(filter.through, true),
        offset: previous.length,
        limit: PAGE + 1,
      });
      if (revision !== token) return;
      const rows = new Map(previous.map((r) => [r.conversationId, r]));
      for (const item of page.slice(0, PAGE)) rows.set(item.conversationId, item);
      set({
        searchResults: [...rows.values()],
        moreResults: page.length > PAGE && rows.size > previous.length,
        loadingSearch: false,
      });
      if (filter.conversationId && page.length) await get().openSearchResult(page[0]);
    } catch (error) {
      if (revision === token) set({ loadingSearch: false, searchError: getErrorMessage(error) });
    }
  }

  function change(input: string, wait = false) {
    invalidate();
    const q = input.trim();
    const active = hasSearch(q, get().filter);
    set({ searchInput: input, debouncedQuery: q, loadingSearch: active });
    if (!active) return;
    if (wait) timer = setTimeout(() => void run(q), 180);
    else return run(q);
  }

  return {
    filter: {},
    moreResults: false,
    searchError: null,
    setSearchInput: (input) => {
      change(input, true);
    },
    performSearch: async (input) => {
      await change(input);
    },
    loadMoreResults: async () => {
      const state = get();
      if (!state.loadingSearch && state.moreResults) await run(state.debouncedQuery, true);
    },
    setFilter: (patch) => {
      set((s) => ({ filter: { ...s.filter, ...patch } }));
      return change(get().searchInput);
    },
    setShowArchived: (value) => {
      set({ showArchived: value });
      change(get().searchInput);
    },
    clearSearch: () => {
      change('');
    },
    // 手机的二级搜索暂时占用消息预览，返回时还原已翻过的结果，不重新拉第一页。
    enterCurrentSearch: (conversationId) => {
      const {
        filter,
        searchInput,
        debouncedQuery,
        searchResults,
        moreResults,
        searchError,
        loadingSearch,
        showArchived,
        selectedConnId,
      } = get();
      invalidate();
      set({ filter: { conversationId }, searchInput: '', debouncedQuery: '', showArchived: false });
      return () => {
        invalidate();
        set({
          filter,
          searchInput,
          debouncedQuery,
          searchResults,
          moreResults,
          searchError,
          showArchived,
          selectedConnId,
        });
        if (loadingSearch) void run(debouncedQuery, searchResults.length > 0);
      };
    },
    resetSearch: () => {
      invalidate();
      set({ filter: {}, searchInput: '', debouncedQuery: '', showArchived: false });
    },
  };
};
