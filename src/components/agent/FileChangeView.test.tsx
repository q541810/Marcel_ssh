// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { diffLines, lineDiff } from 'diff';
import { MessageViewCacheContext, MessageViewIdContext, type MessageViewCache } from '@/hooks/messageViewState';
import FileChangeView from './FileChangeView';
import { editBlocks, parseHunks } from './editPreview';

let host: HTMLDivElement;
let root: Root;
let cache: MessageViewCache;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  cache = new Map();
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function mount(toolName: 'edit_file' | 'local_edit_file', hunks: object[], occurrences: number, positions?: number[]) {
  act(() => root.render(
    <MessageViewCacheContext.Provider value={cache}>
      <MessageViewIdContext.Provider value="row">
        <FileChangeView toolName={toolName} arguments={{ replace_all: true }} metadata={{
          hunks, occurrences, match_line_positions: positions,
        }} />
      </MessageViewIdContext.Provider>
    </MessageViewCacheContext.Provider>,
  ));
  const scroll = vi.fn();
  const entries = host.querySelectorAll<HTMLElement>('[data-hunk]');
  entries[0].parentElement!.scrollTo = scroll;
  entries.forEach((el, i) => {
    el.getBoundingClientRect = () => new DOMRect(0, 100 * i, 80, 40);
  });
  act(() => vi.advanceTimersByTime(50));
  return scroll;
}

function go(label: string) {
  const button = host.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
  act(() => button!.click());
}

it.each(['write_file', 'local_write_file'] as const)('%s 只去掉末尾换行产生的空项，保留行号与原始文本', (name) => {
  const render = (content: string) => {
    act(() => root.render(<FileChangeView toolName={name} arguments={{ content }} />));
    return Array.from(host.querySelectorAll('.whitespace-pre'), (line) => [
      line.previousElementSibling?.textContent, line.textContent,
    ]);
  };
  expect(render('')).toEqual([]);
  expect(host.firstChild).toBeNull();
  expect(render('\n')).toEqual([['1', '']]);
  expect(render(' 首行\t\r\n\n尾行\n\n')).toEqual([
    ['1', ' 首行\t\r'], ['2', ''], ['3', '尾行'], ['4', ''],
  ]);
  expect(render('尾行')).toEqual([['1', '尾行']]);
});

it('全文对照保留 CRLF 和尾部空行，增删两侧行号及各处跳转标记独立推进', () => {
  const metadata = { before: '首\r\n旧\r\n中\n删\n尾\n\n', after: '首\r\n新\r\n加\n中\n尾\n\n' };
  act(() => root.render(<FileChangeView toolName="edit_file" arguments={{}} metadata={metadata} />));
  const rows = host.querySelectorAll<HTMLElement>('[data-line], [data-after-line]');
  expect(Array.from(rows, (row) => [
    row.dataset.line, row.dataset.afterLine, row.dataset.match,
    ...Array.from(row.querySelectorAll('.whitespace-pre'), (line) => line.textContent),
  ])).toEqual([
    ['1', '1', undefined, '首\r', '首\r'],
    ['2', '2', '0', '旧\r', '新\r'],
    [undefined, '3', undefined, '加'],
    ['3', '4', undefined, '中', '中'],
    ['4', undefined, '1', '删'],
    ['5', '5', undefined, '尾', '尾'],
    ['6', '6', undefined, '', ''],
  ]);
});

it.each(['edit_file', 'local_edit_file'] as const)('%s 共享片段仍能逐处跳转，重新挂载后恢复位置', (name) => {
  const hunks = [
    { startLine: 3, before: '旧内容', after: '新内容', repeat: 2 },
    { start_line: 88, before: 'old', after: 'new' },
  ];
  const scroll = mount(name, hunks, 3);
  expect(host.querySelectorAll('[data-hunk]')).toHaveLength(2);
  expect(host.textContent).toContain('第 1–2/3 处 · L3');
  go('下一处');
  expect(host.textContent).toContain('2 / 3 · L3');
  expect(scroll).toHaveBeenLastCalledWith({ top: 20, behavior: 'smooth' });
  go('下一处');
  expect(host.textContent).toContain('3 / 3 · L88');
  expect(scroll).toHaveBeenLastCalledWith({ top: 120, behavior: 'smooth' });
  act(() => root.render(null));
  const restored = mount(name, hunks, 3);
  expect(restored).toHaveBeenLastCalledWith({ top: 120, behavior: 'smooth' });
  go('上一处');
  expect(host.textContent).toContain('2 / 3 · L3');
  expect(restored).toHaveBeenLastCalledWith({ top: 20, behavior: 'smooth' });
});

it('长行重复千次只渲染一份完整对照，旧格式仍逐段显示', () => {
  const before = '旧🙂'.repeat(20_000) + '尾前';
  const after = '新🙂'.repeat(20_000) + '尾后';
  mount('edit_file', [{ startLine: 1, before, after, repeat: 1000 }], 1000);
  expect(host.querySelectorAll('[data-line]')).toHaveLength(1);
  expect(host.textContent).toContain(before);
  expect(host.textContent).toContain(after);
  expect(host.textContent).toContain('1 / 1000 · L1');
  mount('edit_file', [{ before: 'a', after: 'b' }, { startLine: 7, before: 'c', after: 'd' }], 2);
  go('下一处');
  expect(host.textContent).toContain('2 / 2 · L7');
  expect(host.querySelectorAll('[data-line]')).toHaveLength(2);
});

