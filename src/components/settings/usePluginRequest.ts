import { useEffect, useRef, useState } from 'react';
import { getErrorMessage, parseAppError } from '@/lib/errors';
import { newId } from '@/lib/llmRegistry';
import { cancelPluginRequest } from '@/lib/localPlugins';

/** 一个弹层只允许一个在途请求。取消命令返回不代表原命令已经收尾。
 * 成功提交与取消竞争时，以原命令的终态为准，不能把已安装的包显示成未安装。 */
export function usePluginRequest(onConflict: (message: string) => void, active = true) {
  const current = useRef<{ id: string; cancellable: boolean } | null>(null);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [feedback, setFeedback] = useState<{ error: boolean; message: string } | null>(null);

  useEffect(() => {
    if (!active) {
      setBusy(false);
      setCancelling(false);
      setFeedback(null);
      return;
    }
    return () => {
      const task = current.current;
      current.current = null;
      if (task?.cancellable) void cancelPluginRequest(task.id).catch(() => {});
    };
  }, [active]);

  async function run<T>(
    perform: (id: string) => Promise<T>,
    done: (result: T) => void,
    // 密钥链的写入没有对应的取消命令，离开页面只丢弃迟到的 UI 更新。
    { cancellable = true } = {},
  ) {
    if (current.current) return;
    const task = { id: newId(), cancellable };
    current.current = task;
    setBusy(true);
    setFeedback(null);
    try {
      const result = await perform(task.id);
      if (current.current === task) {
        setFeedback(null);
        done(result);
      }
    } catch (err) {
      if (current.current !== task) return;
      const { kind, message } = parseAppError(err);
      if (kind === 'PluginConflict') onConflict(message);
      else setFeedback(kind === 'Cancelled'
        ? { error: false, message: '已取消' }
        : { error: true, message });
    } finally {
      if (current.current === task) {
        current.current = null;
        setBusy(false);
        setCancelling(false);
      }
    }
  }

  async function cancel() {
    const task = current.current;
    if (!task?.cancellable || cancelling) return;
    setCancelling(true);
    try {
      const found = await cancelPluginRequest(task.id);
      if (!found && current.current === task) setCancelling(false);
    } catch (err) {
      if (current.current !== task) return;
      setFeedback({ error: true, message: getErrorMessage(err) });
      setCancelling(false);
    }
  }

  return { run, cancel, busy, cancelling, feedback, clear: () => setFeedback(null) };
}
