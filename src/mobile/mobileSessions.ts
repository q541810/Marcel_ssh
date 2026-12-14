import { create } from 'zustand';
import { requestMobileTab, type MobileTabId } from '@/lib/mobileTabs';
import { useSessionStore } from '@/stores/sessionStore';
import { reconcileTabs, type MobileTabInfo, type SessionDeck } from './sessionUi';

interface Workspace {
  deck: SessionDeck;
  panel: { connection?: string; close?: string } | null;
  listing: boolean;
  fileView?: { owner: string; target: string };
  reconnectId?: string;
  show: (panel?: Workspace['panel']) => void;
  update: (id: string, changes: Partial<MobileTabInfo>) => void;
  reorder: (order: string[]) => void;
}

// 只存标签的显示信息；会话、任务和对话仍用共用仓，生命周期由 sessionStore 驱动。
export const useMobileSessions = create<Workspace>((set) => ({
  deck: { order: [], tabs: {} },
  panel: null,
  listing: false,
  show: (panel = {}) => set({ panel }),
  update: (id, changes) =>
    set(({ deck }) => {
      const tab = deck.tabs[id];
      if (
        !tab ||
        Object.entries(changes).every(([key, value]) => tab[key as keyof MobileTabInfo] === value)
      )
        return {};
      return { deck: { ...deck, tabs: { ...deck.tabs, [id]: { ...tab, ...changes } } } };
    }),
  reorder: (order) =>
    set(({ deck }) => {
      if (
        order.length !== deck.order.length ||
        new Set(order).size !== order.length ||
        order.some((id) => !deck.tabs[id])
      )
        return {};
      return { deck: { ...deck, order } };
    }),
}));

export function watchMobileSessions() {
  const sync = () => {
    const state = useMobileSessions.getState();
    const deck = reconcileTabs(state.deck, useSessionStore.getState().sessions);
    if (state.deck !== deck)
      useMobileSessions.setState({ deck, ...(!deck.order.length && { panel: null }) });
  };
  sync();
  return useSessionStore.subscribe(sync);
}

export function rememberMobilePage(tab: MobileTabId) {
  const id = useSessionStore.getState().activeSessionId;
  if (tab === 'terminal' && useMobileSessions.getState().listing) return;
  if (id && tab !== 'settings') useMobileSessions.getState().update(id, { page: tab });
}

export function activateMobileSession(id: string, page?: MobileTabId) {
  const store = useSessionStore.getState();
  if (!store.sessions[id]) return;
  const { deck, show } = useMobileSessions.getState();
  show(null);
  // 即使点的是当前会话，明确选择标签也应退出临时浏览的其他位置。
  useMobileSessions.setState({ listing: false, fileView: undefined });
  store.setActiveSession(id);
  window.dispatchEvent(new Event('mobile:leave-connections'));
  requestMobileTab(page ?? deck.tabs[id]?.page ?? 'terminal');
}

export function requestMobileReconnect(id: string) {
  useMobileSessions.setState({ reconnectId: id });
}

export function openConnectionList() {
  useMobileSessions.getState().show(null);
  useMobileSessions.setState({ listing: true });
  requestMobileTab('terminal');
  window.dispatchEvent(new Event('mobile:show-connections'));
}
