import { useLayoutEffect, useRef } from 'react';
import { MOBILE_TABS, type MobileTabId } from '@/lib/mobileTabs';
import { Blend, Recorder, clamp, prefersReducedMotion, softLimit, springStep } from '@/lib/motion';
import { createLensMotion } from './glassLensMotion';

type Change = (id: MobileTabId) => void;
type Drag = {
  pointer: number;
  touch: boolean;
  x: number;
  y: number;
  start: number;
  pressed: number;
  index: number;
  moved: boolean;
  offset: number;
};

const indexOf = (id: MobileTabId) => MOBILE_TABS.findIndex((tab) => tab.id === id);

// 触摸只改变镜片和图标。原来的导航仍负责显示页面、记住滚动位置和处理返回。
export function useGlassTabs(active: MobileTabId, change: Change, visible: boolean) {
  const ref = useRef<HTMLElement>(null);
  const state = useRef({ active, change });
  const view = useRef<ReturnType<typeof mountGlass>>();
  useLayoutEffect(() => {
    state.current = { active, change };
    view.current?.select(indexOf(active));
  }, [active, change]);
  useLayoutEffect(() => {
    // 布局省略原生页签时，portal 离开文档但组件仍在，不能保留上一次拖动。
    if (!visible || !ref.current) return;
    const glass = mountGlass(ref.current, indexOf(state.current.active), (id) =>
      state.current.change(id),
    );
    view.current = glass;
    return () => {
      glass.dispose();
      view.current = undefined;
    };
  }, [visible]);
  return ref;
}

