import { useLayoutEffect, useRef, type KeyboardEvent } from 'react';

/** 外接键盘和网页转发的 Escape 交给栈顶，可能是页内的选项抽屉。 */
export function handlePluginPageKey(event: KeyboardEvent) {
  event.stopPropagation();
  if (event.key !== 'Escape' || event.defaultPrevented || event.nativeEvent.isComposing) return;
  event.preventDefault();
  if (!event.repeat) window.__marcelHandleBack?.();
}

/** 全屏壳在开场动画后才挂载内容。软键盘改变高度时把正在编辑的控件滚到可见区。 */
export function usePluginPageScroll() {
  const scroll = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const body = scroll.current;
    if (!body || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => {
      const active = document.activeElement;
      if (active instanceof HTMLElement && body.contains(active)) {
        active.scrollIntoView({ block: 'nearest' });
      }
    });
    observer.observe(body);
    return () => observer.disconnect();
  }, []);
  return scroll;
}
