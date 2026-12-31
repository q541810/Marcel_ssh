import { useEffect, useMemo, useRef, useState } from 'react';
import { Check, Square } from 'lucide-react';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import MobileSheet from '@/mobile/ui/MobileSheet';
import { getErrorMessage } from '@/lib/errors';
import {
  buildScopeDirectory, INJECT_LABELS, KIND_LABELS, queryMatches, scopeId, scopeLabel, scopeOf,
  sortForList, type MemoryItem,
} from '@/lib/memory';
import { memoryPluginCopy } from '@/lib/memoryApi';
import { useConnectionStore } from '@/stores/connectionStore';
import { useMemoryStore } from '@/stores/memoryStore';
import { usePluginMemoryTask, type ManagedPlugin } from './usePluginMemory';

interface Props {
  plugin: ManagedPlugin;
  mobile: boolean;
  disabled: boolean;
}

/** 选择时保留原始条目，避免同步期间按旧 id 把用户没有核对过的内容送给插件。 */
function sameRecord(a: MemoryItem, b: MemoryItem | undefined) {
  return b && a.version === b.version && a.scope === b.scope && a.scopeKey === b.scopeKey &&
    a.title === b.title && a.content === b.content && a.kind === b.kind &&
    a.pinned === b.pinned && a.inject === b.inject;
}

