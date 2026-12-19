import { create } from 'zustand';
import { requestMobileTab, type MobileTabId } from '@/lib/mobileTabs';
import { useSessionStore } from '@/stores/sessionStore';
import { linuxInventory, useLinuxStore } from '@/stores/linuxStore';
import { sessionConversationBindingManager } from '@/stores/sessionConversationBindingManager';
import type { Session } from '@/lib/types';
import { canReconnectSession, reconcileTabs, type MobileTabInfo, type SessionDeck } from './sessionUi';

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

const linuxTabsKey = 'marcel-mobile-linux-tabs';
type RememberedTab = Pick<Session, 'id' | 'connectionId' | 'createdAt'> & {
  linuxId: string;
  tab: Pick<MobileTabInfo, 'ordinal' | 'label' | 'page'>;
};

function readLinuxTabs(): RememberedTab[] {
  try {
    const value = JSON.parse(localStorage.getItem(linuxTabsKey) ?? '[]');
    if (Array.isArray(value)) {
      return value.filter(
        (item) =>
          typeof item?.id === 'string' &&
          typeof item.linuxId === 'string' &&
          typeof item.connectionId === 'string' &&
          typeof item.createdAt === 'string' &&
          Number.isSafeInteger(item.tab?.ordinal) &&
          item.tab.ordinal > 0 &&
          (item.tab.label === undefined || typeof item.tab.label === 'string') &&
          (item.tab.page === undefined || ['terminal', 'agent', 'files'].includes(item.tab.page)),
      );
    }
  } catch {
    // The rest of the session manager does not rely on WebView storage.
  }
  return [];
}

function restoreLinuxTabs() {
  const store = useSessionStore.getState();
  if (Object.keys(store.sessions).length) return;
  const saved = readLinuxTabs();
  if (!saved.length) return;
  const sessions: Record<string, Session> = {};
  const deck: SessionDeck = { order: [], tabs: {} };
  for (const { id, linuxId, connectionId, createdAt, tab } of saved) {
    if (Object.prototype.hasOwnProperty.call(sessions, id)) continue;
    sessions[id] = {
      id, linuxId, connectionId, createdAt,
      configId: `linux:${linuxId}`,
      status: 'disconnected',
      remotePlatform: 'linux',
    };
    deck.order.push(id);
    deck.tabs[id] = { ordinal: tab.ordinal, label: tab.label, page: tab.page };
  }
  // Restore presentation only. Cold launch stays on the connection list and never opens a shell.
  useMobileSessions.setState({ deck, listing: true });
  useSessionStore.setState({ sessions, activeSessionId: deck.order[0] });
}

export function watchMobileSessions() {
  restoreLinuxTabs();
  let lastSaved: string | undefined;
  const save = () => {
    const { deck } = useMobileSessions.getState();
    const { sessions } = useSessionStore.getState();
    const tabs: RememberedTab[] = deck.order.flatMap((id) => {
      const session = sessions[id];
      if (!session?.linuxId) return [];
      const { linuxId, connectionId, createdAt } = session;
      const { ordinal, label, page } = deck.tabs[id];
      return [{ id, linuxId, connectionId, createdAt, tab: { ordinal, label, page } }];
    });
    const json = JSON.stringify(tabs);
    if (json === lastSaved) return;
    lastSaved = json;
    try {
      if (tabs.length) localStorage.setItem(linuxTabsKey, json);
      else localStorage.removeItem(linuxTabsKey);
    } catch {
      // Session switching still works without storage.
    }
  };
  const sync = () => {
    const state = useMobileSessions.getState();
    const deck = reconcileTabs(state.deck, useSessionStore.getState().sessions);
    if (state.deck !== deck)
      useMobileSessions.setState({ deck, ...(!deck.order.length && { panel: null }) });
    save();
  };
  const reconcileLinux = () => {
    const inventory = linuxInventory(useLinuxStore.getState().runtime);
    if (!inventory) return;
    const environments = new Map(inventory.map((env) => [env.id, env]));
    const store = useSessionStore.getState();
    for (const session of Object.values(store.sessions)) {
      if (!session.linuxId) continue;
      const env = environments.get(session.linuxId);
      if (!env) {
        // Let the native transport report the end of any live or still-opening session first.
        if (!canReconnectSession(session)) continue;
        void store.disconnect(session.id).then(() => {
          if (session.configId) {
            sessionConversationBindingManager.onSessionDisconnected(session.id, session.configId);
          }
        });
      } else if (session.connectionId !== env.name) {
        useSessionStore.setState(({ sessions }) => ({
          sessions: { ...sessions, [session.id]: { ...sessions[session.id], connectionId: env.name } },
        }));
      }
    }
  };
  sync();
  const offSessions = useSessionStore.subscribe((next, prev) => {
    sync();
    const newlyOffline = Object.values(next.sessions).some(
      (session) => session.linuxId && canReconnectSession(session) &&
        session.status !== prev.sessions[session.id]?.status,
    );
    if (newlyOffline) reconcileLinux();
  });
  const offDeck = useMobileSessions.subscribe((next, prev) => {
    if (next.deck !== prev.deck) save();
  });
  const offLinux = useLinuxStore.subscribe((next, prev) => {
    if (next.runtime !== prev.runtime) reconcileLinux();
  });
  reconcileLinux();
  return () => {
    offSessions();
    offDeck();
    offLinux();
  };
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

/** Only explicit selection in the session switcher opens a disconnected local shell. */
export function selectMobileSession(id: string) {
  const session = useSessionStore.getState().sessions[id];
  if (!session) return;
  activateMobileSession(id);
  if (session.linuxId && canReconnectSession(session)) requestMobileReconnect(id);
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
