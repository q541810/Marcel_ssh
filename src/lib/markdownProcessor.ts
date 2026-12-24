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
  // `\[ \]` / `\( \)` 要在 markdown 解析前改写（解析后反斜杠已被当转义吃掉）；
  // parse 与 runSync 必须用同一份文本，autolinkRepair 靠 file.value 的偏移回读原文。
  const text = normalizeMathDelimiters(rawText);
  // runSync 必须显式带上 file：transformer（如 autolinkRepair）要从 file.value
  // 读原文；只传树的话 file 是空的，插件会被静默跳过。
  const tree = processor.runSync(processor.parse(text), text);
  // 中文链接修复等插件已经用完源码坐标。渲染、搜索高亮和复制只读节点内容，
  // 不必把每个节点的起止行列再跨线程复制并留在消息缓存里。
  const pending: Array<typeof tree | (typeof tree.children)[number]> = [tree];
  while (pending.length) {
    const node = pending.pop()!;
    delete node.position;
    if ('children' in node) {
      for (const child of node.children) pending.push(child);
    }
  }
  return tree;
}

export type MarkdownTree = ReturnType<typeof parseMarkdown>;
export interface MarkdownRequest { id: number; text: string }
export type MarkdownResponse = { id: number; tree: MarkdownTree } | { id: number; error: true };
