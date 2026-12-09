import { useEffect, useRef, type RefObject } from 'react';
import { bindUserScrollIntent, createScrollIntent, type ScrollIntent } from '@/lib/agentScroll';

/**
 * 用户的滚动意图（滚轮 / 触摸 / 方向键 / 拖滚动条）。
 *
 * 返回的是**只有用户输入能改**的状态：程序化贴底不许清它（旧实现会在贴底时顺手
 * `userScrolling.current = false`，把用户刚滚上去的证据抹掉，于是永远判成「在底部」）。
 * 读取方：
 *  - `current` —— 用户亲手动过滚动；scroll 事件里据此决定要不要更新跟随状态
 *    （没有它时，虚拟列表自己的尺寸修正也会被当成「用户上滑」而误停跟随）；
 *  - `isGestureActive(intent)` —— 手势窗口内，程序化贴底应当让路，别掐死滚轮 / 惯性动画；
 *  - `clearUserGesture(intent)` —— 用户自己滑回底部 / 点「回到底部」/ 发消息 / 跳转时清。
 *
 * 注释与取舍见 `lib/agentScroll.ts` 的「用户滚动意图」段。
 */
export function useAgentScrollIntent(
  container: RefObject<HTMLElement | null>,
  visible = true,
): ScrollIntent {
  const ref = useRef<ScrollIntent | null>(null);
  ref.current ??= createScrollIntent();
  const intent = ref.current;
  useEffect(() => {
    const node = container.current;
    if (!node || !visible) return;
    return bindUserScrollIntent(node, intent);
  }, [container, visible, intent]);
  return intent;
}
