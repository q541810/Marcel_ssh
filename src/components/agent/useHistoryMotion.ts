import { useLayoutEffect, useRef, useState, type RefObject } from 'react';
import type { AnimatedPresence } from '@/hooks/useAnimatedPresence';
import { clamp, keyframes, prefersReducedMotion, speedAt, springPath } from '@/lib/motion';

const SETTLE = { response: 0.26, tolerance: () => 0.001 };
const SIZE_SPRINGS = {
  width: { ...SETTLE, initialSpeed: 0 },
  // 搜索框只伸缩 0.5rem，起步每毫秒走全程的 2.4%，剩余不足 1% 时收稳。
  height: { ...SETTLE, initialSpeed: 0.024, tolerance: () => 0.01 },
};

/** 抽屉宽度和搜索框高度各自保留进度、速度，反向时从当前帧续接。 */
function useSizeSpring(
  ref: RefObject<HTMLElement>,
  property: 'width' | 'height',
  expanded: boolean,
  small: string,
  large: string,
) {
  const target = expanded ? 1 : 0;
  const pose = useRef({ progress: target, speed: 0 });

  useLayoutEffect(() => {
    const element = ref.current;
    const { progress, speed } = pose.current;
    if (progress === target && speed === 0) return;
    if (!element?.animate || prefersReducedMotion()) {
      pose.current = { progress: target, speed: 0 };
      return;
    }

    const spring = SIZE_SPRINGS[property];
    // 只在静止时给初速度，中途反向沿用上一帧的速度。
    const velocity = speed || (target - progress) * spring.initialSpeed;
    const run = springPath({ progress }, { progress: velocity }, { progress: target }, spring);
    // 插值真实尺寸，让相邻内容跟随布局，文字不拉伸，窗口缩放时仍能适配。
    const animation = element.animate(
      run.samples.map(({ progress: p }) => ({
        [property]: `calc(${1 - p} * ${small} + ${p} * ${large})`,
      })),
      { duration: run.ms, fill: 'backwards' },
    );
    return () => {
      const t = Number(animation.currentTime ?? 0);
      if (t >= run.ms) pose.current = { progress: target, speed: 0 };
      else if (t > 0) {
        pose.current = { progress: run.path(t).progress, speed: speedAt(run.path, t).progress };
      }
      animation.cancel();
    };
  }, [ref, property, target, small, large]);

  return expanded ? large : small;
}

export function useHistorySearchHeight(field: RefObject<HTMLInputElement>, focused: boolean) {
  // 按下会话按钮就会触发输入框失焦。松手前保留高度，避免列表上移让点击落空。
  const [holdingButton, setHoldingButton] = useState(false);
  const expanded = focused || holdingButton;
  useLayoutEffect(() => {
    if (!expanded) return;
    const controller = new AbortController();
    const capture = { capture: true, signal: controller.signal };
    const press = (e: PointerEvent) => {
      if (e.button === 0 && e.target instanceof Element && e.target.closest('button'))
        setHoldingButton(true);
    };
    const release = () => setHoldingButton(false);
    window.addEventListener('pointerdown', press, capture);
    window.addEventListener('pointerup', release, capture);
    window.addEventListener('pointercancel', release, capture);
    window.addEventListener('blur', release, { signal: controller.signal });
    return () => controller.abort();
  }, [expanded]);

  return useSizeSpring(
    field,
    'height',
    expanded,
    'var(--history-field-height)',
    'calc(var(--history-field-height) + 0.5rem)',
  );
}

/** 0 在右侧屏幕外，1 完全展开。抽屉和遮罩共用这条轨迹。 */
export function useHistoryDrawerMotion(
  { phase, onAnimationEnd }: AnimatedPresence,
  expanded = false,
) {
  const drawer = useRef<HTMLDivElement>(null);
  const backdrop = useRef<HTMLDivElement>(null);
  const pose = useRef({ shown: 0, speed: 0 });
  const width = useSizeSpring(drawer, 'width', expanded, 'min(23rem, 100%)', 'min(62rem, 100%)');

  useLayoutEffect(() => {
    const panel = drawer.current;
    const shade = backdrop.current;
    const closing = phase === 'exit';
    if (!panel || !shade || !panel.animate) {
      if (closing) onAnimationEnd();
      return;
    }

    const { frames, fade, duration, velocity } = drawerFrames(pose.current, closing);
    const timing = { duration, fill: closing ? 'both' : 'backwards' } as const;
    const slide = panel.animate(frames, timing);
    const dim = shade.animate(fade, timing);
    if (closing) slide.onfinish = () => onAnimationEnd();

    return () => {
      // 中途反向时用屏幕上的进度续接。即便搜索改变了面板宽度，比例仍然有效。
      const t = Number(slide.currentTime ?? 0);
      if (t >= duration) pose.current = { shown: closing ? 0 : 1, speed: 0 };
      else if (t > 0) {
        pose.current = { shown: Number(getComputedStyle(shade).opacity), speed: velocity(t) };
      }
      slide.onfinish = null;
      slide.cancel();
      dim.cancel();
    };
  }, [phase, onAnimationEnd]);

  return { drawer, backdrop, width };
}

function drawerFrames({ shown, speed }: { shown: number; speed: number }, closing: boolean) {
  if (prefersReducedMotion()) {
    const fade = [{ opacity: shown }, { opacity: closing ? 0 : 1 }];
    return { frames: fade, fade, duration: 120, velocity: () => 0 };
  }

  // 与手机抽屉一致，退出时目标略过屏幕边缘，刚好移出就结束，避免在边缘拖尾。
  const run = springPath(
    { shown },
    { shown: speed },
    { shown: closing ? -0.12 : 1 },
    closing ? { ...SETTLE, response: 0.3 } : SETTLE,
  );
  const edge = closing ? run.samples.findIndex((p) => p.shown <= 0) : -1;
  const duration = edge < 0 ? run.ms : edge * run.dt;
  const fade = keyframes(run.path, duration, (p) => ({ opacity: clamp(p.shown, 0, 1) }));
  const frames = keyframes(run.path, duration, (p) => ({
    transform: `translateX(${(1 - clamp(p.shown, 0, 1)) * 100}%)`,
    // 最后一点阴影随抽屉淡出，不在卸载瞬间消失。
    opacity: clamp(p.shown * 10, 0, 1),
  }));
  return { frames, fade, duration, velocity: (t: number) => speedAt(run.path, t).shown };
}
