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

  it('同一行反复追加、换行封页、再追加时保留已经稳定的跨片选区', () => {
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
    append('x'.repeat(SEGMENT_CHARS - 3) + 'ABCDEF' + '中'.repeat(SEGMENT_CHARS));
    const line = el.firstElementChild!;
    expect(line.children).toHaveLength(3);
    const first = line.children[0].firstChild!;
    const second = line.children[1].firstChild!;
    const selection = window.getSelection()!;
    selection.setBaseAndExtent(first, SEGMENT_CHARS - 3, second, 3);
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

  it('已有封页时超长行保留制表符与空行，搜索高亮可跨片', () => {
    const first = 'a'.repeat(SEGMENT_CHARS - 1) + '\n';
    const tail = '\n\t' + '你'.repeat(SEGMENT_CHARS - 4) + 'ABCDEF\t終わり';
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

  it('恰好每帧一片时，旧片不会通过 DOM 属性保留每帧的整串输出', () => {
    v8.setFlagsFromString('--expose-gc');
    const gc = vm.runInNewContext('gc') as (() => void) | undefined;
    if (!gc) return;
    const el = mount('');
    const chunk = 'x'.repeat(SEGMENT_CHARS);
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
