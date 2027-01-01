/**
 * useMessageJump —— 「滚到某条消息并闪一下」的执行器。
 *
 * 消息列表是虚拟化的：目标行可能还没挂载、所在的折叠回合可能还没展开、目标高度还没
 * 量出来。所以这里分三步，每一步都容忍"还没好"：
 * 1. 等 `slots` 里出现目标行（折叠展开 / 窗口扩大之后才会出现）→ `scrollToIndex` 让虚拟列表
 *    先把它挂载出来；
 * 2. 逐帧等 DOM 里出现目标消息，找到后把消息顶部对齐到滚动容器顶部，行高在测量中会变，
 *    所以对齐到误差收敛为止；
 * 3. 对齐的块闪一下。
 * 一直等不到目标（比如被别的变更顶掉）则放弃，不乱滚。
 *
 * 所有"跳到某条消息"的调用方最终都走这里（经 `messageJumpStore` → `AgentTranscript` →
 * 列表句柄），不要再各写一套。
 */
import { useCallback, useEffect, useRef, useState, type RefObject } from 'react';
import type { VirtualizerHandle } from 'virtua';
import { flashElement } from '@/lib/flashElement';
import type { MessageSlot } from './virtualMessageSlots';

const GIVE_UP_MS = 3000;
const ALIGN_FRAMES = 14;
/** 目标贴着滚动容器顶部时留的呼吸空间。 */
const TOP_GAP = 12;

interface Pending {
  readonly id: string;
  readonly align: 'start' | 'match';
  readonly token: number;
}

interface Options {
  root: RefObject<HTMLElement | null>;
  scrollRef: RefObject<HTMLElement | null>;
  virtualizer: RefObject<VirtualizerHandle | null>;
  slots: readonly MessageSlot[];
}

export function useMessageJump({ root, scrollRef, virtualizer, slots }: Options) {
  const [pending, setPending] = useState<Pending | null>(null);
  const counter = useRef(0);

  const start = useCallback((id: string, align: Pending['align'] = 'start') => {
    setPending({ id, align, token: ++counter.current });
  }, []);

  // 放弃计时：目标一直没出现（被撤回、被别的变更顶掉……）就不再等
  useEffect(() => {
    if (!pending) return;
    const timer = setTimeout(
      () => setPending((p) => (p?.token === pending.token ? null : p)),
      GIVE_UP_MS,
    );
    return () => clearTimeout(timer);
  }, [pending]);

  const slotIndex = pending
    ? slots.findIndex((slot) =>
        slot.rows?.some((row) => row.kind === 'message' && row.message.id === pending.id),
      )
    : -1;

  useEffect(() => {
    if (!pending || slotIndex < 0) return;
    const { id, token } = pending;
    const match = pending.align === 'match';
    const align = match ? 'center' : 'start';
    let cancelled = false;
    let frame = 0;

    if (virtualizer.current) virtualizer.current.scrollToIndex(slotIndex, { align });
    else
      root.current
        ?.querySelector<HTMLElement>(`[data-message-id="${CSS.escape(id)}"]`)
        ?.scrollIntoView?.({ block: align });

    let waited = 0;
    let settled = 0;
    const step = () => {
      if (cancelled) return;
      frame = requestAnimationFrame(step);
      waited += 1;
      const scroll = scrollRef.current;
      const message = root.current?.querySelector<HTMLElement>(`[data-message-id="${CSS.escape(id)}"]`);
      if (!scroll || !message) {
        if (waited > ALIGN_FRAMES * 3) finish();
        return;
      }
      // 搜索时居中展示上下文。单条回复长过一屏时，对齐到第一处高亮；
      // 工具输出与代码块还有自己的滚动条，也需要露出命中的那一行。
      const mark = match ? message.querySelector('mark') : null;
      const nested = mark?.closest('pre');
      const target = mark && (message.offsetHeight > scroll.clientHeight || nested) ? mark : message;
      // 普通单行的中心由虚拟列表负责，只修正折叠组内的成员和超长正文里的词。
      if (match && target === message && !message.closest('[data-virtual-row-collection]')) {
        finish();
        return;
      }
      const rect = target.getBoundingClientRect();
      const viewport = scroll.getBoundingClientRect();
      // 时间线的宿主恢复按钮吸顶时仍要露出目标消息的第一行。
      const controls = scroll.querySelector<HTMLElement>('[data-plugin-layout-toggle]')?.offsetHeight ?? 0;
      const gap = match ? Math.max(controls, (viewport.height - rect.height) / 2) : TOP_GAP + controls;
      const delta = rect.top - viewport.top - gap;
      if (Math.abs(delta) > 2 || (nested && waited === 1)) {
        if (nested && mark && waited === 1) {
          mark.scrollIntoView?.({ block: 'center', inline: 'nearest' });
        } else if (match && virtualizer.current && viewport.height > 0) {
          // 通过列表更新滚动目标，避免后续行高测量把视口拉回整条长消息的中点。
          virtualizer.current.scrollTo(scroll.scrollTop + delta * scroll.clientHeight / viewport.height);
        } else scroll.scrollBy?.({ top: delta });
        settled = 0;
      } else {
        settled += 1;
      }
      if ((settled >= 2 && (!match || waited >= 6)) || waited >= ALIGN_FRAMES) {
        if (!match) flashElement(message);
        finish();
      }
    };
    const finish = () => {
      cancelled = true;
      cancelAnimationFrame(frame);
      setPending((p) => (p?.token === token ? null : p));
    };
    frame = requestAnimationFrame(step);
    const scroll = scrollRef.current;
    // 用户已经开始阅读，停止后续测量校正。
    if (match) {
      scroll?.addEventListener('wheel', finish, { passive: true });
      scroll?.addEventListener('touchstart', finish, { passive: true });
    }
    return () => {
      scroll?.removeEventListener('wheel', finish);
      scroll?.removeEventListener('touchstart', finish);
      cancelled = true;
      cancelAnimationFrame(frame);
    };
  }, [pending, slotIndex, root, scrollRef, virtualizer]);

  return { start, locatingMatch: pending?.align === 'match' };
}
