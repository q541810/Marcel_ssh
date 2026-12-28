// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import MarkdownBody from './MarkdownBody';
import { markdownRenderManager } from '@/lib/markdownRenderManager';
import { parseMarkdown, type MarkdownTree } from '@/lib/markdownProcessor';
import { copyText } from '@/lib/copyText';
import { MarkdownCapture, MarkdownVisibility } from './markdownVisibility';

vi.mock('@/lib/markdownRenderManager', () => ({
  markdownRenderManager: { request: vi.fn(() => vi.fn()) },
}));
vi.mock('@/lib/externalLinks', () => ({ openExternalLink: vi.fn() }));
vi.mock('@/lib/copyText', () => ({ copyText: vi.fn() }));
let root: Root;
let host: HTMLDivElement;
const tree = (text: string): MarkdownTree => ({
  type: 'root', children: [{ type: 'element', tagName: 'p', properties: {}, children: [{ type: 'text', value: text }] }],
});
beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('Worker', class {});
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});
async function render(content: string) {
  await act(async () => root.render(<MarkdownBody content={content} />));
}
async function deliver(text: string, source = tree(text)) {
  const calls = vi.mocked(markdownRenderManager.request).mock.calls;
  await act(async () => calls[calls.length - 1][2](source, text));
}
it('追加正文时不再遍历已复用的代码，保留滚动位置、检索和复制', async () => {
  const example = Array.from({ length: 80 }, (_, i) => `const answer${i} = ${i};`).join('\n');
  const text = '示例\n\n```js\n' + example + '\n```\n\n解释';
  const source = parseMarkdown(text);
  const pre = source.children.find((node) => node.type === 'element' && node.tagName === 'pre');
  const code = pre?.type === 'element' && pre.children[0];
  if (!code || code.type !== 'element') throw new Error('missing code block');
  const first = code.children[0];
  const read = vi.fn(() => first);
  Object.defineProperty(code.children, 0, { get: read });
  await render(text);
  await deliver(text, source);
  const block = host.querySelector<HTMLElement>('.marcel-code-block')!;
  block.scrollLeft = 75;
  expect(read).toHaveBeenCalled();
  read.mockClear();

  const next = text + ' answer';
  await render(next);
  await deliver(next, { ...source, children: [...source.children.slice(0, -1), ...tree('解释 answer').children] });
  expect(read).not.toHaveBeenCalled();
  expect(host.lastElementChild?.textContent).toBe('解释 answer');
  expect(host.querySelector('.marcel-code-block')).toBe(block);
  expect(block.scrollLeft).toBe(75);
  await act(async () => root.render(<MarkdownBody content={next} searchKeyword="answer" />));
  expect(block.querySelector('mark')?.textContent).toBe('answer');
  expect(host.querySelector('p mark')?.textContent).toBe('answer');
  await act(async () => block.querySelector('button')!.click());
  expect(copyText).toHaveBeenCalledWith(example);
});

it('后文补全跨块引用时刷新前文，保留整篇解析的表格、链接过滤和 HTML 转义', async () => {
  const table = '| A | B |\n| - | - |\n' + '| 1 | 2 |\n'.repeat(150);
  const text = `[文档][ref]\n\n${table}\n[危险](javascript:bad)\n\n<script>bad()</script>`;
  await render(text);
  await deliver(text, parseMarkdown(text));
  expect(host.firstElementChild?.textContent).toBe('[文档][ref]');
  const next = text + '\n\n[ref]: https://example.com';
  await render(next);
  await deliver(next, parseMarkdown(next));
  expect(host.querySelector('p a')?.getAttribute('href')).toBe('https://example.com');
  expect(host.querySelectorAll('table tbody tr')).toHaveLength(150);
  expect(host.querySelector('a[href^="javascript:"], script')).toBeNull();
  expect(host.textContent).toContain('<script>bad()</script>');
});

