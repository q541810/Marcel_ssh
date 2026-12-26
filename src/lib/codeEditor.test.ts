import { SearchCursor } from '@codemirror/search';
import { ChangeSet, EditorState, Text } from '@codemirror/state';
import { describe, expect, it } from 'vitest';
import { detectLineSeparator, getFileExtension, readDocText } from './codeEditor';

describe('detectLineSeparator', () => {
  it('纯 LF / 无换行 → 默认', () => {
    expect(detectLineSeparator('a\nb\n')).toBeNull();
    expect(detectLineSeparator('abc')).toBeNull();
  });

  it('纯 CRLF → \\r\\n', () => {
    expect(detectLineSeparator('a\r\nb\r\n')).toBe('\r\n');
  });

  it('混合换行（有孤立 \\n）→ 默认归一化，不冒险把孤立 \\n 留在行内', () => {
    expect(detectLineSeparator('a\r\nb\nc')).toBeNull();
  });
});

describe('readDocText', () => {
  it('按文档自己的换行符拼回，CRLF 往返不变', () => {
    const content = 'a\r\nb\r\n';
    const state = EditorState.create({
      doc: content,
      extensions: [EditorState.lineSeparator.of('\r\n')],
    });
    expect(readDocText(state)).toBe(content);
  });
});

describe('getFileExtension', () => {
  it('取小写扩展名，无扩展名返回空串', () => {
    expect(getFileExtension('A.JSON')).toBe('.json');
    expect(getFileExtension('Makefile')).toBe('');
  });
});

// pnpm 的 @codemirror/state 补丁一次拼接多处修改。用公开的编辑接口核对行边界、
// 撤销与重做，尤其不能把文档换行符之外的字面 \n 重新拆成两行。
describe('批量替换', () => {
  it('长行插入换行后可准确撤销和重做，跨树节点与多字节内容不变', () => {
    const unit = 'INFO中文🌏';
    const before = unit.repeat(1500);
    const doc = Text.of([before]);
    const replacements = Array.from({ length: 1500 }, (_, i) => ({
      from: i * unit.length, to: i * unit.length + 4, insert: 'W\nRN',
    }));
    const changes = ChangeSet.of(replacements, doc.length);
    const changed = changes.apply(doc);
    expect(changed.lines).toBe(1501);
    expect(changed.line(1025).text).toBe('RN中文🌏W');
    expect(changed.toString()).toBe(before.replaceAll('INFO', 'W\nRN'));
    const restored = changes.invert(doc).apply(changed);
    expect(restored.eq(doc)).toBe(true);
    expect(changes.apply(restored).eq(changed)).toBe(true);
  });

  it('相邻替换、首尾和整篇删除按原来的换行约定处理', () => {
    const state = EditorState.create({
      doc: 'ABCDE\r\nF\r\n', extensions: [EditorState.lineSeparator.of('\r\n')],
    });
    const next = state.update({ changes: [
      { from: 0, to: 1, insert: 'W\nR' },
      { from: 1, to: 2, insert: 'N\r\n' },
      { from: 2, to: 4 },
      { from: 6, to: 7, insert: '🌏' },
      { from: state.doc.length, insert: '尾' },
    ] }).state;
    expect(next.doc.toJSON()).toEqual(['W\nRN', 'E', '🌏', '尾']);
    expect(readDocText(next)).toBe('W\nRN\r\nE\r\n🌏\r\n尾');
    const erased = ChangeSet.of(Array.from({ length: 9 }, (_, i) => ({ from: i, to: i + 1 })), 9);
    expect(erased.apply(Text.of(['123456789'])).eq(Text.empty)).toBe(true);
  });
});

describe('编辑器文字查找', () => {
  it('ASCII 与兼容字符仍共用归一化规则，续查位置按原文记录', () => {
    const doc = Text.of(['kKK', 'ﬃffi🌏中文']);
    const matches = (query: string) => {
      const cursor = new SearchCursor(doc, query, 0, doc.length, (text) => text.toLowerCase());
      const results = [];
      while (!cursor.next().done) {
        const { from, to } = cursor.value;
        results.push([from, to, doc.sliceString(from, to)]);
      }
      return results;
    };
    expect(matches('K')).toEqual([[0, 1, 'k'], [1, 2, 'K'], [2, 3, 'K']]);
    expect(matches('K')).toEqual(matches('K'));
    expect(matches('ffi')).toEqual([[4, 5, 'ﬃ'], [5, 8, 'ffi']]);
    expect(matches('I🌏中')).toEqual([[7, 11, 'i🌏中']]);
    expect(matches('k\nﬃ')).toEqual([[2, 5, 'K\nﬃ']]);
    expect(matches('Kx')).toEqual([]);
  });
});
