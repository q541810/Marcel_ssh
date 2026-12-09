import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
} from 'react';
import {
  bindUserScrollIntent, clearUserGesture, createScrollIntent, isGestureActive, isNearBottom,
  isUpwardScroll, markUserGesture, NEAR_BOTTOM_THRESHOLD_PX, type ScrollIntent,
} from '@/lib/agentScroll';

/**
 * 是否还需要贴底跟随的判定必须在 layout effect 里同步完成：effect 跑在绘制之后，
 * 每来一批新内容都会先闪一帧"停在老位置"再跳过去。
 * （SSR/`renderToStaticMarkup` 下没有 DOM，layout effect 会告警，退回 effect。）
 */
export const useIsomorphicLayoutEffect =
  typeof window !== 'undefined' ? useLayoutEffect : useEffect;

export interface StickyFollow<T extends HTMLElement> {
  /** 挂到滚动容器上的 callback ref（同时负责订阅用户手势）。 */
  ref: (node: T | null) => void;
  /** 挂到同一个容器的 onScroll。 */
  onScroll: () => void;
  /** 内容变长之后调用：用户还在底部就贴到底，上翻了就什么都不做。 */
  follow: () => void;
  /** 重新开始跟随（例如用户重新展开）。 */
  restart: () => void;
}

/**
 * 内嵌滚动区的「贴底跟随」：流式内容增长时，只要用户还在底部就把视口跟到最新一行。
 *
 * 关键在"用户还在不在底部"这个判断来自哪里 —— 只能来自 `onScroll` 记下的状态，
 * **不能**在内容变长之后再量 `scrollHeight - scrollTop - clientHeight`：
 * 那时量到的是"这一批新增了多少"（scrollTop 不会跟着内容一起长），阈值一超
 * 差值就永远补不回来，跟随会永久停住 —— 画面停在老内容上，用户只能手动往下拖。
 *
 * 两条与"用户上滑"相关的硬规矩（理由见 `lib/agentScroll.ts` 的「用户滚动意图」段）：
 *  1. **手一碰向上就停跟随**，不等离开阈值 —— 位置只要变小就立刻脱离，避免流式内容
 *     在阈值内把视口拽回去；
 *  2. **手势窗口内 `follow()` 让路** —— 脚本写 `scrollTop` 会掐死浏览器正在进行的
 *     滚轮 / 惯性滚动动画，不让路就是"我往上滑、它往回拽"的打架。
 *
 * 用法：`ref` 与 `onScroll` 挂到同一个滚动容器；内容变化后用
 * `useIsomorphicLayoutEffect` 调 `follow()`。
 */
export function useStickyFollow<T extends HTMLElement>(
  thresholdPx: number = NEAR_BOTTOM_THRESHOLD_PX,
): StickyFollow<T> {
  const node = useRef<T | null>(null);
  const intentRef = useRef<ScrollIntent | null>(null);
  intentRef.current ??= createScrollIntent();
  const intent = intentRef.current;
  const unbind = useRef<(() => void) | null>(null);
  /** 用户是否还在底部。初值 true：内容从空开始长，一开始当然是在底部。 */
  const pinned = useRef(true);
  const last = useRef({ top: 0, height: 0 });

  const ref = useCallback((next: T | null) => {
    unbind.current?.();
    unbind.current = null;
    node.current = next;
    if (!next) return;
    unbind.current = bindUserScrollIntent(next, intent);
    last.current = { top: next.scrollTop, height: next.scrollHeight };
  }, [intent]);

  const onScroll = useCallback(() => {
    const el = node.current;
    if (!el) return;
    const movedUp = isUpwardScroll(el.scrollTop, el.scrollHeight, last.current);
    last.current = { top: el.scrollTop, height: el.scrollHeight };
    // 上翻中（含触摸惯性）：手势窗口续期，跟随继续让路。
    if (movedUp) markUserGesture(intent);
    pinned.current = !movedUp && isNearBottom(
      el.scrollTop,
      el.clientHeight,
      el.scrollHeight,
      thresholdPx,
    );
  }, [thresholdPx, intent]);

  const follow = useCallback(() => {
    const el = node.current;
    if (!el || !pinned.current || isGestureActive(intent)) return;
    el.scrollTop = el.scrollHeight;
  }, [intent]);

  const restart = useCallback(() => {
    pinned.current = true;
    clearUserGesture(intent);
  }, [intent]);

  return { ref, onScroll, follow, restart };
}
