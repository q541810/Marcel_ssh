import { useEffect, useRef, useState } from 'react';
import { getErrorMessage, parseAppError } from '@/lib/errors';
import { newId } from '@/lib/llmRegistry';
import { cancelPendingPluginRequest } from '@/lib/localPlugins';
import { useMessagePluginState } from '@/hooks/messagePluginState';

interface Task {
  id: string;
  cancellable: boolean;
  cancelling: boolean;
  request?: Promise<unknown>;
}

/** 一个弹层只允许一个在途请求。取消命令返回不代表原命令已经收尾。
 * 成功提交与取消竞争时，以原命令的终态为准，不能把已安装的包显示成未安装。 */
export function usePluginRequest(onConflict: (message: string) => void, active = true, cacheKey?: string) {
  const current = useRef<Task | null>(null);
  const [pending, setPending] = useState<'login' | 'work' | 'fixed' | null>(null);
  const [cancelling, setCancelling] = useState(false);
  // 只缓存行内操作的最终提示。请求编号、Promise 和取消句柄不跟随虚拟列表重建。
  const [feedback, setFeedback] = useMessagePluginState<{ error: boolean; message: string } | null>(
    cacheKey, 'feedback', null,
  );

  useEffect(() => {
    if (!active) {
      setPending(null);
      setCancelling(false);
      setFeedback(null);
      return;
    }
    return () => {
      const task = current.current;
      current.current = null;
      if (task?.cancellable && !task.cancelling && task.request) {
        cancelPendingPluginRequest(task.id, task.request);
      }
    };
  }, [active, setFeedback]);

  async function run<T>(
    perform: (id: string) => Promise<T>,
    done: (result: T) => void,
    // 密钥链的写入没有对应的取消命令，离开页面只丢弃迟到的 UI 更新。
    { cancellable = true, login = false, success = '' } = {},
  ): Promise<boolean> {
    if (current.current || !active) return false;
    const task: Task = { id: newId(), cancellable, cancelling: false };
    current.current = task;
    setPending(!cancellable ? 'fixed' : login ? 'login' : 'work');
    setFeedback(null);
    try {
      const pending = perform(task.id);
      task.request = pending;
      const result = await pending;
      if (current.current !== task) return false;
      setFeedback(success ? { error: false, message: success } : null);
      done(result);
      return true;
    } catch (err) {
      if (current.current !== task) return false;
      const { kind, message } = parseAppError(err);
      if (kind === 'PluginConflict') onConflict(message);
      else setFeedback(kind === 'Cancelled'
        ? { error: false, message: '已取消' }
        : { error: true, message });
      return false;
    } finally {
      if (current.current === task) {
        current.current = null;
        setPending(null);
        setCancelling(false);
      }
    }
  }

  function cancel() {
    const task = current.current;
    if (!task?.cancellable || task.cancelling || !task.request) return;
    task.cancelling = true;
    setCancelling(true);
    cancelPendingPluginRequest(task.id, task.request, (err) => {
      if (current.current !== task) return;
      task.cancelling = false;
      setFeedback({ error: true, message: getErrorMessage(err) });
      setCancelling(false);
    });
  }

  return {
    run, cancel, busy: !!pending, login: pending === 'login', cancellable: pending !== 'fixed', cancelling, feedback,
    clear: () => setFeedback(null),
  };
}
