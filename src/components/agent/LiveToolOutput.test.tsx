// @vitest-environment jsdom
/**
 * 执行中输出的分段渲染：看起来必须和直接渲染文本一样（文字全量、顺序不变），
 * 只是内部切成了若干块。jsdom 不做布局，排版代价与滚动几何不在这里验证
 * （见 `scrollFollow.test.tsx` 的贴底跟随，以及真实浏览器里的计时）。
 */
import { afterEach, describe, expect, it } from 'vitest';
import v8 from 'node:v8';
import vm from 'node:vm';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { appendOutput, SEGMENT_CHARS, type StreamOutput } from '@/lib/liveOutputSegments';
import LiveToolOutput from './LiveToolOutput';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement | null = null;
let root: Root | null = null;

afterEach(() => {
  if (root) {
    act(() => root?.unmount());
    root = null;
  }
  container?.remove();
  container = null;
});

function mount(text: string): HTMLElement {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => {
    root?.render(<LiveToolOutput text={text} />);
  });
  return container;
}

function rerender(text: string) {
  act(() => {
    root?.render(<LiveToolOutput text={text} />);
  });
}

const row = (i: number) => `drwxr-xr-x 2 root root 4096 /var/lib/some/path/file_${i}.log\n`;
const SMALL_PART_CHARS = 8 * 1024;

