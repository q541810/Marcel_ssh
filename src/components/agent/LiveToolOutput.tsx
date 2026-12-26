import { memo, useRef, type ReactElement } from 'react';
import {
  advanceSegments, detach, emptySegments, SEGMENT_CHARS, type LiveSegments, type OutputPage,
} from '@/lib/liveOutputSegments';
import { highlightPlainText } from './historyHighlight';

/**
 * 执行中工具输出的内容（放在工具卡片那个固定高度的 `<pre>` 里）。
 *
 * 文字原样、全量显示，和直接渲染 `{text}` 看起来一模一样（贴底跟随、上翻、选中复制
 * 都不变）；区别只在内部：输出按换行切成若干块，已封口的块被 memo 住不再重排，
 * 每帧只有最后一块跟着新输出增长。极长的单行在显示时再切成行内片段，存储仍只
 * 在换行后封页。分段规则与取舍见 `lib/liveOutputSegments.ts`。
 *
 * 已分页时 text 是活动尾段；收到整串文本时仍可在这里增量分段。
 */
function LiveToolOutput({ text, pages, searchKeyword }: {
  text: string;
  pages?: readonly OutputPage[];
  searchKeyword?: string;
}) {
  const segmentsRef = useRef<LiveSegments>(emptySegments());
  // 已分页的输出以消息里的页为准，滚动、选择和复制仍交给原生 pre。
  // 只有可见的工具卡会解压，先前的页在每一帧到来时复用同一个 DOM 节点。
  if (!pages) {
    segmentsRef.current = advanceSegments(segmentsRef.current, text);
  } else if (segmentsRef.current.consumed) {
    // 首次封页后不再保留上一帧的原文，尤其是迟迟没有换行的长字符串。
    segmentsRef.current = emptySegments();
  }
  const sealed = pages ?? segmentsRef.current.sealed;
  const tail = pages ? text : segmentsRef.current.tail;
  // 尾段收到换行成为封页后，复用原来的节点和其中已稳定的选区。
  const segments = tail ? [...sealed, tail] : sealed;
  return segments.map((segment, index) => (
    <OutputSegment key={index} page={segment} searchKeyword={searchKeyword} />
  ));
}

/** 已封口的页引用不变时 React 直接跳过。 */
const OutputSegment = memo(function OutputSegment({ page, searchKeyword }: {
  page: OutputPage | string;
  searchKeyword?: string;
}) {
  const text = typeof page === 'string' ? page : page.read();
  // 搜索按整段匹配，关键词可以跨越任意行内分界。
  return (
    <span className="block">
      {searchKeyword ? highlightPlainText(text, searchKeyword) : renderLongLine(text)}
    </span>
  );
});

// 中文、表情等密集的长行重排较慢，缩短活动片段。ASCII 长行保留大段，避免
// JSON 等输出平白多出大量 DOM 节点。只取本行开头固定的 8K 个 UTF-16 单位，
// 非 ASCII 达到 1/64 就用小段；追加、封页都不会改变已分片的边界。
const SMALL_PART_CHARS = 8 * 1024;

function inlinePartChars(text: string, lineStart: number) {
  let nonAscii = 0;
  for (let i = lineStart; i < lineStart + SMALL_PART_CHARS; i++) {
    if (text.charCodeAt(i) > 0x7f && ++nonAscii >= SMALL_PART_CHARS / 64) return SMALL_PART_CHARS;
  }
  return SEGMENT_CHARS;
}

function renderLongLine(text: string) {
  if (text.length <= SEGMENT_CHARS) return text;
  // 一页可能先有很多短行。仅最后那条超长行需要切分。
  const lineStart = text.lastIndexOf('\n', SEGMENT_CHARS - 1) + 1;
  // 封页时的换行本身不应让刚好满 64K 的一行重新分片。
  let lineEnd = text.length;
  if (text[lineEnd - 1] === '\n') lineEnd--;
  if (text[lineEnd - 1] === '\r') lineEnd--;
  if (lineEnd - lineStart <= SEGMENT_CHARS) return text;
  const partChars = inlinePartChars(text, lineStart);
  // 小片避开表情时切点会后移，但不能把原先 64K 处已稳定的选区推入活动尾片。
  // 大段仍按原规则从上一个实际切点起算，小片只在大段内部加切点。
  let anchor = lineStart + SEGMENT_CHARS;
  let boundary = lineStart + partChars;
  const safePair = /[ -~\u4e00-\u9fff]{2}/g;
  const parts: ReactElement[] = [];
  let start = 0;
  while (boundary < text.length) {
    // 只在相邻可打印 ASCII / 基本汉字之间切，绕过组合符、连写文字、ZWJ 表情和 CRLF。
    safePair.lastIndex = boundary - 1;
    const match = safePair.exec(text);
    if (!match) break;
    const end = match.index + 1;
    parts.push(<InlinePart key={start} text={text.slice(start, end)} index={parts.length} detachAt={boundary - start} />);
    start = end;
    if (start >= anchor) anchor = start + SEGMENT_CHARS;
    boundary = Math.min(start + partChars, anchor);
  }
  if (!parts.length) return text;
  parts.push(<InlinePart key={start} text={text.slice(start)} index={parts.length} detachAt={boundary - start} />);
  return parts;
}

function InlinePart({ text, index, detachAt }: { text: string; index: number; detachAt: number }) {
  // React 会保留首次写入 DOM 的相同字符串。满片即使还在末尾也可能从此不变，
  // 需当场脱离整串，包含大段末尾不足 8K 的短片。不要 memo 这里的 slice。
  const stable = useRef('');
  if (text.length < detachAt) stable.current = '';
  else if (stable.current !== text) stable.current = detach(text);
  // Chromium 会把同字体的相邻 span 合起来重新排版。这里没有启用小型大写字母，
  // 交替关闭其合成选项只隔离重排。保持 inline 让原生查找、选择和制表位跨片连续。
  const style = index % 2 ? { fontSynthesisSmallCaps: 'none' as const } : undefined;
  return <span style={style}>{stable.current || text}</span>;
}

export default LiveToolOutput;
