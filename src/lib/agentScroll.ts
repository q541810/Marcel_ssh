/** Shared sticky-follow zone: distance from bottom <= this is "still pinned". */
export const NEAR_BOTTOM_THRESHOLD_PX = 80;

/**
 * 内嵌滚动区（思考区 / 工具输出 / 压缩摘要）的贴底判定区。
 * 这些盒子只有几行高（120px ~ 40vh），用宿主列表的 80px 会把"明显已经上翻"
 * 也算成贴底，用户刚往上拖一点就又被拽回去。
 */
export const INNER_FOLLOW_THRESHOLD_PX = 24;

/** Distance from bottom <= threshold counts as sticky-follow zone. */
export function isNearBottom(
  scrollTop: number,
  clientHeight: number,
  scrollHeight: number,
  thresholdPx = NEAR_BOTTOM_THRESHOLD_PX,
): boolean {
  return scrollHeight - scrollTop - clientHeight <= thresholdPx;
}

/** Stream / dynamic updates should pin to bottom only if sticky zone or user just sent. */
export function shouldAutoScroll(
  isNearBottom: boolean,
  userJustSent: boolean,
): boolean {
  return isNearBottom || userJustSent;
}

/** FAB when user left bottom and there is something to jump to. */
export function shouldShowScrollToBottomFab(
  isNearBottom: boolean,
  hasMessages: boolean,
): boolean {
  return !isNearBottom && hasMessages;
}

// ── 用户滚动意图 ────────────────────────────────────────────────────────────
//
// 贴底跟随与用户上滑「打架」的根因：跟随判定只能从 scroll 事件里猜「用户还在不在
// 底部」，而程序化写 `scrollTop` 本身也会派发 scroll 事件、并且会**掐死浏览器正在
// 进行的滚轮 / 惯性滚动动画**。流式内容每来一段就写一次，于是用户刚滚上去就被拽
// 回来；更糟的是旧实现让程序化贴底顺手清掉「用户在滚」标记，用户的意图被抹掉后
// 永远判成「在底部」。
//
// 所以这里把意图做成**只有用户输入能改**的状态：
//  - 输入事件（wheel / 触摸 / 方向键 / 拖滚动条）当场置位，程序化贴底不许清它；
//  - 手势窗口内程序化贴底一律让路，不去打断用户的滚动动画；
//  - 只有用户自己滑回底部、点「回到底部」、发消息、跳转时才 clear。

/** 用户手势窗口：这段时长内的程序化贴底让路，别掐死正在进行的滚轮 / 惯性滚动。 */
export const USER_GESTURE_MS = 250;

export interface ScrollIntent {
  /** 用户是否亲手动过滚动（wheel / 触摸 / 方向键 / 拖滚动条）。程序化贴底不能清它。 */
  current: boolean;
  /** 最近一次用户输入（或用户向上滚动）的时刻；0 = 还没有。 */
  lastInputAt: number;
}

function now(): number {
  return typeof performance !== 'undefined' ? performance.now() : Date.now();
}

export function createScrollIntent(): ScrollIntent {
  return { current: false, lastInputAt: 0 };
}

/** 记一次用户输入：进入手势窗口。 */
export function markUserGesture(intent: ScrollIntent): void {
  intent.current = true;
  intent.lastInputAt = now();
}

/** 用户明确要求重新跟随（点「回到底部」/ 发消息 / 跳转 / 点折叠箭头）：清掉手势状态。 */
export function clearUserGesture(intent: ScrollIntent): void {
  intent.current = false;
  intent.lastInputAt = 0;
}

/** 用户手势是否仍在进行中 —— 程序化贴底此时应当让路。 */
export function isGestureActive(intent: ScrollIntent): boolean {
  return intent.current && now() - intent.lastInputAt < USER_GESTURE_MS;
}

const SCROLL_KEYS = ['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' '];
const INTERACTIVE = 'button, a, input, textarea, select, [role="button"]';

/**
 * 把「用户亲手滚动」的输入事件绑到节点上，返回解绑函数。
 * 挂在容器上（内滚盒子自己挂一份，外层容器也会收到冒泡的 wheel）。
 */
export function bindUserScrollIntent(node: HTMLElement, intent: ScrollIntent): () => void {
  const mark = () => {
    if (!node.hasAttribute('data-agent-capture')) markUserGesture(intent);
  };
  const pointer = (event: Event) => {
    // 点折叠箭头 / 按钮是「我在读」，不是滚动：手势不算，但跟随状态由调用方另行接管。
    if ((event.target as Element | null)?.closest?.(INTERACTIVE)) return;
    mark();
  };
  const key = (event: KeyboardEvent) => {
    if (SCROLL_KEYS.includes(event.key)) mark();
  };
  node.addEventListener('wheel', mark, { passive: true });
  node.addEventListener('pointerdown', pointer, { passive: true });
  node.addEventListener('touchstart', mark, { passive: true });
  node.addEventListener('touchmove', mark, { passive: true });
  node.addEventListener('keydown', key);
  return () => {
    node.removeEventListener('wheel', mark);
    node.removeEventListener('pointerdown', pointer);
    node.removeEventListener('touchstart', mark);
    node.removeEventListener('touchmove', mark);
    node.removeEventListener('keydown', key);
  };
}

/**
 * 这次 scroll 事件是不是「用户往上滚」：位置变小、且内容没有同时变短
 * （内容变短引起的 scrollTop 回落是浏览器夹紧，不是用户在上翻）。
 */
export function isUpwardScroll(
  scrollTop: number, scrollHeight: number, last: { top: number; height: number },
): boolean {
  return scrollTop < last.top - 0.5 && scrollHeight >= last.height - 0.5;
}
