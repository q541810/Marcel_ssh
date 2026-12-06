import { memo } from 'react';
import type { AgentMessage } from '@/lib/types';
import Reveal from '@/components/ui/Reveal';
import { useMessageViewState } from '@/hooks/messageViewState';
import { useIsomorphicLayoutEffect, useStickyFollow } from '@/hooks/useStickyFollow';
import { INNER_FOLLOW_THRESHOLD_PX } from '@/lib/agentScroll';
import { ToolCardFrame } from './toolCardChrome';
import { reasoningText } from './agentMessageRows';

/**
 * 推理卡：模型的思维链，长得跟工具调用卡一模一样（同一副 `ToolCardFrame` 壳）。
 *
 * 三条设计约束：
 * 1. **思考中默认展开、思考完自动收起成一行** —— 与工具卡「执行中展开、跑完自动收起」
 *    同一套节奏。收起后只剩「已思考」+ 箭头：标题行**不放推理摘要**，那行文字和展开后
 *    的正文是同一段内容，折叠态再念一遍既重复又撑宽。
 * 2. **手动点开/收起优先于自动**：`userToggle` 存在列表本地的 view cache 里，虚拟列表
 *    把这一行滚出视口再滚回来，用户的 choice 不会丢。
 * 3. **展开/收起用高度动画**（`Reveal`：grid 行 0fr↔1fr，同一条 spring 曲线），
 *    与折叠工具调用过程的那套手风琴是同一个手感，不做「瞬间顶出来 / 瞬间消失」。
 *
 * 纯文本渲染（不走 markdown）：流式期间逐字增长，解析 markdown 只会闪 + 白烧 CPU。
 */

/** 标题图标：四角星（lucide `sparkle` 的路径），一眼就是「模型在想」。 */
const REASONING_ICON_PATHS = [
  'M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .963 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.963 0z',
];

function ReasoningCard({ message, grouped = false }: { message: AgentMessage; grouped?: boolean }) {
  const text = reasoningText(message) ?? '';
  const thinking = !!message.isThinking;
  /** null = 用户没动过，跟随自动（思考中展开、思考完收起）。 */
  const [userToggle, setUserToggle] = useMessageViewState<boolean | null>('reasoning-expanded', null);
  // 思考区内滚：用户上翻后暂停跟随，滑回底部附近再恢复（判定见 useStickyFollow）。
  const { ref, onScroll, follow, restart } = useStickyFollow<HTMLDivElement>(INNER_FOLLOW_THRESHOLD_PX);
  const expanded = userToggle ?? thinking;

  // 流式思考：用户未上翻时跟随最新内容（不带动外层对话滚动）。
  useIsomorphicLayoutEffect(() => {
    if (!expanded || !thinking) return;
    follow();
  }, [text, expanded, thinking, follow]);

  return (
    // 组内成员与工具卡同等待遇：左缩进、上下不留外边距（工具卡本身也没有），
    // 否则推理卡和下面那张工具卡之间会空出一截。
    <div className={`flex min-w-0 justify-start ${grouped ? 'pl-3' : 'my-1'}`} data-reasoning-card>
      {/* 宽度策略与工具卡一致：收起时最多 85%，展开后占满 */}
      <div className={`min-w-0 ${expanded ? 'w-full' : 'max-w-[85%]'}`}>
        <ToolCardFrame
          toolName="reasoning"
          iconPaths={REASONING_ICON_PATHS}
          label={thinking ? '思考中' : '已思考'}
          expanded={expanded}
          onToggle={() => {
            setUserToggle(!expanded);
            // 重新展开时恢复跟随底部
            if (!expanded) restart();
          }}
          trailing={thinking ? (
            <svg className="h-3 w-3 flex-shrink-0 animate-spin text-fg-tertiary motion-reduce:animate-none" fill="none" viewBox="0 0 24 24" aria-hidden="true">
              <circle className="opacity-25" cx="12" cy="12" r="10" stroke="currentColor" strokeWidth="4" />
              <path className="opacity-75" fill="currentColor" d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4z" />
            </svg>
          ) : undefined}
        >
          <Reveal show={expanded}>
            <div className="ml-3 border-l border-edge/50 py-1.5 pl-3 pr-1.5">
              <div
                ref={ref}
                onScroll={onScroll}
                className="max-h-[40vh] overflow-y-auto overscroll-contain whitespace-pre-wrap break-words text-meta text-fg-secondary [overflow-wrap:anywhere]"
              >
                {text}
              </div>
            </div>
          </Reveal>
        </ToolCardFrame>
      </div>
    </div>
  );
}

export default memo(ReasoningCard);
