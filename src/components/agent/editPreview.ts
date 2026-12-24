/** 批量编辑对照的行坐标。旧会话只有 startLine，仍按原来的片段展示。 */
export interface EditHunk {
  startLine: number;
  afterStartLine: number;
  before: string;
  after: string;
  first: number;
  end: number;
  beforeLines: number;
  afterLines: number;
  joinedLines: boolean;
}

const VIRTUAL_LINES = 256;

function lineCount(text: string, count: unknown) {
  if (!text) return count === 1 ? 1 : 0;
  let lines = 1;
  for (let i = text.indexOf('\n'); i >= 0; i = text.indexOf('\n', i + 1)) lines++;
  // 新片段按行拼接，末尾的换行代表最后一个空行。旧版也可能直接给文件全文。
  return lines === count || !text.endsWith('\n') ? lines : lines - 1;
}

export function parseHunks(metadata?: Record<string, unknown>): EditHunk[] | null {
  const raw = metadata?.hunks;
  if (!Array.isArray(raw) || raw.length === 0) {
    // 小于 16 KB 也可能有几千行。带替换坐标的密集编辑同样按块展示，
    // 普通文件和覆盖写入仍走全文差异比较。
    const matches = metadata?.match_line_positions;
    if (!Array.isArray(matches) || matches.length < 2 || !Number.isSafeInteger(metadata?.match_line_delta)
      || typeof metadata?.before !== 'string' || typeof metadata.after !== 'string') return null;
    const { before, after } = metadata;
    const beforeLines = lineCount(before, undefined);
    const afterLines = lineCount(after, undefined);
    if (Math.max(beforeLines, afterLines) < VIRTUAL_LINES) return null;
    return [{
      startLine: 1, afterStartLine: 1, before, after, beforeLines, afterLines,
      first: 0, end: matches.length, joinedLines: false,
    }];
  }
  const hunks: EditHunk[] = [];
  let first = 0;
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const o = item as Record<string, unknown>;
    const count = typeof o.repeat === 'number' && o.repeat > 1 && Number.isSafeInteger(first + o.repeat)
      ? o.repeat : 1;
    const startLine = Number(o.startLine ?? o.start_line ?? 1) || 1;
    const before = String(o.before ?? '');
    const after = String(o.after ?? '');
    hunks.push({
      first,
      end: first + count,
      startLine,
      afterStartLine: Number(o.afterStartLine) || startLine,
      before,
      after,
      beforeLines: lineCount(before, o.beforeLines),
      afterLines: lineCount(after, o.afterLines),
      joinedLines: o.beforeLines !== undefined && o.afterLines !== undefined,
    });
    first += count;
  }
  return hunks.length > 0 ? hunks : null;
}

/** 大预览按可见块比较，每次只给 diffLines 一小段。两侧按命中位置切，
 * 不能各自每隔 N 行截断，否则一次插入就会让后面的所有行都错位。 */
export interface EditBlock {
  hunk: EditHunk;
  before: string;
  after: string;
  startLine: number;
  afterStartLine: number;
  header: boolean;
}

function readLines(text: string, joinedLines: boolean) {
  let offset = 0;
  return (count: number) => {
    const start = offset;
    for (let i = 0; i < count; i++) {
      const newline = text.indexOf('\n', offset);
      if (newline < 0) {
        offset = text.length;
        // join 后的最后一行可能是空行。全文和旧记录则保留原有的文件结尾。
        return joinedLines ? text.slice(start) + '\n' : text.slice(start);
      }
      offset = newline + 1;
    }
    return text.slice(start, offset);
  };
}

/** 同一行拆成多个块通常在首块展示原行。但连续增删整行时，短侧的这一行
 * 实际上是变更之后的首行，须留到末块对齐。每组只前瞻一次，不建整份行索引。 */
function firstBlockPairing(hunk: EditHunk, matches: readonly number[], delta: number) {
  const probe = (text: string) => {
    const read = readLines(text, hunk.joinedLines);
    let cursor = 0;
    return (index: number) => {
      if (index < cursor) return undefined;
      read(index - cursor);
      cursor = index + 1;
      return read(1);
    };
  };
  const before = probe(hunk.before);
  const after = probe(hunk.after);
  const shortLine = (i: number) => matches[i] + Math.min(0, delta) * i;
  let last = -1;
  let pair = 1;
  return (i: number) => {
    if (i <= last) return pair;
    last = i;
    while (last + 1 < hunk.end && shortLine(last + 1) === shortLine(i)) last++;
    const left = matches[last] - hunk.startLine + Math.max(0, -delta);
    const right = matches[last] + last * delta - hunk.afterStartLine + Math.max(0, delta);
    pair = left >= 0 && left < hunk.beforeLines && right >= 0 && right < hunk.afterLines &&
      before(left) === after(right) ? 0 : 1;
    return pair;
  };
}

export function editBlocks(hunks: EditHunk[], matches: readonly number[], delta?: number) {
  // 写入预演没有替换坐标，旧记录也没有行数差。保持各自原来的整段比较，
  // 否则开头只插了一行，后面每个分块边界都会多报一对虚假的增删。
  const virtual = delta !== undefined && matches.length > 1 &&
    hunks.reduce((n, h) => n + 1 + Math.max(h.beforeLines, h.afterLines), 0) > VIRTUAL_LINES;
  const blocks: EditBlock[] = [];
  for (const hunk of hunks) {
    const readBefore = readLines(hunk.before, hunk.joinedLines);
    const readAfter = readLines(hunk.after, hunk.joinedLines);
    const pair = firstBlockPairing(hunk, matches, delta ?? 0);
    let left = 0;
    let right = 0;
    let next = hunk.first;
    do {
      let endLeft = virtual ? Math.min(left + 32, hunk.beforeLines) : hunk.beforeLines;
      let endRight = virtual ? Math.min(right + 32, hunk.afterLines) : hunk.afterLines;
      // 优先在同一次替换的起点同时切开两侧，避免把原样保留的行误标为增删。
      if (delta !== undefined && matches.length >= hunk.end && endLeft > left && endRight > right &&
        (endLeft < hunk.beforeLines || endRight < hunk.afterLines)) {
        const oldAt = (i: number) => matches[i] - hunk.startLine;
        const newAt = (i: number) => matches[i] + delta * i - hunk.afterStartLine;
        while (next < hunk.end && oldAt(next) <= endLeft && newAt(next) <= endRight) next++;
        if (next > hunk.first) {
          const oldRow = oldAt(next - 1);
          const newRow = newAt(next - 1);
          if (oldRow > left && newRow > right) {
            endLeft = oldRow;
            endRight = newRow;
          } else if (delta > 0) {
            const paired = oldRow + Math.max(pair(next - 1), endRight - newRow - delta);
            endLeft = Math.max(left, Math.min(endLeft, paired));
          } else if (delta < 0) {
            const paired = newRow + Math.max(pair(next - 1), endLeft - oldRow + delta);
            endRight = Math.max(right, Math.min(endRight, paired));
          }
        }
      }
      blocks.push({
        hunk, header: left === 0 && right === 0,
        startLine: hunk.startLine + left,
        afterStartLine: hunk.afterStartLine + right,
        before: readBefore(endLeft - left),
        after: readAfter(endRight - right),
      });
      left = endLeft;
      right = endRight;
    } while (left < hunk.beforeLines || right < hunk.afterLines);
  }
  return { blocks, virtual };
}
