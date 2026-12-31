import { useCallback, useEffect, useRef, useState } from 'react';
import { getErrorMessage, parseAppError } from '@/lib/errors';
import { scopeOf, type MemoryItem, type MemoryOverview, type MemoryWriteOp } from '@/lib/memory';
import * as memoryApi from '@/lib/memoryApi';
import { useMemoryStore } from '@/stores/memoryStore';

export interface ManagedPlugin {
  id: string;
  target: memoryApi.PluginMemoryTarget;
  name: string;
}

/** 每个面板只持有自己的读取、修改、复制请求。关闭或切库后，旧回包不能继续完成界面动作。 */
export function usePluginMemoryTask() {
  const current = useRef<string>();
  const [busy, setBusy] = useState(false);
  const cancel = useCallback(() => {
    const id = current.current;
    if (id) {
      current.current = undefined;
      setBusy(false);
      void memoryApi.memoryPluginCancel(id).catch(() => {});
    }
  }, []);
  useEffect(() => cancel, [cancel]);
  const run = useCallback(async <T,>(request: (requestId: string) => Promise<T>) => {
    if (current.current) throw new Error('正在更改记忆，请稍候再试。');
    const requestId = crypto.randomUUID();
    current.current = requestId;
    setBusy(true);
    try {
      const result = await request(requestId);
      if (current.current === requestId) return result;
    } catch (err) {
      if (current.current === requestId) throw err;
    } finally {
      if (current.current === requestId) {
        current.current = undefined;
        setBusy(false);
      }
    }
    return undefined;
  }, []);
  return { run, busy, cancel };
}

/** 插件记忆仅保留在当前选择对应的组件中。不能覆盖连接列表的内置计数或写入内置撤销日志。 */
export function usePluginMemory(plugin: ManagedPlugin | undefined) {
  const [overview, setOverview] = useState<MemoryOverview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [stopped, setStopped] = useState(false);
  const revision = useMemoryStore((s) => plugin ? s.revision : 0);
  const [retry, setRetry] = useState(0);
  const reload = useCallback(() => {
    setStopped(false);
    setRetry((n) => n + 1);
  }, []);
  const target = plugin?.target;
  const { run, cancel, busy } = usePluginMemoryTask();
  useEffect(() => {
    if (!target) return;
    useMemoryStore.getState().init();
    let active = true;
    setError(null);
    void run((requestId) => memoryApi.memoryPluginOverview({ ...target, requestId }))
      .then((result) => { if (active && result) setOverview(result); })
      .catch((err) => {
        if (!active) return;
        setOverview(null);
        setError(getErrorMessage(err));
      });
    return () => {
      active = false;
      cancel();
    };
  }, [target, revision, retry, run, cancel]);

  const write = usePluginMemoryTask();
  const apply = async (op: MemoryWriteOp, previous: MemoryItem | null) => {
    if (!target) throw new Error('请先选择记忆插件。');
    setStopped(false);
    try {
      await write.run((requestId) => memoryApi.memoryPluginApply(
        { ...target, requestId }, op, previous ? scopeOf(previous) : undefined,
      ));
    } catch (err) {
      if (parseAppError(err).kind !== 'Cancelled') setRetry((n) => n + 1);
      throw err;
    }
  };
  return {
    overview, error, busy, reload,
    stopReading: () => {
      cancel();
      setError('已停止读取。');
    },
    plugin: plugin ? {
      ...plugin, apply, writing: write.busy, stopped,
      stopWriting: () => {
        write.cancel();
        setStopped(true);
      },
    } : undefined,
  };
}

export type PluginLibrary = NonNullable<ReturnType<typeof usePluginMemory>['plugin']>;
