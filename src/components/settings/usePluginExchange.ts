import { useEffect, useMemo, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import { publishPluginList, type InstalledPlugin } from '@/lib/localPlugins';
import {
  listPluginExchange, needsExchange, selectPluginExchange,
  type ExchangeBinding, type ExchangeCandidate,
} from '@/lib/pluginExchange';
import { usePluginRequest } from './usePluginRequest';

export function exchangeKey(row: ExchangeBinding) {
  return row.consumerId + ':' + row.kind + ':' + row.id;
}

interface Snapshot {
  plugins: InstalledPlugin[];
  rows: ExchangeBinding[];
  signal: AbortSignal;
}

interface Draft {
  row: ExchangeBinding;
  target: ExchangeCandidate | null;
}

/** 双端一次取回全部选择。安装、停用、换包后重新读取，不能把旧草稿套在新授权上。 */
export function usePluginExchange(
  plugins: InstalledPlugin[],
  active: boolean,
  onConflict: (message: string) => void,
  withSummary: (item: InstalledPlugin) => InstalledPlugin,
) {
  const enabled = active && plugins.some((item) => item.enabled && !item.problem &&
    !item.needsRegrant && item.services && needsExchange(item.manifest.services));
  const installed = useMemo(() => new Map(plugins.map((item) => [item.manifest.id, item])), [plugins]);
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [last, setLast] = useState('');
  const [error, setError] = useState('');
  const save = usePluginRequest(onConflict, enabled);

  useEffect(() => {
    setSnapshot(null);
    setLast('');
    setDraft(null);
    setError('');
    if (!enabled) return;
    const token = new AbortController();
    void listPluginExchange().then((rows) => {
      if (!token.signal.aborted) setSnapshot({ plugins, rows, signal: token.signal });
    }).catch((err) => {
      if (!token.signal.aborted) setError(getErrorMessage(err));
    });
    return () => token.abort();
  }, [enabled, plugins]);

  // 两个窗口可以共用同一份库。列表和绑定来自不同读事务，授权说明只能显示对应修订。
  const rows = enabled && snapshot?.plugins === plugins ? snapshot.rows : null;
  const stale = useMemo(() => rows?.some((row) =>
    installed.get(row.consumerId)?.revision !== row.consumerRevision ||
      row.candidates.some((item) => !item.problem && installed.get(item.pluginId)?.revision !== item.revision)),
  [installed, rows]);
  const incomplete = useMemo(() => new Set(rows?.filter((row) => row.required && !row.revision)
    .map((row) => row.consumerId)), [rows]);

  function edit(row: ExchangeBinding, target?: ExchangeCandidate | null) {
    if (save.busy || stale || !row.granted || !rows?.includes(row) || target?.problem) return;
    setLast('');
    setDraft(target === undefined ? null : { row, target });
  }

  function confirm() {
    if (save.busy || stale || !snapshot || snapshot.signal.aborted || !draft || !rows?.includes(draft.row)) return;
    const { row, target } = draft;
    setLast(exchangeKey(row));
    void save.run(
      async () => {
        const next = await selectPluginExchange(row, target);
        // 共享当前清单，避免重复探测密钥。提交后已离开的页面只发通知，不能广播旧清单。
        publishPluginList(snapshot.signal.aborted ? undefined : plugins.map(withSummary));
        return next;
      },
      (next) => {
        if (snapshot.signal.aborted) return;
        setSnapshot({ ...snapshot, rows: next });
        setDraft(null);
      },
      { cancellable: false, success: target ? '已保存本机选择。' : '已断开连接。' },
    );
  }

  return {
    installed, rows, incomplete, draft, edit, confirm, last, busy: save.busy, feedback: save.feedback,
    error: stale ? '插件已更改，请刷新列表后重新选择。' : error,
  };
}