it('首次搜索和清除后重新搜索都能匹配转义的行内及顶层 HTML', async () => {
  const content = '示例 <em title="target">a</em>\n\n<script>target()</script>';
  const search = (keyword: string, sync = false) =>
    act(async () => root.render(<MarkdownBody content={content} searchKeyword={keyword} sync={sync} />));
  const check = () => {
    expect(host.querySelector('em, script')).toBeNull();
    expect(host.textContent).toBe(content.replace('\n\n', '\n'));
    expect(Array.from(host.querySelectorAll('mark'), (mark) => mark.textContent)).toEqual(['target', 'target']);
  };
  await search('target');
  await deliver(content, parseMarkdown(content));
  check();
  await search('');
  expect(host.querySelector('mark')).toBeNull();
  await search('target');
  check();
  await search('target', true);
  check();
});

it('shows text immediately, then keeps parsed content while the next prefix is processed', async () => {
  await render('first');
  expect(host.textContent).toBe('first');
  expect(host.querySelector('p')).toBeNull();
  await deliver('first');
  expect(host.querySelector('p')?.textContent).toBe('first');
  await render('first next');
  expect(host.querySelector('p')?.textContent).toBe('first');
  await deliver('first next');
  expect(host.textContent).toBe('first next');
});
it('系统长截图不会把新挂载的 Markdown 原文占位截进去，已排好的消息保持原节点', async () => {
  const source = '## 第四段';
  const update = async (capture: boolean) => {
    await act(async () => root.render(
      <MarkdownCapture.Provider value={capture}><MarkdownBody content={source} /></MarkdownCapture.Provider>,
    ));
  };
  await update(false);
  expect(host.textContent).toBe(source);
  await update(true);
  expect(host.querySelector('h2')?.textContent).toBe('第四段');
  await deliver(source, parseMarkdown(source));
  const heading = host.querySelector('h2');
  expect(heading).not.toBeNull();
  await update(false);
  await update(true);
  expect(host.querySelector('h2')).toBe(heading);
});
it('does not show the old parsed answer after replacement', async () => {
  await render('old');
  await deliver('old');
  await render('replacement');
  expect(host.textContent).toBe('replacement');
  expect(host.querySelector('p')).toBeNull();
  await deliver('replacement');
  expect(host.querySelector('p')?.textContent).toBe('replacement');
});
it('falls back to safe Markdown on worker failure, without dropping the latest content', async () => {
  await render('**latest** <script>bad()</script>');
  const calls = vi.mocked(markdownRenderManager.request).mock.calls;
  await act(async () => calls[0][2](null, calls[0][1]));
  expect(host.querySelector('strong')?.textContent).toBe('latest');
  expect(host.querySelector('script')).toBeNull();
});
it('cancels queued work while hidden and requests only the latest content on return', async () => {
  const update = async (visible: boolean, content: string) => {
    await act(async () => root.render(
      <MarkdownVisibility.Provider value={visible}><MarkdownBody content={content} /></MarkdownVisibility.Provider>,
    ));
  };
  await update(true, 'first');
  const cancel = vi.mocked(markdownRenderManager.request).mock.results[0].value;
  await update(false, 'hidden');
  expect(cancel).toHaveBeenCalledTimes(1);
  expect(markdownRenderManager.request).toHaveBeenCalledTimes(1);
  await update(true, 'latest');
  expect(vi.mocked(markdownRenderManager.request).mock.calls[1][1]).toBe('latest');
});

it('高亮用户输入的多个字面词，保留 Markdown 结构，清空后不污染缓存', async () => {
  const content = 'Nginx 匹配 [v1.2]';
  const source = tree(content);
  const renderSearch = async (query: string) => {
    await act(async () => root.render(<MarkdownBody content={content} searchKeyword={query} />));
  };
  await renderSearch('nginx [v1.2]');
  const calls = vi.mocked(markdownRenderManager.request).mock.calls;
  await act(async () => calls[0][2](source, content));
  expect(Array.from(host.querySelectorAll('p mark'), m => m.textContent)).toEqual(['Nginx','[v1.2]']);
  expect(source).toEqual(tree(content));
  await renderSearch('');
  expect(host.querySelector('mark')).toBeNull();
  expect(host.textContent).toBe(content);
  await act(async () => root.render(<MarkdownBody sync content="**部署** [文档](https://example.com)" searchKeyword="部署 文档" />));
  expect(host.querySelector('strong mark')?.textContent).toBe('部署');
  expect(host.querySelector('a mark')?.textContent).toBe('文档');
});
