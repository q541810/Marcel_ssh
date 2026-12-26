import type { MarkdownTree } from '@/lib/markdownProcessor';

const MARK = 'rounded-sm bg-indigo-400/30 text-fg';
function pattern(query: string) {
  const tokens = [...new Set(query.trim().split(/\s+/).filter(Boolean))].sort(
    (a, b) => b.length - a.length,
  );
  if (!tokens.length) return null;
  return new RegExp(
    '(' + tokens.map((t) => t.replace(/[.*+?^$()|[\]\\]/g, '\\$&')).join('|') + ')',
    'giu',
  );
}

export function highlightPlainText(text: string, query = '') {
  const re = pattern(query);
  return re
    ? text.split(re).map((piece, i) =>
        i % 2 ? (
          <mark className={MARK} key={i}>
            {piece}
          </mark>
        ) : (
          piece
        ),
      )
    : text;
}

// 只改渲染树里的文本，保留 Markdown 结构、URL 过滤和代码复制；不能修改 worker 共享的原树。
export function highlightMarkdown(query: string) {
  const re = pattern(query);
  type Node = MarkdownTree['children'][number];
  const visit = (nodes: Node[]): Node[] =>
    nodes.flatMap((node): Node[] => {
      // ReactMarkdown 把原始 HTML 转义成可见文字。首次检索和追加后的检索
      // 都按字面值匹配，不能依赖它在某次渲染中恰好把 raw 改写为了 text。
      if ((node.type === 'text' || node.type === 'raw') && re) {
        return node.value
          .split(re)
          .map((value, i) =>
            i % 2
              ? {
                  type: 'element',
                  tagName: 'mark',
                  properties: { className: [MARK] },
                  children: [{ type: 'text', value }],
                }
              : { type: 'text', value },
          );
      }
      if (node.type !== 'element' || node.tagName === 'math' || node.tagName === 'svg')
        return [node];
      return [{ ...node, children: visit(node.children) as typeof node.children }];
    });
  return () => (tree: MarkdownTree) => ({ ...tree, children: visit(tree.children) });
}
