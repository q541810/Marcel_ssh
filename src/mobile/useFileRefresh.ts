import { useEffect, useRef } from 'react';
import { useTransferStore, type StoredTransferItem } from '@/stores/transferStore';
import { parentPath } from './filesUi';

function targetPath(item: StoredTransferItem, sessionId: string, linuxId?: string) {
  if (item.kind === 'download') {
    if (item.peer?.peerId === sessionId || (linuxId && linuxId === item.linux?.linuxId)) {
      return item.localPath;
    }
  } else if (item.sessionId === sessionId) {
    return item.remotePath;
  }
}

// 传输可能由另一页、传输中心重试或 Agent 发起。只让目标目录失效，
// 未访问的标签不请求 SFTP，后台标签等回到前台再合并刷新。
export function useFileRefresh(
  sessionId: string,
  linuxId: string | undefined,
  path: string,
  visible: boolean,
  load: (path: string) => Promise<void>,
) {
  const pending = useRef<string>();
  useEffect(() => {
    if (!sessionId) return;
    const key = JSON.stringify([sessionId, path]);
    const refresh = () => {
      if (visible && !document.hidden) {
        pending.current = undefined;
        void load(path);
      } else {
        pending.current = key;
      }
    };
    const onResume = () => {
      if (document.hidden) return;
      // 从系统文件选择器或编辑器返回时，Debian 的共享目录也可能有变化。
      if (linuxId || pending.current === key) refresh();
    };
    if (visible && pending.current === key) refresh();
    document.addEventListener('visibilitychange', onResume);
    const unsubscribe = useTransferStore.subscribe(({ items, order }, prev) => {
      if (items === prev.items) return;
      for (const id of order) {
        const item = items[id];
        if (item?.status !== 'done' || prev.items[id]?.status === 'done') continue;
        const dest = targetPath(item, sessionId, linuxId);
        if (dest && parentPath(dest) === path) {
          refresh();
          break;
        }
      }
    });
    return () => {
      unsubscribe();
      document.removeEventListener('visibilitychange', onResume);
    };
  }, [sessionId, linuxId, path, visible, load]);
}