function mountGlass(nav: HTMLElement, initial: number, change: Change) {
  const lens = nav.querySelector<HTMLElement>('.mono-lens')!;
  const buttons = Array.from(nav.querySelectorAll<HTMLButtonElement>(':scope > button'));
  const last = buttons.length - 1;
  const samples = new Recorder<{ x: number }>();
  const blend = new Blend<{ x: number }>(32);
  const motion = window.matchMedia?.('(prefers-reduced-motion: reduce)');
  const track = { p: initial, v: 0 };
  const press = { p: 0, v: 0 };
  const jelly = createLensMotion(lens, initial, last);
  let height = 50;
  let active = initial;
  let pitch = 1,
    left = 0,
    frame = 0,
    previous = 0,
    hot = -1;
  let drag: Drag | null = null;
  let suppress = false;
  let reduced = prefersReducedMotion();
  const nearest = (position: number) => clamp(Math.round(position), 0, last);

  function measure() {
    const rect = nav.getBoundingClientRect();
    const first = buttons[0].getBoundingClientRect();
    if (!first.width) return;
    left = first.left - rect.left;
    pitch = first.width;
    height = first.height;
    lens.style.width = pitch + 'px';
    paint();
  }

  // 只在布局变化时测量。运动按页签宽度计算，方向和速度同时驱动拉伸、反光与图标放大。
  function paint() {
    const down = reduced ? 0 : press.p;
    const {
      anchor: x,
      load,
      rim,
      emphasis,
    } = jelly.draw(track.p, pitch, height, left, down, drag?.offset ?? 0);
    nav.style.setProperty('--rim-pose', rim);
    // 跨过分界线一小段再切换预览，避免小幅来回移动时图标、字重闪动。
    const next = drag?.moved && hot >= 0 && Math.abs(x - hot) < 0.58 ? hot : nearest(x);
    if (hot !== next) {
      buttons[hot]?.removeAttribute('data-hot');
      buttons[next].setAttribute('data-hot', '');
      hot = next;
    }
    for (const [i, btn] of buttons.entries()) {
      const distance = x - i;
      const weight = Math.max(0, 1 - Math.abs(distance));
      // 图标仅作轻微等比放大，文字与触控中心不随玻璃挤压。
      const strength = weight * (down * 0.115 + load * 0.04) * emphasis;
      const icon = btn.firstElementChild as HTMLElement;
      icon.style.transform =
        reduced || Math.abs(strength) < 0.003
          ? ''
          : 'translateY(' +
            (-strength * 10).toFixed(2) +
            'px) scale(' +
            (1 + strength).toFixed(3) +
            ')';
    }
  }

  function wake() {
    if (frame) return;
    previous = performance.now();
    frame = requestAnimationFrame(tick);
  }

  function tick(now: number) {
    frame = 0;
    // 弹簧只消费本帧时间。用从按下开始的累计值会使后半程跳过整个回弹。
    const dt = Math.min(64, Math.max(0, now - previous));
    previous = Math.max(previous, now);
    const target = drag?.index ?? active;
    const holding = drag ? 1 : 0;
    if (reduced) {
      track.p = nearest(target);
      track.v = press.p = press.v = 0;
      jelly.reset(track.p);
      paint();
      return;
    }
    if (drag?.moved) {
      track.p = blend.apply({ x: target }).x;
      track.v = samples.velocity({ x: target }).x;
    } else {
      springStep(track, target, drag ? 0.29 : 0.355, drag ? 0.72 : 0.65, dt);
    }
    springStep(press, holding, holding ? 0.24 : 0.32, holding ? 0.56 : 0.64, dt);
    const settled = jelly.advance(track.p, dt, !!drag?.moved);
    const resting =
      Math.abs(track.p - target) < 0.0008 &&
      Math.abs(track.v) < 0.00003 &&
      Math.abs(press.p - holding) < 0.002 &&
      Math.abs(press.v) < 0.0001 &&
      settled;
    if (resting) {
      track.p = target;
      press.p = holding;
      track.v = press.v = 0;
      jelly.reset(target);
    } else {
      frame = requestAnimationFrame(tick);
    }
    paint();
  }

  function feedback(finger: Drag) {
    if (!finger.touch || reduced) return;
    try {
      navigator.vibrate?.(6);
    } catch {
      /* 不支持振动的设备保留视觉反馈。 */
    }
  }

  function down(e: PointerEvent) {
    if (drag || !e.isPrimary || e.button !== 0) return;
    const hit = (e.target as Element).closest('button');
    if (!hit || !buttons.includes(hit)) return;
    suppress = false;
    const i = buttons.indexOf(hit);
    const offset = (e.clientX - hit.getBoundingClientRect().left) / pitch - 0.5;
    // 重新抓住正在移动的镜片时保留手指落点，按别的标签则滑向该项。
    const start = Math.abs(i + offset - track.p) < 0.55 ? track.p : i;
    drag = {
      pointer: e.pointerId,
      touch: e.pointerType === 'touch',
      x: e.clientX,
      y: e.clientY,
      start,
      pressed: i,
      index: i,
      moved: false,
      offset,
    };
    samples.reset();
    samples.push({ x: start });
    blend.clear();
    hit.setPointerCapture?.(e.pointerId);
    nav.setAttribute('data-pressed', '');
    wake();
  }

  function move(e: PointerEvent) {
    const finger = drag;
    if (!finger || finger.pointer !== e.pointerId) return;
    const dx = e.clientX - finger.x,
      dy = e.clientY - finger.y;
    if (Math.abs(dy) > 82 || (!finger.moved && Math.abs(dy) > 9 && Math.abs(dy) > Math.abs(dx))) {
      cancel();
      return;
    }
    if (!finger.moved) {
      if (Math.abs(dx) < 5) return;
      finger.moved = true;
      // 开始横拖时只消除初始偏差，不在连续拖动上再加缓动。
      if (Math.abs(track.p - finger.start) > 0.04) blend.from({ x: track.p }, { x: finger.start });
    }
    const raw = finger.start + dx / pitch;
    const bound = clamp(raw, 0, last);
    const position = bound + softLimit((raw - bound) * 0.42, 0.145);
    finger.index = position;
    samples.push({ x: position });
    wake();
  }

  function release(e: PointerEvent) {
    if (!drag || drag.pointer !== e.pointerId) return;
    move(e);
    const finger = drag;
    if (!finger) return;
    const v = finger.moved ? samples.velocity({ x: finger.index }).x : 0;
    const prediction = softLimit(v * 48, 0.31);
    const chosen = finger.moved ? nearest(finger.index + prediction) : finger.pressed;
    if (finger.moved) {
      track.p = blend.apply({ x: finger.index }).x;
      track.v = softLimit(v, 0.018);
    }
    if (!reduced && Math.abs(chosen - track.p) < 0.48) jelly.release();
    // 手指来回扫过多个页签时只预览，确定切换后只振动一次。
    if (chosen !== active) feedback(finger);
    drag = null;
    suppress = true;
    nav.removeAttribute('data-pressed');
    if (chosen !== active) {
      active = chosen;
      change(MOBILE_TABS[chosen].id);
    }
    wake();
  }

  function cancel(e?: PointerEvent) {
    if (!drag || (e && e.pointerId !== drag.pointer)) return;
    drag = null;
    suppress = true;
    blend.clear();
    nav.removeAttribute('data-pressed');
    wake();
  }

  // Pointer capture 会将拖动后的合成 click 派发回起始按钮。保留键盘和读屏产生的 click。
  function guard(e: MouseEvent) {
    if (suppress && e.detail !== 0) {
      e.stopPropagation();
      e.preventDefault();
    }
    suppress = false;
  }
  function key(e: KeyboardEvent) {
    const focused = buttons.indexOf(e.target as HTMLButtonElement);
    if (focused < 0) return;
    const next =
      e.key === 'ArrowRight'
        ? focused + 1
        : e.key === 'ArrowLeft'
          ? focused - 1
          : e.key === 'Home'
            ? 0
            : e.key === 'End'
              ? last
              : null;
    if (next == null || e.altKey || e.ctrlKey || e.metaKey) return;
    e.preventDefault();
    cancel();
    const i = clamp(next, 0, last);
    buttons[i].focus({ preventScroll: true });
    if (i !== active) change(MOBILE_TABS[i].id);
  }
  function preference() {
    reduced = prefersReducedMotion();
    wake();
  }
  const blur = () => cancel();
  const events = new AbortController();
  const options = { signal: events.signal };
  nav.addEventListener('pointerdown', down, options);
  nav.addEventListener('pointermove', move, options);
  nav.addEventListener('pointerup', release, options);
  nav.addEventListener('pointercancel', cancel, options);
  nav.addEventListener('lostpointercapture', cancel, options);
  nav.addEventListener('click', guard, { ...options, capture: true });
  nav.addEventListener('keydown', key, options);
  window.addEventListener('blur', blur, options);
  motion?.addEventListener?.('change', preference, options);
  const observer = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(measure) : null;
  observer?.observe(nav);
  measure();
  return {
    select(index: number) {
      if (active === index) return;
      cancel();
      active = index;
      wake();
    },
    dispose() {
      events.abort();
      observer?.disconnect();
      cancelAnimationFrame(frame);
      nav.removeAttribute('data-pressed');
      nav.style.removeProperty('--rim-pose');
      for (const btn of buttons) {
        btn.removeAttribute('data-hot');
        (btn.firstElementChild as HTMLElement).style.removeProperty('transform');
      }
    },
  };
}
