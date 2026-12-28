import { useRef, type ReactNode } from 'react';
import { ChevronDown } from 'lucide-react';
import { useConnectionStore } from '@/stores/connectionStore';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { useSessionStore } from '@/stores/sessionStore';
import { sessionTitle } from './sessionUi';
import { selectMobileSession, useMobileSessions } from './mobileSessions';

export function SessionCountButton() {
  const count = useMobileSessions((s) => s.deck.order.length);
  const show = useMobileSessions((s) => s.show);
  if (!count) return null;
  return (
    <button
      type="button"
      className="hit-area pressable focus-ring flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-mid"
      aria-label={`切换会话，已打开 ${count} 个`}
      onClick={() => show()}
    >
      <span className="flex h-5 min-w-5 items-center justify-center rounded-sm border border-current px-0.5 text-caption font-semibold tabular-nums">
        {count}
      </span>
    </button>
  );
}

interface MobileSessionSwitcherProps {
  title: string;
  statusIndicator?: ReactNode;
  children: ReactNode;
}

/** 手势限定在标题区。上下滑、系统侧滑、终端选字和滚动均保留原行为。 */
export default function MobileSessionSwitcher({
  title,
  statusIndicator,
  children,
}: MobileSessionSwitcherProps) {
  const drag = useRef<{ start: number; width: number; target?: string; moved: boolean }>();
  const mask = useRef<HTMLSpanElement>(null);
  const neighbor = useRef<HTMLSpanElement>(null);
  const count = useMobileSessions((s) => s.deck.order.length);
  const show = useMobileSessions((s) => s.show);
  const suppress = useRef(false);
  const privacyMode = usePrivacyMode();

  function finish(commit: boolean) {
    const box = mask.current;
    const state = drag.current;
    drag.current = undefined;
    if (!box || !state) return;
    const transform = box.style.transform;
    box.style.transform = '';
    if (commit && state.target) selectMobileSession(state.target);
    if (
      state.moved &&
      !commit &&
      box.animate &&
      !window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
    ) {
      box.animate([{ transform }, { transform: 'translateX(0)' }], {
        duration: 170,
        easing: 'ease-out',
      });
    }
    if (neighbor.current) neighbor.current.textContent = '';
  }

  return (
    <button
      type="button"
      aria-label={`${title}，切换会话，已打开 ${count} 个`}
      aria-haspopup="dialog"
      className="mono-session-title min-w-0 flex-1 overflow-hidden rounded-md text-left focus-ring"
      style={{ touchAction: 'pan-y' }}
      onClick={(event) => {
        if (!suppress.current || event.detail === 0) show();
        suppress.current = false;
      }}
      onPointerDown={(event) => {
        suppress.current = false;
        if (!event.isPrimary || event.button !== 0) return;
        event.currentTarget.setPointerCapture?.(event.pointerId);
        drag.current = { start: event.clientX, width: event.currentTarget.clientWidth, moved: false };
      }}
      onPointerMove={(event) => {
        const state = drag.current;
        if (!state || !event.isPrimary || !mask.current || !neighbor.current) return;
        const delta = event.clientX - state.start;
        if (!state.moved && Math.abs(delta) < 7) return;
        state.moved = suppress.current = true;
        const { order, tabs } = useMobileSessions.getState().deck;
        const { activeSessionId, sessions } = useSessionStore.getState();
        const index = order.indexOf(activeSessionId ?? '');
        const next = index >= 0 ? sessions[order[index + (delta < 0 ? 1 : -1)]] : undefined;
        const width = state.width;
        const distance = next ? Math.min(Math.abs(delta), width) : Math.min(24, Math.abs(delta) * 0.2);
        state.target = distance > Math.min(56, width * 0.36) ? next?.id : undefined;
        neighbor.current.textContent = next
          ? sessionTitle(next, useConnectionStore.getState().connections, tabs[next.id], privacyMode)
          : '';
        neighbor.current.style.left = delta < 0 ? '100%' : '-100%';
        mask.current.style.transform = `translateX(${distance * Math.sign(delta)}px)`;
      }}
      onPointerUp={() => finish(!!drag.current?.target)}
      onPointerCancel={() => finish(false)}
    >
      <span ref={mask} className="relative block">
        <span className="flex min-w-0 items-center gap-1.5">
          <span className="min-w-0 truncate text-body font-semibold text-fg">{title}</span>
          <ChevronDown aria-hidden="true" className="h-3 w-3 shrink-0 text-fg-secondary" />
          {statusIndicator}
        </span>
        {children}
        <span
          aria-hidden
          ref={neighbor}
          className="absolute top-0 w-full truncate px-2 text-body font-semibold text-fg"
        />
      </span>
    </button>
  );
}
