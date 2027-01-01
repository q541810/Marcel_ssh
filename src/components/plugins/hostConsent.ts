import { useSyncExternalStore } from 'react';
import type { HostOperation } from '@/lib/pluginHost';
import type { UiRegistration } from '@/lib/pluginUi';
import { uiToken } from '@/lib/pluginUiRegistry';

// 生存期取自当前宿主目标。切换主对话、重连或离开文件夹时即使又切回来也是新目标。
// 这里只有已点过的操作名。每次操作的令牌独立签发，既不跨表单缓存，也不交给插件。
type Session = { grants: Map<string, AbortController>; listeners: Set<() => void>; version: number };
const sessions = new WeakMap<AbortSignal, Session>();

function sessionFor(signal: AbortSignal) {
  let session = sessions.get(signal);
  if (!session) {
    session = { grants: new Map(), listeners: new Set(), version: 0 };
    sessions.set(signal, session);
    const grants = session.grants;
    signal.addEventListener('abort', () => {
      grants.forEach((controller) => controller.abort());
      grants.clear();
    }, { once: true });
  }
  return session;
}

export function useHostConsent(entry: UiRegistration, lifetime?: AbortSignal) {
  const target = lifetime && entry.requestableOperations?.length && !lifetime.aborted
    ? lifetime : undefined;
  useSyncExternalStore((listen) => {
    if (!target || target.aborted) return () => {};
    const session = sessionFor(target);
    session.listeners.add(listen);
    return () => session.listeners.delete(listen);
  }, () => (target && sessions.get(target)?.version) ?? 0, () => 0);
  const keyFor = (op: HostOperation) => JSON.stringify([uiToken(entry), op]);
  function get(op: HostOperation) {
    if (!target || target.aborted) return;
    const signal = sessions.get(target)?.grants.get(keyFor(op))?.signal;
    return signal && !signal.aborted ? signal : undefined;
  }
  function change(op: HostOperation, allow: boolean) {
    if (!target || target.aborted) return;
    const session = sessionFor(target);
    const key = keyFor(op);
    if (allow) {
      if (!session.grants.has(key)) session.grants.set(key, new AbortController());
    } else {
      session.grants.get(key)?.abort();
      session.grants.delete(key);
    }
    session.version++;
    session.listeners.forEach((notify) => notify());
    return get(op);
  }
  return { get, change };
}
