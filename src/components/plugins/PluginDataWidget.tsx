import { lazy, Suspense, useContext, useMemo, useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import type { UiWidget } from '@/lib/pluginUi';
import { PluginChart } from './PluginChart';
import { readField, readPointer } from './pluginViewModel';
import { useWidgetResult, type WidgetChannels } from './pluginWidgetChannels';
import { PluginUiRuntime } from './pluginUiRuntime';

const MobileSheet = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'desktop'
  ? null : lazy(() => import('@/mobile/ui/MobileSheet'));

type Props = {
  item: UiWidget;
  label: string;
  pluginName?: string;
  busy: boolean;
  compact?: boolean;
  result: unknown;
  channels: WidgetChannels;
  update: (id: string, value: string) => void;
};

function cell(value: unknown) {
  if (typeof value === 'string' || typeof value === 'boolean' ||
    (typeof value === 'number' && Number.isFinite(value))) return String(value);
}

function Fill({ value, onChange, busy }: {
  value?: string; onChange: (value: string) => void; busy: boolean;
}) {
  if (value === undefined) return null;
  return (
    <Button type="button" className="shrink-0" size="lg" variant="secondary" disabled={busy}
      aria-label={`填入 ${value}`} onClick={(event) => { event.stopPropagation(); onChange(value); }}>
      填入
    </Button>
  );
}

interface Datum { row: unknown; index: number; depth: number; children?: readonly unknown[] }

// 结果比清单大，不能按全部行数构建 DOM。树只遍历已展开的层级，深层通过显式栈处理。
function page(rows: readonly unknown[], tree: boolean, expanded: Set<unknown>, offset: number, size: number) {
  const visible: Datum[] = [];
  if (!tree || expanded.size === 0) {
    for (let i = offset; i < Math.min(rows.length, offset + size); i++) {
      const children = tree && readField(rows[i], 'children');
      visible.push({ row: rows[i], index: i, depth: 0, children: Array.isArray(children) ? children : undefined });
    }
    return { visible, total: rows.length };
  }
  let total = 0;
  const pending = [{ rows, next: 0 }];
  while (pending.length) {
    const level = pending[pending.length - 1];
    if (level.next >= level.rows.length) {
      pending.pop();
      continue;
    }
    const row = level.rows[level.next++];
    const nested = readField(row, 'children');
    const children = Array.isArray(nested) ? nested : undefined;
    if (total >= offset && visible.length < size) {
      visible.push({ row, index: total, depth: pending.length - 1, children });
    }
    total++;
    if (children?.length && expanded.has(row)) pending.push({ rows: children, next: 0 });
  }
  return { visible, total };
}

function Collection({ item, rows, label, busy, update }: Pick<Props, 'item' | 'label' | 'busy' | 'update'> & {
  rows: readonly unknown[];
}) {
  const [state, setState] = useState(() => ({ rows, offset: 0, expanded: new Set<unknown>() }));
  const { offset, expanded } = state;
  const columns = item.kind === 'table' ? item.columns : undefined;
  const size = columns ? Math.max(1, Math.min(24, Math.floor(320 / columns.length))) : 24;
  const { visible, total } = useMemo(() =>
    page(rows, item.kind === 'tree', expanded, offset, size), [item.kind, rows, expanded, offset, size]);

  // 新数据不会沿用上一份数据的页码或展开项。
  if (state.rows !== rows) {
    setState({ rows, offset: 0, expanded: new Set() });
    return null;
  }
  function fill(value: string) {
    if (item.kind !== 'chart' && item.field && !item.channel && !item.from && !busy) update(item.field, value);
  }

  function entry({ row, index, depth, children }: Datum) {
    const sample = item.kind === 'chart';
    const name = typeof row === 'string' ? row : cell(readField(row, 'label')) || (sample ? String(index + 1) : '');
    const detail = !sample && cell(readField(row, 'detail'));
    const value = typeof row === 'string' || typeof row === 'number' ? cell(row) : cell(readField(row, 'value'));
    const open = expanded.has(row);
    const Arrow = open ? ChevronDown : ChevronRight;
    const text = <bdi className="min-w-0 [overflow-wrap:anywhere]">{name || '无法显示这项数据'}</bdi>;
    return (
      <li key={index} className="flex min-w-0 items-center gap-2 py-1.5" style={{ paddingInlineStart: `${Math.min(depth, 6)}rem` }}>
        <div className="min-w-0 flex-1">
          {children?.length ? (
            <button type="button" aria-expanded={open}
              className="focus-ring pressable flex min-h-9 w-full items-center gap-1.5 rounded-lg px-1 text-left hover:bg-fill"
              onClick={(event) => {
                event.stopPropagation();
                const next = new Set(expanded);
                if (open) next.delete(row); else next.add(row);
                setState({ ...state, expanded: next });
              }}>
              <Arrow className="shrink-0 text-fg-secondary" size={15} aria-hidden />{text}
              <span className="text-meta text-fg-tertiary">{children.length}</span>
            </button>
          ) : text}
          {detail && <bdi className="block text-meta text-fg-secondary [overflow-wrap:anywhere]">{detail}</bdi>}
        </div>
        {value !== undefined && value !== name &&
          <bdi className="max-w-[43%] text-right tabular-nums [overflow-wrap:anywhere]">{value}</bdi>}
        {item.kind !== 'chart' && item.field && !item.channel && !item.from && name && (
          <Fill value={value ?? name} onChange={fill} busy={busy} />
        )}
      </li>
    );
  }

  const select = item.kind === 'table' && !item.channel && !item.from && item.field ? item.selectKey : undefined;
  const cellClass = 'max-w-64 min-w-20 px-2 py-2 text-left align-top [overflow-wrap:anywhere]';
  return (
    <>
      <div className="max-h-80 min-w-0 overflow-auto overscroll-contain text-body text-fg">
        {columns ? (
          <table aria-label={label} className="w-full border-collapse">
            <thead className="sticky top-0 bg-surface text-meta text-fg-secondary">
              <tr>
                {columns.map(({ key, label }) => (
                  <th key={key} scope="col" className={cellClass}><bdi>{label}</bdi></th>
                ))}
                {select && <th scope="col" className={cellClass}>操作</th>}
              </tr>
            </thead>
            <tbody className="divide-y divide-edge-subtle">
              {visible.map(({ row, index }) => (
                <tr key={index}>
                  {columns.map(({ key }) => (
                    <td key={key} className={cellClass}><bdi>{cell(readField(row, key)) ?? '—'}</bdi></td>
                  ))}
                  {select && <td className="text-right">
                    <Fill value={cell(readField(row, select))} onChange={fill} busy={busy} />
                  </td>}
                </tr>
              ))}
            </tbody>
          </table>
        ) : (
          <ul aria-label={label} className="divide-y divide-edge-subtle">{visible.map(entry)}</ul>
        )}
      </div>
      {total > size && (
        <div className="mt-1 flex flex-wrap items-center justify-between gap-1 text-meta text-fg-secondary">
          <Button type="button" size="lg" variant="ghost" disabled={!offset}
            onClick={(e) => { e.stopPropagation(); setState({ ...state, offset: offset - size }); }}>上一页</Button>
          <span role="status" className="tabular-nums">{offset + 1}–{offset + visible.length} / {total}</span>
          <Button type="button" size="lg" variant="ghost" disabled={offset + size >= total}
            onClick={(e) => { e.stopPropagation(); setState({ ...state, offset: offset + size }); }}>下一页</Button>
        </div>
      )}
    </>
  );
}

/** 单行位置先给摘要，打开后在同一表单上选择值。复用各端弹层，返回时保留输入。 */
function Compact({ item, rows, label, busy, update, pluginName }: Omit<Props, 'channels' | 'compact' | 'result'> & {
  rows: readonly unknown[];
}) {
  const { mobile } = useContext(PluginUiRuntime);
  const [opened, setOpened] = useState(false);
  const [mounted, setMounted] = useState(false);
  const Shell = mobile && MobileSheet ? MobileSheet : Modal;
  const graph = item.kind === 'chart';
  const details = (
    <Collection item={item} rows={rows} label={label} busy={busy}
      update={(id, value) => { update(id, value); setOpened(false); }} />
  );
  return (
    <>
      <button type="button" className="hit-area focus-ring pressable inline-flex min-h-7 min-w-0 max-w-full items-center gap-1 rounded-lg px-1.5 text-meta text-fg hover:bg-fill"
        aria-label={'查看' + label} aria-haspopup="dialog" aria-expanded={opened} disabled={busy}
        onClick={(event) => { event.stopPropagation(); setMounted(true); setOpened(true); }}>
        {graph ? <PluginChart label={label} rows={rows} compact variant={item.variant} />
          : <span className="truncate">{label} · {rows.length} 项</span>}
        <ChevronRight className="shrink-0 text-fg-tertiary" size={13} aria-hidden />
      </button>
      {mounted && (
        <Suspense fallback={null}>
          <Shell open={opened} onClose={() => setOpened(false)} title={pluginName || label}>
            <div className={mobile ? 'px-4 pb-4' : ''}>
              {graph ? <PluginChart label={label} rows={rows} variant={item.variant}>{details}</PluginChart>
                : <><div className="mb-2 font-medium [overflow-wrap:anywhere]">{label}</div>{details}</>}
            </div>
          </Shell>
        </Suspense>
      )}
    </>
  );
}

export function PluginDataWidget({ item, result, channels, compact, label, busy, update, pluginName }: Props) {
  const shared = useWidgetResult(channels, item.channel);
  const source = item.channel ? shared : result;
  const rows = item.data ?? readPointer(source, item.path);
  if (!Array.isArray(rows) || rows.length === 0) {
    const status = Array.isArray(rows) ? '暂无数据' : source == null || source === '' ? '等待数据' : '未找到数据列表';
    return <span role="status" className="truncate text-meta text-fg-secondary">{label} · {status}</span>;
  }
  if (compact) {
    return <Compact item={item} rows={rows} label={label} busy={busy} update={update} pluginName={pluginName} />;
  }
  return <WidgetBody item={item} rows={rows} label={label} busy={busy} update={update} />;
}

/** 状态只读。JSON Pointer 在上层解析，不接收表单回填、操作回执或发布频道。 */
export function StoreWidget({ item, value, label, busy, compact, pluginName }:
  Pick<Props, 'item' | 'label' | 'busy' | 'compact' | 'pluginName'> & { value: unknown }) {
  if (!Array.isArray(value)) {
    return <span role="status" className="truncate text-meta text-fg-secondary">{label} · 未找到数据列表</span>;
  }
  if (compact && value.length) {
    return <Compact item={item} rows={value} label={label} busy={busy} update={() => {}} pluginName={pluginName} />;
  }
  return <SourceWidget item={item} rows={value} label={label} />;
}

/** 宿主原位展示直接进入只读视图，没有表单或发布通道。 */
export function SourceWidget({ item, rows, label }: Pick<Props, 'item' | 'label'> & { rows: unknown[] }) {
  if (!rows.length) {
    return <span role="status" className="text-meta text-fg-secondary">{label} · 暂无数据</span>;
  }
  return <WidgetBody item={item} rows={rows} label={label} busy={false} update={() => {}} />;
}

function WidgetBody({ item, rows, label, busy, update }: Pick<Props, 'item' | 'label' | 'busy' | 'update'> & {
  rows: readonly unknown[];
}) {
  const collection = <Collection item={item} rows={rows} label={label} busy={busy} update={update} />;
  if (item.kind === 'chart') {
    return <PluginChart label={label} rows={rows} variant={item.variant}>{collection}</PluginChart>;
  }
  return (
    <section aria-label={label} className="flex min-w-0 max-w-full flex-col gap-1 rounded-xl bg-fill-soft p-3">
      <div className="flex items-baseline justify-between gap-2 text-body text-fg">
        <bdi className="font-medium [overflow-wrap:anywhere]">{label}</bdi>
        <span className="shrink-0 text-meta tabular-nums text-fg-secondary">{rows.length} 项</span>
      </div>
      {collection}
    </section>
  );
}
