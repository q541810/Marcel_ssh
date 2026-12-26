import { unified } from 'unified';
import remarkParse from 'remark-parse';
import remarkRehype from 'remark-rehype';
import { markdownRehypePlugins, markdownRemarkPlugins } from './markdownPlugins';
import { normalizeMathDelimiters } from './mathDelimiters';

// Match react-markdown's pipeline. Raw HTML stays a raw node, never executable HTML.
const processor = unified()
  .use(remarkParse)
  .use(markdownRemarkPlugins)
  .use(remarkRehype, { allowDangerousHtml: true })
  .use(markdownRehypePlugins)
  .freeze();

export function parseMarkdown(rawText: string) {
  const tree = parseNormalized(normalizeMathDelimiters(rawText));
  stripPositions(tree);
  return tree;
}

function parseNormalized(text: string) {
  // `\[ \]` / `\( \)` 要在 markdown 解析前改写（解析后反斜杠已被当转义吃掉）；
  // parse 与 runSync 必须用同一份文本，autolinkRepair 靠 file.value 的偏移回读原文。
  // runSync 必须显式带上 file：transformer（如 autolinkRepair）要从 file.value
  // 读原文；只传树的话 file 是空的，插件会被静默跳过。
  return processor.runSync(processor.parse(text), text);
}

function stripPositions(tree: MarkdownTree) {
  // 中文链接修复等插件已经用完源码坐标。渲染、搜索高亮和复制只读节点内容，
  // 不必把每个节点的起止行列再跨线程复制并留在消息缓存里。
  const pending: Array<typeof tree | (typeof tree.children)[number]> = [tree];
  let hasRaw = false;
  while (pending.length) {
    const node = pending.pop()!;
    if (node.type === 'raw') hasRaw = true;
    delete node.position;
    if ('children' in node) {
      for (const child of node.children) pending.push(child);
    }
  }
  return hasRaw;
}

export type MarkdownTree = ReturnType<typeof parseNormalized>;
export interface MarkdownRequest { id: number; text: string; previousId?: number }
export type MarkdownResponse = { id: number; tree: MarkdownTree; reuse?: number } | { id: number; error: true };

interface Prefix {
  offset: number;
  count: number;
}

// 只在解析器已分出下一块、其前有空行且上一块不会继续接收内容时切分。
// 不在列表末尾切（新列表项可能改变整份列表的松紧），也不猜代码围栏或公式是否闭合。
function closedPrefix(tree: MarkdownTree, text: string, base: Prefix): Prefix {
  // 中文链接修复会扩写原文再解析，BOM 也会改变偏移；此时不能按坐标切原文。
  if (tree.position?.end.offset !== text.length || text.startsWith('\uFEFF')) return base;
  const nodes = tree.children;
  for (let i = nodes.length - 1; i >= 2; i--) {
    const before = nodes[i - 2];
    const separator = nodes[i - 1];
    const start = nodes[i].position?.start;
    if (before.type !== 'element' || !/^(p|h[1-6]|pre|hr|table)$/.test(before.tagName)) continue;
    // 缩进代码会影响后面空列表项的识别，即使中间隔有空行。
    if (before.tagName === 'pre') {
      const from = before.position?.start.offset;
      if (from === undefined || !/^ {0,3}(`{3}|~{3})/.test(text.slice(from, from + 6))) continue;
    }
    if (separator.type !== 'text' || separator.value !== '\n') continue;
    const end = before.position?.end.offset;
    if (start?.column !== 1 || start.offset === undefined || end === undefined) continue;
    if (!/^(?:\r?\n){2,}$/.test(text.slice(end, start.offset)) || /\s/.test(text[start.offset])) continue;
    // 包含相邻两块之间的换行。重解析的尾部从下一个顶层块的行首开始。
    return { offset: base.offset + start.offset, count: base.count + i };
  }
  return base;
}

/** Worker 只留上次的归一化原文和分界坐标。可复用的树由主线程持有，不再跨线程复制。 */
export function createMarkdownParser() {
  let previous: { id: number; text: string; prefix: Prefix } | undefined;
  return ({ id, text: rawText, previousId }: MarkdownRequest): MarkdownResponse => {
    const text = normalizeMathDelimiters(rawText);
    // 引用链接、脚注的定义可在后文改变前文。公式定界符补齐也可能改写先前的文本。
    const independent = !text.includes(']:');
    const base = independent && previous && previous.id === previousId && text.startsWith(previous.text)
      ? previous.prefix : { offset: 0, count: 0 };
    const tail = text.slice(base.offset);
    const tree = parseNormalized(tail);
    const prefix = independent ? closedPrefix(tree, tail, base) : base;
    // react-markdown 会就地把 raw HTML 替换为文本，复用它会改变后续搜索高亮的范围。
    const hasRaw = stripPositions(tree);
    previous = !hasRaw && prefix.count ? { id, text, prefix } : undefined;
    return { id, tree, reuse: base.count };
  };
}
