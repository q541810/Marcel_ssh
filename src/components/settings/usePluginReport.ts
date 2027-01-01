import { useCallback, useEffect, useRef, useState } from 'react';
import { parseAppError } from '@/lib/errors';
import type { PluginTarget } from '@/lib/pluginRuntime';

type Query<T> = (target: PluginTarget) => Promise<T>;

/** 诊断和长任务都按本机修订取快照。用户操作可取代慢查询，慢查询不能覆盖操作结果。 */
export function usePluginReport<T>(
  target: PluginTarget,
  open: boolean,
  query: Query<T>,
  onConflict: (message: string) => void,
  poll?: (data: T) => boolean,
) {
  // 进度可能连续几次相同。每次读取完成都要重新计时，不依赖数组引用变化。
  const [snapshot, setSnapshot] = useState<{ data: T } | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const pending = useRef<{ writing: boolean } | null>(null);
  const load = useCallback(async (write?: Query<T>, silent = false) => {
    if (!open || pending.current?.writing || (!write && pending.current)) return;
    const ticket = { writing: !!write };
    pending.current = ticket;
    if (!silent) setBusy(true);
    try {
      const next = await (write ?? query)(target);
      if (pending.current !== ticket) return;
      setError('');
      setSnapshot({ data: next });
    } catch (err) {
      if (pending.current !== ticket) return;
      const { kind, message } = parseAppError(err);
      if (kind === 'PluginConflict') onConflict(message);
      else setError(message);
    } finally {
      if (pending.current === ticket) {
        pending.current = null;
        if (!silent) setBusy(false);
      }
    }
  }, [open, target, query, onConflict]);

  useEffect(() => {
    if (!open) return;
    const refresh = () => { if (!document.hidden) void load(); };
    refresh();
    document.addEventListener('visibilitychange', refresh);
    return () => {
      pending.current = null;
      document.removeEventListener('visibilitychange', refresh);
    };
  }, [open, load]);

  // 上一次请求完成后才计时。手机退后台不继续轮询，回到前台时立即刷新一次。
  useEffect(() => {
    if (!open || busy || error || !snapshot || !poll?.(snapshot.data)) return;
    const timer = setTimeout(() => {
      if (!document.hidden) void load(undefined, true);
    }, 1000);
    return () => clearTimeout(timer);
  }, [open, busy, error, snapshot, poll, load]);

  return { data: snapshot?.data ?? null, error, busy, load };
}
