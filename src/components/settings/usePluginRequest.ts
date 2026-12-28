import { useEffect, useRef, useState } from 'react';
import { getErrorMessage, parseAppError } from '@/lib/errors';
import { newId } from '@/lib/llmRegistry';
import { cancelPluginRequest } from '@/lib/localPlugins';

/** 一个弹层只允许一个在途请求。取消命令返回不代表原命令已经收尾。
 * 成功提交与取消竞争时，以原命令的终态为准，不能把已安装的包显示成未安装。 */
export function usePluginRequest(onConflict: (message: string) => void, active = true) {
  const current = useRef<string | null>(null);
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
      const id = current.current;
      current.current = null;
      if (id) void cancelPluginRequest(id).catch(() => {});
    };
  }, [active]);

  async function run<T>(perform: (id: string) => Promise<T>, done: (result: T) => void) {
    if (current.current) return;
    const id = newId();
    current.current = id;
    setBusy(true);
    setFeedback(null);
    try {
      const result = await perform(id);
      if (current.current === id) {
        setFeedback(null);
        done(result);
      }
    } catch (err) {
      if (current.current !== id) return;
      const { kind, message } = parseAppError(err);
      if (kind === 'PluginConflict') onConflict(message);
      else setFeedback(kind === 'Cancelled'
        ? { error: false, message: '已取消' }
        : { error: true, message });
    } finally {
      if (current.current === id) {
        current.current = null;
        setBusy(false);
        setCancelling(false);
      }
    }
  }

  async function cancel() {
    const id = current.current;
    if (!id || cancelling) return;
    setCancelling(true);
    try {
      const found = await cancelPluginRequest(id);
      if (!found && current.current === id) setCancelling(false);
    } catch (err) {
      if (current.current !== id) return;
      setFeedback({ error: true, message: getErrorMessage(err) });
      setCancelling(false);
    }
  }

  return { run, cancel, busy, cancelling, feedback, clear: () => setFeedback(null) };
}
