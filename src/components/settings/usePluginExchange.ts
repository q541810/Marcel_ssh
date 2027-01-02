import { useEffect, useMemo, useRef, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import { publishPluginList, type InstalledPlugin } from '@/lib/localPlugins';
import {
  applyPluginDependencies, inspectPluginDependencies, type DependencyPlan,
} from '@/lib/pluginDependencies';
import {
  isNativeConsumer, listPluginExchange, NATIVE_EXCHANGE_ID, selectPluginExchange,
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

/** 内置实现是能力依赖的终点，修订以宿主给出的候选快照为准，不需要安装记录。 */
function matchesProvider(row: ExchangeBinding, target: ExchangeCandidate, installed: Map<string, InstalledPlugin>) {
  return target.pluginId === NATIVE_EXCHANGE_ID
    ? row.kind === 'capability' && !isNativeConsumer(row)
    : installed.get(target.pluginId)?.revision === target.revision;
}

/** 预览和列表分两次读取。若期间换了插件或绑定，不可拿旧授权说明介绍新接收方。 */
function matchesList(
  plan: DependencyPlan, rows: ExchangeBinding[], installed: Map<string, InstalledPlugin>,
) {
  const current = new Map(rows.map((row) => [exchangeKey(row), row]));
  return plan.steps.every(({ binding, target, status }) => {
    const row = current.get(exchangeKey(binding));
    if (!row || row.selection !== binding.selection || row.pluginId !== binding.pluginId ||
        row.dispatch !== binding.dispatch ||
        row.consumerRevision !== binding.consumerRevision || row.required !== binding.required ||
        installed.get(row.consumerId)?.revision !== binding.consumerRevision) return false;
    if (status !== 'connect' && status !== 'ready') return true;
    // 用户曾断开的连接也有选择令牌，不能把它显示成可自动补齐的空项。
    if (status === 'connect' && (!row.required || row.selection || row.pluginId)) return false;
    if (status === 'ready' && row.pluginId !== target?.pluginId) return false;
    return !!target && !target.problem && row.granted &&
      matchesProvider(row, target, installed) &&
      row.candidates.some((candidate) => !candidate.problem && candidate.pluginId === target.pluginId &&
        candidate.revision === target.revision && candidate.version === target.version);
  });
}

/** 双端一次取回全部选择。安装、停用、换包后重新读取，不能把旧草稿套在新授权上。 */
export function usePluginExchange(
  plugins: InstalledPlugin[],
  active: boolean,
  onConflict: (message: string) => void,
  withSummary: (item: InstalledPlugin) => InstalledPlugin,
) {
  const installed = useMemo(() => new Map(plugins.map((item) => [item.manifest.id, item])), [plugins]);
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [plan, setPlan] = useState<DependencyPlan | null>(null);
  const inputs = useRef(new Map<string, HTMLDivElement>());
  const [last, setLast] = useState('');
  const [error, setError] = useState('');
  const save = usePluginRequest(onConflict, active);

  useEffect(() => {
    setSnapshot(null);
    setLast('');
    setDraft(null);
    setPlan(null);
    setError('');
    // 最后一个提供方被卸载后，宿主仍可能保留需要用户清除的选择。
    if (!active) return;
    const token = new AbortController();
    void listPluginExchange().then((rows) => {
      if (!token.signal.aborted) setSnapshot({ plugins, rows, signal: token.signal });
    }).catch((err) => {
      if (!token.signal.aborted) setError(getErrorMessage(err));
    });
    return () => token.abort();
  }, [active, plugins]);

  // 两个窗口可以共用同一份库。列表和绑定来自不同读事务，授权说明只能显示对应修订。
  const rows = active && snapshot?.plugins === plugins ? snapshot.rows : null;
  const stale = useMemo(() => rows?.some((row) =>
    (!isNativeConsumer(row) && installed.get(row.consumerId)?.revision !== row.consumerRevision) ||
      row.candidates.some((item) => !item.problem && !matchesProvider(row, item, installed))),
  [installed, rows]);
  const incomplete = useMemo(() => new Set(rows?.filter((row) => row.kind !== 'component' && row.required && !row.revision)
    .map((row) => row.consumerId)), [rows]);

  function edit(row: ExchangeBinding, target?: ExchangeCandidate | null) {
    if (save.busy || stale || !row.granted || !rows?.includes(row) || target?.problem) return;
    if (target && (!row.candidates.includes(target) || (isNativeConsumer(row) && !row.description?.trim()))) return;
    setLast('');
    setPlan(null);
    setDraft(target === undefined ? null : { row, target });
  }

  function check(plugin: InstalledPlugin) {
    if (save.busy || stale || draft || !rows || !snapshot || snapshot.signal.aborted ||
        installed.get(plugin.manifest.id)?.revision !== plugin.revision) return;
    setLast(plugin.manifest.id);
    setPlan(null);
    void save.run(() => inspectPluginDependencies(plugin), (next) => {
      if (snapshot.signal.aborted) return;
      if (matchesList(next, rows, installed)) setPlan(next);
      else onConflict('检查期间插件或选择已变化，请核对列表后重新检查。');
    }, { cancellable: false });
  }

  function dismiss() {
    if (save.busy) return;
    setLast('');
    setPlan(null);
    save.clear();
  }

  function registerChoice(binding: ExchangeBinding, node: HTMLDivElement | null) {
    if (node) inputs.current.set(exchangeKey(binding), node);
    else inputs.current.delete(exchangeKey(binding));
  }

  function focusChoice(binding: ExchangeBinding) {
    const node = inputs.current.get(exchangeKey(binding));
    node?.focus({ preventScroll: true });
    node?.scrollIntoView({ block: 'center' });
  }

  function submit(key: string, commit: () => Promise<ExchangeBinding[]>, success: string) {
    if (save.busy || stale || !snapshot || snapshot.signal.aborted || !rows) return;
    setLast(key);
    void save.run(
      async () => {
        const next = await commit();
        // 共享当前清单，避免重复探测密钥。提交后已离开的页面只发通知，不能广播旧清单。
        publishPluginList(snapshot.signal.aborted ? undefined : plugins.map(withSummary));
        return next;
      },
      (next) => {
        if (snapshot.signal.aborted) return;
        setSnapshot({ ...snapshot, rows: next });
        setDraft(null);
        setPlan(null);
      },
      { cancellable: false, success },
    );
  }

  function confirm() {
    if (!draft || !rows?.includes(draft.row)) return;
    const { row, target } = draft;
    submit(exchangeKey(row), () => selectPluginExchange(row, target),
      target ? '已保存本机选择。' : isNativeConsumer(row) ? '已恢复 Marcel 内置服务。' : '已断开连接。');
  }

  const additions = plan?.steps.filter((step) => step.status === 'connect').length ?? 0;
  function apply(plugin: InstalledPlugin) {
    if (!plan?.ready || !additions || last !== plugin.manifest.id ||
        installed.get(last)?.revision !== plugin.revision) return;
    submit(last, () => applyPluginDependencies(plugin, plan.fingerprint),
      `已在本机连接 ${additions} 项依赖。`);
  }

  return {
    installed, rows, incomplete, draft, edit, confirm, last, busy: save.busy, feedback: save.feedback,
    plan, additions, check, apply, dismiss, registerChoice, focusChoice,
    error: stale ? '插件已更改，请刷新列表后重新选择。' : error,
  };
}