describe('LiveToolOutput', () => {
  it('短输出：文字原样显示', () => {
    const el = mount('line 1\nline 2\n');
    expect(el.textContent).toBe('line 1\nline 2\n');
  });

  it('长输出：被切成多块，但拼起来逐字符等于输入', () => {
    const text = Array.from({ length: 3000 }, (_, i) => row(i)).join('');
    expect(text.length).toBeGreaterThan(64 * 1024 * 2);
    const el = mount(text);
    expect(el.children.length).toBeGreaterThan(2);
    expect(el.textContent).toBe(text);
  });

  it('追加输出：封口块的 DOM 节点保持不动，只有末块在长', () => {
    const first = Array.from({ length: 2500 }, (_, i) => row(i)).join('');
    const el = mount(first);
    const sealedBefore = Array.from(el.children).slice(0, -1);
    expect(sealedBefore.length).toBeGreaterThan(0);

    const more = Array.from({ length: 200 }, (_, i) => row(10_000 + i)).join('');
    rerender(first + more);

    expect(el.textContent).toBe(first + more);
    sealedBefore.forEach((node, i) => {
      expect(el.children[i]).toBe(node);
    });
  });

  it('文本被换成别的内容时整体换新，不残留旧块', () => {
    const el = mount(Array.from({ length: 2500 }, (_, i) => row(i)).join(''));
    rerender('brand new\n');
    expect(el.textContent).toBe('brand new\n');
    expect(el.children.length).toBe(1);
  });

  it.each([
    ['ASCII', 'x', SEGMENT_CHARS],
    ['中文', '中', SMALL_PART_CHARS],
  ] as const)('%s 长行反复追加、换行封页、再追加时保留跨片选区', (_, char, size) => {
    const el = mount('');
    let state: StreamOutput = { result: '' };
    let full = '';
    const append = (chunk: string) => {
      full += chunk;
      state = appendOutput(state, chunk);
      act(() => {
        root?.render(<LiveToolOutput text={state.result} pages={state.outputPages} />);
      });
      expect(el.textContent).toBe(full);
    };
    append(char.repeat(size - 3) + 'ABCDEF' + '中'.repeat(SEGMENT_CHARS));
    const line = el.firstElementChild!;
    expect(line.children).toHaveLength(2 + SEGMENT_CHARS / size);
    const first = line.children[0].firstChild!;
    const second = line.children[1].firstChild!;
    const selection = window.getSelection()!;
    selection.setBaseAndExtent(first, size - 3, second, 3);
    expect(selection.toString()).toBe('ABCDEF');
    for (const chunk of ['更多', '字符🙂', '\r', '\n', '下一页\n', 'x'.repeat(SEGMENT_CHARS) + '\n']) {
      append(chunk);
      expect(el.firstElementChild).toBe(line);
      expect(line.children[0].firstChild).toBe(first);
      expect(line.children[1].firstChild).toBe(second);
      expect(selection.toString()).toBe('ABCDEF');
    }
    selection.selectAllChildren(el);
    expect(selection.toString()).toBe(full);
  });

  it('小片避开表情时，原本在 64K 边界前已稳定的选区仍能保留', () => {
    const text = ('字'.repeat(8191) + '👩‍👩‍👦').padEnd(63000, '字') + 'ABC' + '字'.repeat(2534);
    const el = mount(text);
    const part = Array.from(el.firstElementChild!.children).find((node) => node.textContent?.includes('ABC'))!;
    const offset = part.textContent!.indexOf('ABC');
    const selection = window.getSelection()!;
    selection.setBaseAndExtent(part.firstChild!, offset, part.firstChild!, offset + 3);
    expect(selection.toString()).toBe('ABC');
    rerender(text + '字'.repeat(32));
    expect(selection.toString()).toBe('ABC');
    expect(part.textContent!.length).toBeLessThan(SMALL_PART_CHARS);
  });

  it('大段切点也避开表情时，后续大段从实际安全切点起算', () => {
    const prefix = '日志\n';
    const first = '字'.repeat(SEGMENT_CHARS - 1) + '👩‍👩‍👦字';
    const second = ('中'.repeat(SMALL_PART_CHARS - 1) + '🐳').padEnd(SEGMENT_CHARS, '字');
    const text = prefix + first + second + '尾';
    const el = mount(text);
    let end = 0;
    const cuts = Array.from(el.firstElementChild!.children, (part) => (end += part.textContent!.length));
    expect(cuts).toContain(prefix.length + first.length);
    expect(cuts).toContain(text.length - 1);
    expect(el.textContent).toBe(text);
  });

  it('只看本行开头，前面多行的语言、页长和后续追加不改变片长', () => {
    const prefix = '检查日志🐳\n'.repeat(7000);
    const ascii = '中文提示🐼' + 'x'.repeat(SEGMENT_CHARS);
    const el = mount(prefix + ascii);
    const line = el.firstElementChild!;
    expect(line.children).toHaveLength(2);
    const first = line.firstElementChild!;
    expect(first.textContent?.length).toBe(prefix.length + SEGMENT_CHARS);
    rerender(prefix + ascii + '汉'.repeat(SEGMENT_CHARS));
    expect(line.firstElementChild).toBe(first);
    expect(line.children).toHaveLength(3);
  });

  it('页内有前置短行时，混排单行本身超过阈值才分片，切点避开表情', () => {
    const prefix = 'line\n'.repeat(12000);
    const head = 'x'.repeat(4000) + '字'.repeat(SMALL_PART_CHARS - 4001) + '👨‍👩‍👦';
    const text = prefix + head.padEnd(SEGMENT_CHARS, 'y');
    const el = mount(text);
    expect(el.firstElementChild?.children).toHaveLength(0);
    rerender(text + '字');
    expect(el.firstElementChild?.firstElementChild?.textContent).toBe(prefix + head + 'y');
    expect(el.textContent).toBe(text + '字');
  });

  it('刚好满一页的中文行收到换行时不重新分片', () => {
    const text = '字'.repeat(SEGMENT_CHARS);
    const el = mount(text);
    for (const suffix of ['\r', '\r\n', '\r\n下一行']) {
      rerender(text + suffix);
      expect(el.firstElementChild?.children).toHaveLength(0);
      expect(el.textContent).toBe(text + suffix);
    }
  });

  it('已有封页时超长行保留制表符与空行，搜索高亮可跨片', () => {
    const first = 'a'.repeat(SEGMENT_CHARS - 1) + '\n';
    const tail = '\n\t' + '你'.repeat(SMALL_PART_CHARS - 4) + 'ABCDEF\t終わり' + '中'.repeat(SEGMENT_CHARS);
    const state = appendOutput({ result: '' }, first + tail);
    const el = mount('');
    const draw = (searchKeyword?: string) => act(() => {
      root?.render(<LiveToolOutput text={state.result} pages={state.outputPages} searchKeyword={searchKeyword} />);
    });
    draw();
    const page = el.firstElementChild;
    expect(el.lastElementChild?.firstElementChild?.textContent?.endsWith('ABC')).toBe(true);
    draw('abcdef');
    expect(el.querySelector('mark')?.textContent).toBe('ABCDEF');
    draw();
    expect(el.firstElementChild).toBe(page);
    expect(el.textContent).toBe(first + tail);
  });

  it.each(['👨‍👩‍👦', '🇨🇳', 'a\u0301', 'السلام عليكم', 'नमस्ते', 'Ａカ한🙂', '\uFEFF\t'])(
    '超长行不在复杂文字内部切分 %s',
    (cluster) => {
      const text = 'x'.repeat(SEGMENT_CHARS - 1) + cluster + 'end';
      const el = mount(text);
      expect(el.textContent).toBe(text);
      expect(el.firstElementChild?.children).toHaveLength(2);
      expect(el.firstElementChild?.firstElementChild?.textContent).toContain(cluster);
    },
  );

  it('找不到安全分界时整行保留，普通多行封页无需再切', () => {
    const line = '👨‍👩‍👦'.repeat(10000);
    const el = mount(line);
    expect(el.firstElementChild?.childElementCount).toBe(0);
    expect(el.textContent).toBe(line);
    const rows = 'first row\n'.repeat(8000);
    rerender(rows);
    expect(el.children).toHaveLength(2);
    expect(el.firstElementChild?.childElementCount).toBe(0);
    expect(el.textContent).toBe(rows);
  });

  it.each([
    ['ASCII 大片', 'x'.repeat(SEGMENT_CHARS)],
    ['中文小片', '汉'.repeat(SMALL_PART_CHARS)],
    ['不足 8K 的段末短片', ('汉'.repeat(SMALL_PART_CHARS - 1) + '🐳').padEnd(SEGMENT_CHARS, '汉')],
  ])('每帧恰好停在%s末尾时，旧片不会通过 DOM 属性保留每帧的整串输出', (_, chunk) => {
    v8.setFlagsFromString('--expose-gc');
    const gc = vm.runInNewContext('gc') as (() => void) | undefined;
    if (!gc) return;
    const el = mount('');
    gc();
    gc();
    const before = process.memoryUsage().heapUsed;
    let text = '';
    for (let i = 0; i < 48; i++) {
      text += chunk;
      rerender(text);
    }
    gc();
    gc();
    const retained = process.memoryUsage().heapUsed - before;
    expect(el.textContent).toBe(text);
    expect(retained).toBeLessThan(text.length * 12);
  });

  it('空文本不渲染任何块', () => {
    const el = mount('');
    expect(el.children.length).toBe(0);
    expect(el.textContent).toBe('');
  });
});
