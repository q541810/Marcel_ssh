import type { UiNode } from '@/lib/pluginUi';

type SourceNode = Extract<UiNode, { kind: 'source' }>;
export type SourceText = string | (() => string);

function pointer(root: unknown, path: string): unknown {
  if (!path.startsWith('/')) return undefined;
  let value: unknown = root;
  for (const part of path.slice(1).split('/')) {
    if (value == null || typeof value !== 'object') return undefined;
    const key = part.replace(/~1/g, '/').replace(/~0/g, '~');
    if (Array.isArray(value) && !/^(?:0|[1-9]\d*)$/.test(key)) return undefined;
    value = Object.getOwnPropertyDescriptor(value, key)?.value;
  }
  return value;
}

/** 原始消息/工具结果只在这里变成 React 文本，不进入模板、子位置或执行环境。
 * 缺字段、JSON 不完整或重复展开过大时让这一项回退到宿主正文。 */
export function sourceRenderer(node: UiNode, sourceText?: SourceText) {
  const fields: SourceNode[] = [];
  function collect(n: UiNode) {
    if (n.kind === 'row' || n.kind === 'stack') n.children.forEach(collect);
    if (n.kind === 'source') fields.push(n);
  }
  collect(node);
  if (fields.length === 0) return undefined;
  if (sourceText === undefined) return null;
  const values = new Map<SourceNode, string>();
  try {
    const text = typeof sourceText === 'string' ? sourceText : sourceText();
    const parsed: unknown = fields.some((f) => f.path) ? JSON.parse(text) : undefined;
    let remaining = 4 * 1024 * 1024;
    for (const field of fields) {
      const value = field.path ? pointer(parsed, field.path) : text;
      if (value === undefined) return null;
      const formatted = typeof value === 'string' ? value : JSON.stringify(value);
      remaining -= formatted.length;
      if (remaining < 0) return null;
      values.set(field, formatted);
    }
  } catch {
    return null;
  }
  return function renderSource(item: SourceNode) {
    const value = values.get(item);
    if (item.format === 'badge') {
      return <span className="inline-block max-w-full break-words rounded-md bg-fill px-2 py-0.5 text-meta text-fg">{value}</span>;
    }
    if (item.format === 'code') {
      return <pre className="max-w-full overflow-auto whitespace-pre-wrap break-words rounded-lg bg-fill-soft p-2 font-mono text-body">{value}</pre>;
    }
    return <span className="whitespace-pre-wrap [overflow-wrap:anywhere]">{value}</span>;
  };
}