it.each(['edit_file', 'local_edit_file'] as const)('%s 同一片段内下一处按实际原文行跳转', (name) => {
  const lines = Array.from({ length: 40 }, (_, i) => (i === 11 || i === 29 ? 'A' : 'B') + 'x'.repeat(499));
  const hunks = [{ startLine: 1, repeat: 2, before: lines.join('\n'), after: lines.join('\n').replaceAll('A', 'C') }];
  const scroll = mount(name, hunks, 2, [12, 30]);
  const rows = host.querySelectorAll<HTMLElement>('[data-line]');
  rows.forEach((el, i) => { el.getBoundingClientRect = () => new DOMRect(0, i * 24, 80, 24); });
  expect(host.textContent).toContain('1 / 2 · L12');
  go('下一处');
  expect(host.textContent).toContain('2 / 2 · L30');
  expect(scroll).toHaveBeenLastCalledWith({ top: 29 * 24 + 12, behavior: 'smooth' });
  go('上一处');
  expect(scroll).toHaveBeenLastCalledWith({ top: 11 * 24 + 12, behavior: 'smooth' });
});

it('拆行、合行、空行和密集替换按块保留每一行，两侧分别可还原', () => {
  const long = ('x'.repeat(199) + ';').repeat(5000);
  const split = long.replaceAll(';', '\n').slice(0, -1);
  const dense = '旧\n'.repeat(49999) + '尾';
  for (const [before, after, delta, count] of [
    [long, split, 1, 5000],
    [split, long, -1, 5000],
    [long + 'tail', split + '\ntail', 1, 5000],
    [split + '\ntail', long + 'tail', -1, 5000],
    [dense, dense.replaceAll('旧', '新'), 0, 49999],
    ['a\n'.repeat(500), '\n'.repeat(500), 0, 500],
    ['x\n'.repeat(500), '', -1, 500],
  ] as const) {
    const beforeLines = before.split('\n').length;
    const afterLines = after ? after.split('\n').length : 0;
    const hunks = parseHunks({ hunks: [{ before, after, beforeLines, afterLines, repeat: count }] })!;
    const matches = Array.from({ length: count }, (_, i) => delta > 0 ? 1 : i + 1);
    const { blocks, virtual } = editBlocks(hunks, matches, delta);
    expect(virtual).toBe(true);
    expect(blocks.map((b) => b.before).join('')).toBe(before + '\n');
    expect(blocks.map((b) => b.after).join('')).toBe(after ? after + '\n' : '');
    expect(blocks.filter((b) => b.header)).toHaveLength(1);
    expect(blocks.every((b) => b.before.split('\n').length <= 33 && b.after.split('\n').length <= 33)).toBe(true);
    if (after) {
      expect(blocks[0].before).toBeTruthy();
      expect(blocks[0].after).toBeTruthy();
    }
  }
});

it('命中跨块时不把保留行误报为增删，旧版和覆盖写入沿用整段对照', () => {
  const lines = Array.from({ length: 300 }, (_, i) => i % 30 === 0 ? 'TARGET' : 'line-' + i);
  const before = lines.join('\n');
  const after = before.replaceAll('TARGET', 'TARGET\nNEW');
  const matches = Array.from({ length: 10 }, (_, i) => 1 + i * 30);
  const hunks = parseHunks({ hunks: [{ before, after, repeat: matches.length }] })!;
  const { blocks } = editBlocks(hunks, matches, 1);
  const changes = blocks.flatMap((b) => diffLines(b.before, b.after)).filter((c) => c.added || c.removed);
  expect(changes.map((c) => c.value)).toEqual(Array(10).fill('NEW\n'));
  expect(editBlocks(hunks, matches).virtual).toBe(false);
  const full = parseHunks({ before, after, match_line_positions: matches, match_line_delta: 1 })!;
  const small = editBlocks(full, matches, 1);
  expect(small.virtual).toBe(true);
  expect(small.blocks.map((b) => b.before).join('')).toBe(before);
  expect(small.blocks.map((b) => b.after).join('')).toBe(after);
  const write = parseHunks({ hunks: [{ before, after: 'NEW\n' + before }] })!;
  const previous = editBlocks(write, [1]);
  expect(previous.blocks).toHaveLength(1);
  expect(diffLines(previous.blocks[0].before, previous.blocks[0].after)
    .filter((c) => c.added || c.removed).map((c) => c.value)).toEqual(['NEW\n']);
});