export default function MemoryCopyDialog({ plugin, mobile, disabled }: Props) {
  const [open, setOpen] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [ready, setReady] = useState(false);
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState(new Map<string, MemoryItem>());
  const [message, setMessage] = useState<{ text: string; error?: boolean }>();
  const [report, setReport] = useState<string>();
  const { busy, cancel, run } = usePluginMemoryTask();
  const overview = useMemoryStore((s) => open ? s.overview : null);
  const error = useMemoryStore((s) => open ? s.overviewError : null);
  const connections = useConnectionStore((s) => s.connections);
  const [refresh, setRefresh] = useState(0);
  const generation = useRef(0);
  useEffect(() => {
    if (!open) return;
    let active = true;
    setReady(false);
    void useMemoryStore.getState().loadOverview().then(() => { if (active) setReady(true); });
    return () => { active = false; };
  }, [open, refresh]);

  const snapshot = useMemo(() => {
    const rows = new Map<string, MemoryItem>();
    if (!overview) return rows;
    // 插件能接收的范围只有全局、现有连接及分组。旧条目可在内置库另选归属后再复制。
    const dir = buildScopeDirectory(overview.summaries, connections);
    const scopes = new Set([dir.global, ...dir.groups, ...dir.hosts].map(({ ref }) => scopeId(ref)));
    for (const item of overview.items) if (scopes.has(scopeId(scopeOf(item)))) rows.set(item.id, item);
    return rows;
  }, [overview, connections]);
  const excluded = (overview?.items.length ?? 0) - snapshot.size;
  const records = useMemo(() => [...selected.values()], [selected]);
  const outdated = open && records.some((item) => !sameRecord(item, snapshot.get(item.id)));
  const matches = useMemo(() => {
    const term = query.trim().toLocaleLowerCase();
    return sortForList([...snapshot.values()].filter((item) =>
      queryMatches(item, query) || scopeLabel(scopeOf(item), connections).toLocaleLowerCase().includes(term)));
  }, [query, snapshot, connections]);
  const visible = confirming ? records : matches;
  const checkedAll = visible.length > 0 && visible.every((item) => selected.has(item.id));
  const toggle = (items: MemoryItem[], value: boolean) => {
    setMessage(undefined);
    setSelected((selection) => {
      const next = new Map(selection);
      for (const item of items) {
        if (value) next.set(item.id, item);
        else next.delete(item.id);
      }
      return next;
    });
  };

  const close = () => {
    ++generation.current;
    if (busy) {
      cancel();
      setReport('已请求停止复制。已完成的写入会保留，请刷新插件记忆核对。');
    }
    setSelected(new Map());
    setOpen(false);
  };
  const begin = () => {
    setSelected(new Map());
    setReady(false);
    setConfirming(false);
    setQuery('');
    setMessage(undefined);
    setReport(undefined);
    setOpen(true);
  };
  const copy = async () => {
    if (busy || !records.length || !ready || error || outdated || disabled) return;
    if (!confirming) {
      setConfirming(true);
      return;
    }
    const key = ++generation.current;
    setMessage(undefined);
    try {
      const result = await run((requestId) => memoryPluginCopy({ ...plugin.target, requestId }, records));
      if (!result || generation.current !== key) return;
      const summary = [
        `已复制 ${result.copied} 条`,
        result.skipped && `跳过 ${result.skipped} 条相同记忆`,
        result.failed && `${result.failed} 条失败`,
      ].filter(Boolean).join('，') + '。';
      if (result.failed) {
        setMessage({ text: summary + (result.error ?? '请核对内容后重试。'), error: true });
        return;
      }
      setReport(summary);
      setSelected(new Map());
      setOpen(false);
    } catch (err) {
      if (generation.current === key) setMessage({ text: getErrorMessage(err), error: true });
    }
  };

  const title = confirming ? '确认复制到插件' : '选择内置记忆';
  const actions = (
    <div className={`flex flex-col gap-2 ${mobile ? '' : 'px-4 pb-4 pt-2'}`}>
      {outdated && <p role="alert" className="text-meta text-amber-500">部分已选记录有变化。请返回重新勾选。</p>}
      {message && <p role={message.error ? 'alert' : 'status'} className="text-meta text-red-500 wrap-anywhere">{message.text}</p>}
      <div className="flex flex-wrap items-center justify-end gap-3">
        <Button type="button" variant="secondary" className="hit-area" onClick={() => {
          if (confirming && !busy) {
            setConfirming(false);
            setMessage(undefined);
            if (outdated) setSelected(new Map());
          } else if (outdated && !busy) setSelected(new Map());
          else close();
        }}>{busy ? '停止复制' : confirming ? '返回选择' : outdated ? '清空选择' : '取消'}</Button>
        <Button type="button" className="hit-area" loading={busy}
          disabled={disabled || !ready || !selected.size || !!error || outdated}
          onClick={() => void copy()}>
          {busy ? '复制中…' : (confirming ? '确认复制 ' : '核对 ') + selected.size + ' 条'}
        </Button>
      </div>
    </div>
  );
  const body = (
    <div className="flex min-w-0 flex-col gap-3 px-4 pt-2">
      <p className="text-body leading-relaxed text-fg-secondary wrap-anywhere">
        复制到「<bdi className="font-medium text-fg">{plugin.name}</bdi>」
        {confirming && <>（<bdi>{plugin.id}</bdi>）</>}，保留内置原件。
        {confirming && '所选标题和正文将交给插件，连同归属、种类和带入方式。若它有联网权限，内容可能被发送到获准的服务。'}
      </p>
      {!ready ? <p role="status" className="text-body text-fg-secondary">读取内置记忆…</p> : error ? (
        <div className="space-y-2">
          <p role="alert" className="text-meta text-red-500 wrap-anywhere">{error}</p>
          <Button type="button" variant="secondary" onClick={() => setRefresh((n) => n + 1)}>重新读取</Button>
        </div>
      ) : (
        <>
          {!confirming && excluded > 0 && (
            <p className="text-meta leading-relaxed text-fg-tertiary">
              有 {excluded} 条记忆的连接或分组已不存在。可在内置记忆管理里更改归属后再复制。
            </p>
          )}
          {!confirming && (
            <div className="flex items-center gap-2">
              <input className="field h-9 min-w-0 flex-1 rounded-lg px-3 text-body" value={query}
                onChange={(e) => setQuery(e.target.value)} placeholder="搜索记忆、分组或机器" />
              <Button type="button" variant="ghost" size="sm" className="hit-area" disabled={!visible.length}
                onClick={() => toggle(visible, !checkedAll)}>{checkedAll ? '取消全选' : '全选结果'}</Button>
            </div>
          )}
          {visible.length > 0 ? (
            <ul className="divide-y divide-edge-subtle">
              {visible.map((item) => {
                const checked = selected.has(item.id);
                const detail = (
                  <div className="min-w-0 flex-1 space-y-1 wrap-anywhere">
                    <p className="text-meta text-fg-tertiary">
                      {scopeLabel(scopeOf(item), connections)}
                      {confirming && <> · {KIND_LABELS[item.kind]}{item.pinned && ' · 置顶'} · {INJECT_LABELS[item.inject]}</>}
                    </p>
                    <p className="text-body font-medium text-fg">{item.title}</p>
                    <p className={`whitespace-pre-wrap text-body text-fg-secondary ${confirming ? '' : 'line-clamp-2'}`}>{item.content}</p>
                  </div>
                );
                return (
                  <li key={item.id}>
                    {confirming ? <div className="py-2">{detail}</div> : (
                      <button type="button" role="checkbox" aria-checked={checked}
                        onClick={() => toggle([item], !checked)}
                        className="flex w-full items-start gap-2 rounded-lg px-1 py-3 text-left hover:bg-state-soft focus-ring">
                        {checked ? <Check className="h-5 w-5 shrink-0 text-indigo-400" aria-hidden /> :
                          <Square className="h-5 w-5 shrink-0 text-fg-tertiary" aria-hidden />}
                        {detail}
                      </button>
                    )}
                  </li>
                );
              })}
            </ul>
          ) : <p className="py-4 text-center text-body text-fg-tertiary">{query.trim() ? '没有匹配的记忆' : '没有可复制的内置记忆'}</p>}
        </>
      )}
    </div>
  );

  return (
    <>
      <Button type="button" variant="secondary" className="hit-area" size="sm" disabled={disabled} onClick={begin}>
        从内置库复制
      </Button>
      {report && <p role="status" className="text-meta text-fg-secondary">{report}</p>}
      {mobile ? (
        <MobileSheet title={title} open={open} onClose={close} footer={actions}>{body}</MobileSheet>
      ) : (
        <Modal title={title} open={open} onClose={close} size="lg">
          <div className="max-h-[56dvh] overflow-y-auto overscroll-contain">{body}</div>
          {actions}
        </Modal>
      )}
    </>
  );
}
