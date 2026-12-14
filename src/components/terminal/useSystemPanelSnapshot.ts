import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import type { Session } from '@/lib/types';
import { useSessionStore } from '@/stores/sessionStore';

/** 切标签和原地重连都要卸载旧表格及其挂在 document.body 的菜单、确认框。 */
export function systemPanelKey(session: Session): string {
  return JSON.stringify([session.id, session.connectionEpoch, session.createdAt]);
}

type Snapshot<T> = { data: T; isCurrent: () => boolean };

export function useSystemPanelSnapshot<T>(
  session: Session,
  read: (sessionId: string, isCurrent: () => boolean) => Promise<T>,
) {
  const sessionId = session.id;
  const key = systemPanelKey(session);
  const revision = useRef(0);
  const [snapshot, setSnapshot] = useState<Snapshot<T> | null>(null);
  const [error, setError] = useState<string | null>(null);

  const reload = useCallback(async () => {
    const request = ++revision.current;
    // 事件回调可能早于 React 的重渲染，不能只信本次 render 捕获的 session。
    const isCurrent = () => {
      const active = useSessionStore.getState().getActiveSession();
      return revision.current === request && active?.status === 'connected' && systemPanelKey(active) === key;
    };
    if (!isCurrent()) return;
    setSnapshot(null);
    setError(null);
    try {
      const data = await read(sessionId, isCurrent);
      if (isCurrent()) setSnapshot({ data, isCurrent });
    } catch (err) {
      if (isCurrent()) setError(`加载失败：${getErrorMessage(err)}`);
    }
  }, [key, sessionId, read]);

  useLayoutEffect(() => {
    void reload();
    return () => { revision.current++; };
  }, [reload]);

  return { snapshot, loading: !snapshot && !error, error, setError, reload };
}
