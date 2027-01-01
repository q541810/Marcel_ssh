import type { UiNode, UiWidget } from '@/lib/pluginUi';
import { SourceWidget } from './PluginDataWidget';
import { readField, readPointer } from './pluginViewModel';

export type SourceNode = Extract<UiNode, { kind: 'source' }> | UiWidget;
export type SourceText = string | (() => string);

function validRows(item: UiWidget, rows: unknown[]): boolean {
  if (item.data || item.channel || 'field' in item || 'selectKey' in item) return false;
  if (item.kind === 'chart') {
    return rows.every((point) => Number.isFinite(typeof point === 'number' ? point : readField(point, 'value')));
  }
  if (item.kind === 'table') {
    return rows.every((row) => typeof row === 'object' && row !== null && !Array.isArray(row));
  }
  const pending = [rows];
  while (pending.length) {
    for (const row of pending.pop()!) {
      if (typeof row === 'string') continue;
      if (typeof readField(row, 'label') !== 'string') return false;
      const children = readField(row, 'children');
      if (item.kind === 'tree' && children !== undefined) {
        if (!Array.isArray(children)) return false;
        pending.push(children);
      }
    }
  }
  return true;
}

/** 原始消息/工具结果只在这里变成 React 文本或只读控件，不进入模板、子位置或执行环境。
 * 缺字段、JSON 不完整或重复展开过大时让这一项回退到宿主正文。 */
export function sourceRenderer(node: UiNode, sourceText?: SourceText) {
  const fields: SourceNode[] = [];
  function collect(n: UiNode) {
    if (n.kind === 'row' || n.kind === 'stack') n.children.forEach(collect);
    if (n.kind === 'source' || ('from' in n && n.from === 'source')) fields.push(n);
  }
  collect(node);
  if (fields.length === 0) return undefined;
  if (sourceText === undefined) return null;
  const values = new Map<SourceNode, string | unknown[]>();
  try {
    const text = typeof sourceText === 'string' ? sourceText : sourceText();
    const parsed: unknown = fields.some((f) => f.kind !== 'source' || f.path) ? JSON.parse(text) : undefined;
    let remaining = 4 * 1024 * 1024;
    for (const field of fields) {
      const value = field.kind === 'source' && !field.path ? text : readPointer(parsed, field.path);
      if (value === undefined) return null;
      const formatted = typeof value === 'string' ? value : JSON.stringify(value);
      remaining -= formatted.length;
      if (remaining < 0) return null;
      if (field.kind === 'source') values.set(field, formatted);
      else if (Array.isArray(value) && validRows(field, value)) values.set(field, value);
      else return null;
    }
  } catch {
    return null;
  }
  return function renderSource(item: SourceNode, label?: string) {
    const value = values.get(item);
    if (Array.isArray(value) && item.kind !== 'source') {
      return <SourceWidget item={item} rows={value} label={label || item.label} />;
    }
    if (item.kind !== 'source' || typeof value !== 'string') return null;
    if (item.format === 'badge') {
      return <span className="inline-block max-w-full break-words rounded-md bg-fill px-2 py-0.5 text-meta text-fg">{value}</span>;
    }
    if (item.format === 'code') {
      return <pre className="max-w-full overflow-auto whitespace-pre-wrap break-words rounded-lg bg-fill-soft p-2 font-mono text-body">{value}</pre>;
    }
    return <span className="whitespace-pre-wrap [overflow-wrap:anywhere]">{value}</span>;
  };
}
