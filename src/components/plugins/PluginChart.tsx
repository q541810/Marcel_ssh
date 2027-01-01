import { useState } from 'react';
import { ChevronDown } from 'lucide-react';
import { readField } from './pluginViewModel';

// 一个像素附近的稠密样本保留极值，读数列表仍提供所有原始点，避免每个数据点都挂载 DOM。
const WIDTH = 320;
const HEIGHT = 88;
const GROUPS = 80;
const text = new Intl.NumberFormat('zh-CN', { maximumSignificantDigits: 6 });
const cache = new WeakMap<readonly unknown[], Series | null>();

function valueAt(rows: readonly unknown[], i: number) {
  const row = rows[i];
  const value = typeof row === 'number' ? row : readField(row, 'value');
  return typeof value === 'number' && Number.isFinite(value) ? value : NaN;
}

function labelAt(rows: readonly unknown[], i: number) {
  const label = readField(rows[i], 'label');
  return typeof label === 'string' && label.trim() ? label : String(i + 1);
}

interface Series {
  min: number;
  max: number;
  points: { at: number; value: number }[];
}

function summarize(rows: readonly unknown[]): Series | null {
  if (!rows.length) return null;
  const data = cache.get(rows);
  if (data !== undefined) return data;
  const points: Series['points'] = [];
  let min = Infinity;
  let max = -Infinity;
  const stride = rows.length <= GROUPS * 2 ? 1 : Math.ceil(rows.length / GROUPS);
  const push = (at: number) => {
    if (points[points.length - 1]?.at !== at) points.push({ at, value: valueAt(rows, at) });
  };
  push(0);
  for (let start = 0; start < rows.length; start += stride) {
    let low = Infinity;
    let high = -Infinity;
    let first = start;
    let last = start;
    for (let i = start; i < Math.min(start + stride, rows.length); i++) {
      const value = valueAt(rows, i);
      if (!Number.isFinite(value)) {
        cache.set(rows, null);
        return null;
      }
      if (value < low) { low = value; first = i; }
      if (value > high) { high = value; last = i; }
    }
    min = Math.min(min, low);
    max = Math.max(max, high);
    push(Math.min(first, last));
    push(Math.max(first, last));
  }
  push(rows.length - 1);
  const result = { min, max, points };
  cache.set(rows, result);
  return result;
}

export function PluginChart({ label, rows, variant, compact, children }: {
  label: string;
  rows: readonly unknown[];
  variant: 'line' | 'bar';
  compact?: boolean;
  children?: React.ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const series = summarize(rows);
  if (!series) {
    return <span role="status" className="text-meta text-fg-secondary">{label} · 图表需要有限数值</span>;
  }
  const { min, max, points } = series;
  // 先按最大绝对值归一化，避免一正一负两个很大的有限值相减后溢出。
  const unit = Math.max(Math.abs(min), Math.abs(max)) || 1;
  const bar = variant === 'bar';
  const bottom = (bar ? Math.min(0, min) : min) / unit;
  const top = (bar ? Math.max(0, max) : max) / unit;
  const y = (value: number) => top === bottom ? HEIGHT / 2 : HEIGHT * (top - value / unit) / (top - bottom);
  const x = (i: number) => points.length === 1 ? WIDTH / 2 :
    bar ? (i + 0.5) * WIDTH / points.length : points[i].at * WIDTH / (rows.length - 1);
  const latest = points[points.length - 1].value;
  const labelLast = labelAt(rows, rows.length - 1);
  const summary = `${label}，${rows.length} 项，最小 ${min}，最大 ${max}，末项 ${latest}`;

  const graph = (
    <svg role="img" aria-label={summary} viewBox={`-5 -5 ${WIDTH + 10} ${HEIGHT + 10}`}
      className={`${compact ? 'h-6 w-20 shrink-0' : 'h-auto max-h-52 w-full'} text-indigo-400`}>
      <line x1={0} x2={WIDTH} y1={bar ? y(0) : HEIGHT} y2={bar ? y(0) : HEIGHT} stroke="currentColor" opacity={0.3} />
      {bar ? points.map(({ at, value }, i) => {
        const width = Math.min(WIDTH * 0.7 / points.length, 36);
        return (
          <rect key={at} x={x(i) - width / 2} y={Math.min(y(value), y(0))}
            width={width} height={Math.abs(y(0) - y(value))} rx={Math.min(3, width / 3)} fill="currentColor">
            <title>{labelAt(rows, at)} · {value}</title>
          </rect>
        );
      }) : (
        <>
          <polyline fill="none" stroke="currentColor" strokeWidth={compact ? 5 : 2.5} strokeLinejoin="round"
            points={points.map(({ value }, i) => `${x(i)},${y(value)}`).join(' ')} />
          <circle cx={x(points.length - 1)} cy={y(latest)} r={compact ? 5 : 4} fill="currentColor" />
        </>
      )}
    </svg>
  );
  if (compact) {
    return (
      <span className="inline-flex min-w-0 max-w-full items-center gap-1.5 text-meta text-fg">
        <bdi className="truncate">{label}</bdi>{graph}<span className="tabular-nums">{text.format(latest)}</span>
      </span>
    );
  }
  return (
    <div className="flex min-w-0 flex-col gap-1.5 rounded-xl bg-fill-soft p-3 text-body text-fg">
      <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-2">
        <span className="font-medium [overflow-wrap:anywhere]">{label}</span>
        <span className="max-w-full text-title font-semibold tabular-nums [overflow-wrap:anywhere]">{text.format(latest)}</span>
      </div>
      {graph}
      <div className="flex min-w-0 justify-between gap-2 text-meta text-fg-secondary">
        <bdi className="truncate">{labelAt(rows, 0)}</bdi>
        {points.length < rows.length && <span className="shrink-0">图形已抽样</span>}
        {rows.length > 1 && <bdi className="truncate">{labelLast}</bdi>}
      </div>
      <button type="button" aria-expanded={open} className="focus-ring pressable flex min-h-9 flex-wrap items-center justify-between gap-1 rounded-lg px-1 text-meta text-fg-secondary hover:bg-fill"
        onClick={(e) => { e.stopPropagation(); setOpen(!open); }}>
        <span className="tabular-nums">最小 {text.format(min)} · 最大 {text.format(max)}</span>
        <span className="inline-flex items-center gap-1">{open ? '收起' : '查看'} {rows.length} 项数据
          <ChevronDown className={open ? 'rotate-180' : ''} size={14} aria-hidden />
        </span>
      </button>
      {open && children}
    </div>
  );
}