it('批量整行插入或删除跨多块时，不会把紧接着的未改行标为一删一增', () => {
  const context = Array.from({ length: 31 }, (_, i) => 'context-' + i).join('\n');
  const expanded = 'TARGET\n'.repeat(300) + context;
  for (const removing of [true, false]) {
    const before = removing ? expanded : context;
    const after = removing ? context : expanded;
    const matches = Array.from({ length: 300 }, (_, i) => removing ? i + 1 : 1);
    const hunks = parseHunks({ hunks: [{ before, after, repeat: matches.length }] })!;
    const { blocks } = editBlocks(hunks, matches, removing ? -1 : 1);
    const changes = blocks.flatMap((b) => diffLines(b.before, b.after)).filter((c) => c.added || c.removed);
    expect(changes.every((c) => removing ? c.removed : c.added)).toBe(true);
    expect(changes.map((c) => c.value).join('')).toBe('TARGET\n'.repeat(300));
  }
});

it('整文件覆盖写入首次定位到实际变更，不停在原文的首行', () => {
  const before = Array.from({ length: 100 }, (_, i) => 'line-' + i).join('\n');
  const metadata = { before, after: before.replace('line-94', 'changed'), match_line_positions: [1], match_line_delta: 0 };
  act(() => root.render(<FileChangeView toolName="write_file" arguments={{}} metadata={metadata} />));
  const scroll = vi.fn();
  const rows = host.querySelectorAll<HTMLElement>('[data-line]');
  rows.forEach((el, i) => { el.getBoundingClientRect = () => new DOMRect(0, i * 24, 80, 24); });
  rows[0].parentElement!.scrollTo = scroll;
  act(() => vi.advanceTimersByTime(50));
  expect(scroll).toHaveBeenCalledWith({ top: 94 * 24 + 12, behavior: 'smooth' });
});

it.each(['write_file', 'local_write_file'] as const)('%s 整段替换与原生 diff 一致，保留两侧行号、空白及末行', (name) => {
  // 两个文件合计超过 16,000 字节时，后端分别截取每边的 16,000 字节，放进同一片段。
  const large = name === 'local_write_file';
  const pad = large ? 'x'.repeat(24) : '';
  const left = ['', '   ', ...Array.from({ length: 256 }, (_, i) => pad + '旧🙂' + i + '\r'), '末行'];
  const right = ['\t', ...Array.from({ length: 261 }, (_, i) => pad + ' 新 ' + i), '末行'];
  const before = left.join('\n');
  const after = right.join('\n') + '\n';
  expect(diffLines(before, after)).toEqual([
    { count: left.length, value: before, removed: true, added: false },
    { count: right.length, value: after, removed: false, added: true },
  ]);
  const metadata = {
    match_line_positions: [1], file_content: after, line_position: 1,
    ...(large
      ? { hunks: [{ startLine: 1, before, after }], truncated: true }
      : { before, after, match_line_delta: right.length - left.length + 1 }),
  };
  const compare = vi.spyOn(lineDiff, 'diff');
  try {
    act(() => root.render(<FileChangeView toolName={name} arguments={{ content: after }} metadata={metadata} />));
    expect(compare).not.toHaveBeenCalled();
  } finally {
    compare.mockRestore();
  }
  expect(host.textContent?.includes('内容较大，仅显示开头部分')).toBe(large);
  const rows = host.querySelectorAll<HTMLElement>('[data-line], [data-after-line]');
  expect(Array.from(rows, (row) => [
    row.dataset.line, row.dataset.afterLine,
    ...Array.from(row.querySelectorAll('.whitespace-pre'), (line) => line.textContent),
  ])).toEqual(right.map((line, i) => i < left.length
    ? [String(i + 1), String(i + 1), left[i], line]
    : [undefined, String(i + 1), line]));
});

it('首行不同但中间有公共行时仍按原文定位两处，撤销和重新预览不沿用旧锚点', () => {
  const common = Array.from({ length: 260 }, (_, i) => '保留' + i).join('\n');
  const before = '旧头\n' + common + '\n旧尾';
  const after = '新头\n' + common + '\n新尾';
  const render = (text: string) => {
    act(() => root.render(<FileChangeView toolName="edit_file" arguments={{}} metadata={{
      before, after: text, match_line_positions: [1], match_line_delta: 0,
    }} />));
    const rows = host.querySelectorAll<HTMLElement>('[data-line]');
    const scroll = vi.fn();
    rows[0].parentElement!.scrollTo = scroll;
    rows.forEach((el, i) => { el.getBoundingClientRect = () => new DOMRect(0, i * 24, 80, 24); });
    act(() => vi.advanceTimersByTime(50));
    return scroll;
  };
  const scroll = render(after);
  const first = host.querySelector('[data-match="0"]');
  expect(first?.getAttribute('data-line')).toBe('1');
  go('下一处');
  expect(host.querySelector('[data-match="1"]')?.getAttribute('data-line')).toBe('262');
  expect(scroll).toHaveBeenLastCalledWith({ top: 261 * 24 + 12, behavior: 'smooth' });
  go('上一处');
  expect(host.querySelector('[data-match="0"]')).toBe(first);
  expect(scroll).toHaveBeenLastCalledWith({ top: 12, behavior: 'smooth' });
  render(before);
  expect(host.querySelector('[data-match]')).toBeNull();
  render(after);
  expect(host.querySelectorAll('[data-match]')).toHaveLength(2);
});
