import { useRef } from 'react';
import { INNER_FOLLOW_THRESHOLD_PX } from '@/lib/agentScroll';
import type { OutputPage } from '@/lib/liveOutputSegments';
import { useIsomorphicLayoutEffect, useStickyFollow } from '@/hooks/useStickyFollow';
import LiveToolOutput from './LiveToolOutput';

// Reveal 动画结束后会放开裁切。用 minmax(0, 1fr) 让长行在 pre 内横滚，
// 同时保留输出的自然宽度，避免短命令把执行中的卡片压到只有标题那么宽。
export const TOOL_OUTPUT_PANEL_CLASS =
  'grid grid-cols-1 min-w-0 ml-3 border-l border-edge/50 pl-3 pr-1.5 py-1.5';

/**
 * 工具卡里执行中的实时输出：固定高度的内滚盒子，输出逐条追加，用户没上翻就
 * 贴着最新一行（判定见 `useStickyFollow`）。
 *
 * 外层的出入场动画由 `TransientReveal` 负责。命令结束后到收起动画播完之前，这个
 * 组件还会再渲染几十毫秒，此时 `executing` 已为假、`text` 已换成最终结果——盒子
 * 必须定格在最后一帧实时输出，不能中途换成最终文本（长度可能差很多，收起的过程中
 * 内容一跳，比不做动画还难看）。
 */
export default function LiveOutputPanel({
  text,
  pages,
  executing,
}: {
  text: string;
  pages?: readonly OutputPage[];
  executing: boolean;
}) {
  const { ref, onScroll, follow } = useStickyFollow<HTMLPreElement>(INNER_FOLLOW_THRESHOLD_PX);
  // 渲染期写 ref 是幂等的（同一个 text 再渲染一次结果相同），StrictMode 双渲染安全
  const shown = useRef({ text, pages });
  if (executing) shown.current = { text, pages };

  useIsomorphicLayoutEffect(() => {
    if (executing) follow();
  }, [text, pages, executing, follow]);

  return (
    <div className={TOOL_OUTPUT_PANEL_CLASS}>
      <pre
        ref={ref}
        onScroll={onScroll}
        className="text-meta text-fg-secondary whitespace-pre max-h-[120px] max-w-full overflow-x-auto overflow-y-auto font-mono leading-relaxed"
      >
        <LiveToolOutput {...shown.current} />
      </pre>
    </div>
  );
}
