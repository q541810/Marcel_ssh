import { useEffect, useLayoutEffect, useState, type RefObject } from "react";

export interface ViewportSize {
  width: number;
  height: number;
}

const read = (): ViewportSize => ({
  width: window.innerWidth,
  height: window.innerHeight,
});

/** 窗口可视尺寸；旋转屏幕 / 分屏改变大小时更新。 */
export function useViewportSize(): ViewportSize {
  const [size, setSize] = useState(read);
  useEffect(() => {
    const update = () =>
      setSize((previous) => {
        const next = read();
        return previous.width === next.width && previous.height === next.height
          ? previous
          : next;
      });
    update();
    window.addEventListener("resize", update);
    window.addEventListener("orientationchange", update);
    return () => {
      window.removeEventListener("resize", update);
      window.removeEventListener("orientationchange", update);
    };
  }, []);
  return size;
}

export function getAgentInputMaxHeight(panelHeight: number): number {
  return Math.max(120, Math.round(panelHeight * 0.5));
}

/** 输入框最多占面板一半；停靠区或手机键盘改变可用高度时同步收紧。 */
export function useAgentInputMaxHeight(
  ref: RefObject<HTMLElement | null>,
  enabled = true,
): number {
  const [maxHeight, setMaxHeight] = useState(240);

  useLayoutEffect(() => {
    if (!enabled) return;
    const panel = ref.current?.closest<HTMLElement>(
      '[data-region="agent-panel"], [data-region="mobile-agent"]',
    );
    if (!panel) return;

    const update = () => {
      if (panel.clientHeight <= 0) return;
      const next = getAgentInputMaxHeight(panel.clientHeight);
      setMaxHeight((previous) => (previous === next ? previous : next));
    };
    update();

    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(update);
    observer?.observe(panel);
    window.addEventListener('resize', update);
    window.addEventListener('orientationchange', update);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', update);
      window.removeEventListener('orientationchange', update);
    };
  }, [enabled, ref]);

  return maxHeight;
}
