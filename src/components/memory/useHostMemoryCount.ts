import { useEffect, useState } from 'react';
import * as memoryApi from '@/lib/memoryApi';

/** 删除连接只处理内置记忆；即便内置库为空，也要告知可能另存的插件数据。 */
export function useHostMemoryCount(connectionId: string | null) {
  const [result, setResult] = useState<memoryApi.ConnectionMemoryCount & { id: string }>();
  useEffect(() => {
    setResult(undefined);
    if (!connectionId) return;
    let alive = true;
    memoryApi
      .memoryCountForConnection(connectionId)
      .then((info) => {
        if (alive) setResult({ ...info, id: connectionId });
      })
      .catch(() => {
        /* 数不出来就不提供这个选项：记忆照常留在「已删除的连接」里 */
      });
    return () => {
      alive = false;
    };
  }, [connectionId]);
  const current = result?.id === connectionId ? result : undefined;
  const count = current?.count ?? 0;
  return {
    count,
    label: `同时删除这台机器的 ${count} 条内置记忆`,
    keepHint: '保留后可在「设置 → 记忆 → 内置记忆管理 → 已删除的连接」查看',
    pluginNotice: current?.pluginAvailable
      ? '插件记忆会单独保留。如需删除，请先取消，到对应记忆库处理后再移除连接。'
      : null,
  };
}
