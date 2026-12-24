import { memo, useRef } from 'react';
import {
  advanceSegments, emptySegments, type LiveSegments, type OutputPage,
} from '@/lib/liveOutputSegments';
import { highlightPlainText } from './historyHighlight';

/**
 * 执行中工具输出的内容（放在工具卡片那个固定高度的 `<pre>` 里）。
 *
 * 文字原样、全量显示，和直接渲染 `{text}` 看起来一模一样（贴底跟随、上翻、选中复制
 * 都不变）；区别只在内部：输出按换行切成若干块，已封口的块被 memo 住不再重排，
 * 每帧只有最后一块跟着新输出增长。这样重排代价只跟「这一帧新到的量」有关，不再
 * 随已累计的总量线性变慢。分段规则与取舍见 `lib/liveOutputSegments.ts`。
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
  return (
    <>
      {sealed.map((segment, index) => (
        <SealedSegment key={index} page={segment} searchKeyword={searchKeyword} />
      ))}
      {tail !== '' && <span className="block">{highlightPlainText(tail, searchKeyword)}</span>}
    </>
  );
}

/** 已封口的一块：引用不变时 React 直接跳过。 */
const SealedSegment = memo(function SealedSegment({ page, searchKeyword }: {
  page: OutputPage | string;
  searchKeyword?: string;
}) {
  const text = typeof page === 'string' ? page : page.read();
  return <span className="block">{highlightPlainText(text, searchKeyword)}</span>;
});

export default LiveToolOutput;
