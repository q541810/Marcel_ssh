import { useEffect, useMemo, useReducer, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import { subscribePluginChanges } from '@/lib/localPlugins';
import { hasModuleHost, requestFileOrder } from '@/lib/pluginModules';
import {
  DEFAULT_FILE_ORDER, sortFileEntries, visibleFileEntries, type FileOrderEntry, type FileOrderKey,
} from '@/lib/sftpFileOpen';

type Decision = {
  request: object;
  keys?: readonly FileOrderKey[];
  error?: string;
};

/**
 * 目录快照、过滤或本机选择变化才询问一次。请求身份不出宿主，即使两次条目数相同，
 * 新目录也不能在等待期间沿用上一份结果。尚未取到目录时传 undefined，而非一个空目录。
 */
export function useFileOrder<T extends FileOrderEntry>(
  entries: readonly T[] | undefined,
  showHidden: boolean,
  { active = true, source = entries }: { active?: boolean; source?: object } = {},
) {
  const hosted = hasModuleHost();
  const [version, retry] = useReducer((current: number) => current + 1, 0);
  const [decision, setDecision] = useState<Decision>();
  const filtered = useMemo(() => entries && visibleFileEntries(entries, showHidden), [entries, showHidden]);
  const count = filtered?.length;
  const request = useMemo(
    () => hosted && count !== undefined ? { source, version, showHidden, count } : null,
    [hosted, source, showHidden, count, version],
  );

  const current = decision?.request === request ? decision : undefined;
  // 隐藏页保留已排好的行和滚动位置，但仍要使撤权前的结果失效，回到前台时再请求。
  useEffect(() => {
    if (hosted) return subscribePluginChanges(() => retry());
  }, [hosted]);

  useEffect(() => {
    if (!request || !active || current) return;
    const controller = new AbortController();
    const { signal } = controller;
    void requestFileOrder(request.showHidden, request.count, signal).then(
      (keys) => {
        if (!signal.aborted) setDecision({ request, keys });
      },
      (err) => {
        if (!signal.aborted) setDecision({ request, error: `文件排序失败：${getErrorMessage(err)}` });
      },
    );
    return () => controller.abort();
  }, [request, active, current]);

  const keys = hosted ? current?.keys : DEFAULT_FILE_ORDER;
  const ordered = useMemo(
    () => filtered && keys ? sortFileEntries(filtered, true, keys) : [],
    [filtered, keys],
  );
  return {
    entries: ordered,
    ready: !!filtered && !!keys,
    pending: !!request && !current,
    error: current?.error,
    retry,
  };
}
