import { invoke } from '@tauri-apps/api/core';
import { subscribeTauriEvent, waitForTauriSubscription } from './tauriEvent';

/** 只允许发起申请；实际授权由宿主按插件修订、账号、来源和方法管理。 */
export const NETWORK_REQUEST = 'network.request';
export const CREDENTIALS_LOCAL = 'credentials.local';
export const NETWORK_RESPONSE_HEADERS = 'network.responseHeaders';

/** 资源声明与申请权限一一对应；声明顺序不影响校验。 */
export const resourcePermissions = [
  ['network', NETWORK_REQUEST],
  ['credentials', CREDENTIALS_LOCAL],
  ['responseHeaders', NETWORK_RESPONSE_HEADERS],
] as const;
export type PluginResource = (typeof resourcePermissions)[number][0];

const changed = 'plugin-resource-changed';

interface NetworkTarget {
  origin: string;
  method: string;
}

export interface ResourceRequest extends NetworkTarget {
  ticket: string;
  pluginId: string;
  pluginName: string;
  revision: string;
}

export interface ResourceGrant extends NetworkTarget {
  token: string;
}

export type ResourceDecision = 'deny' | 'once' | 'session';
export interface ResourceList<T> {
  items: T[];
  checking: boolean;
  failed: boolean;
}

/** 通知只表示原快照失效。先订阅再读，避免首次加载和回到前台时丢失变更。 */
function watchResources<T>(read: () => Promise<T[]>, update: (state: ResourceList<T>) => void) {
  let active = true;
  let sequence = 0;
  let snapshot: ResourceList<T> = { items: [], checking: true, failed: false };
  let unsubscribe: (() => void) | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;

  async function refresh() {
    if (!active) return;
    const version = ++sequence;
    snapshot = { items: snapshot.items, checking: true, failed: false };
    update(snapshot);
    try {
      const items = await read();
      if (!active || sequence !== version) return;
      snapshot = { items, checking: false, failed: false };
    } catch {
      if (!active || sequence !== version) return;
      snapshot = { items: [], checking: false, failed: true };
    }
    update(snapshot);
  }

  async function connect() {
    unsubscribe?.();
    unsubscribe = subscribeTauriEvent<null>(changed, () => { void refresh(); });
    const ready = await waitForTauriSubscription(changed);
    if (!active) return;
    if (!ready) retry = setTimeout(connect, 5000);
    void refresh();
  }

  function resume() {
    if (document.visibilityState === 'visible') void refresh();
  }

  document.addEventListener('visibilitychange', resume);
  void connect();
  return {
    refresh,
    current: () => active && !snapshot.checking && !snapshot.failed,
    dispose() {
      active = false;
      document.removeEventListener('visibilitychange', resume);
      clearTimeout(retry);
      unsubscribe?.();
    },
  };
}

function sameRequest(a: ResourceRequest, b: ResourceRequest) {
  return a.ticket === b.ticket && a.pluginId === b.pluginId && a.pluginName === b.pluginName &&
    a.revision === b.revision && a.origin === b.origin && a.method === b.method;
}

/** 一张票只交付用户明确选择的决定。已发出的允许即使失联也不能自动重发。 */
export function watchResourceRequests(update: (state: ResourceList<ResourceRequest>) => void, onReplyFailure: () => void) {
  let waiting: ResourceRequest[] = [];
  let active = true;
  const submitted = new Set<string>();
  const observer = watchResources(() => invoke<ResourceRequest[]>('plugin_resource_requests'), (state) => {
    if (!state.checking) {
      const byTicket = new Map(state.items.map((item) => [item.ticket, item]));
      for (const ticket of submitted) {
        if (!byTicket.delete(ticket) && !state.failed) submitted.delete(ticket);
      }
      // 同一张票仍有效时保持原来的核对顺序；目标变了必须重新展开，不能沿用旧按钮。
      waiting = waiting.filter((item) => {
        const next = byTicket.get(item.ticket);
        return next && sameRequest(item, next) && byTicket.delete(item.ticket);
      });
      waiting.push(...byTicket.values());
    }
    update({ ...state, items: waiting });
  });

  async function reply(item: ResourceRequest, decision: ResourceDecision) {
    if (!observer.current() || waiting[0] !== item) return;
    const { ticket } = item;
    submitted.add(ticket);
    waiting = waiting.slice(1);
    update({ items: waiting, checking: false, failed: false });
    try {
      await invoke<void>('plugin_resource_reply', { ticket, decision });
    } catch {
      if (!active) return;
      submitted.delete(ticket);
      onReplyFailure();
    }
    void observer.refresh();
  }

  return {
    reply,
    refresh: observer.refresh,
    dispose() {
      active = false;
      observer.dispose();
      for (const { ticket } of waiting) {
        void invoke<void>('plugin_resource_reply', { ticket, decision: 'deny' }).catch(() => {});
      }
      waiting = [];
    },
  };
}

export function watchResourceGrants(id: string, revision: string, update: (state: ResourceList<ResourceGrant>) => void) {
  return watchResources(() => invoke<ResourceGrant[]>('plugin_resource_grants', { id, revision }), update);
}

export function revokeResourceGrant(id: string, revision: string, token: string) {
  return invoke<void>('plugin_resource_revoke', { id, revision, token });
}
