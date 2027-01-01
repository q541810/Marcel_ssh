import { useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';
import { createPortal } from 'react-dom';
import { GripVertical, X } from 'lucide-react';
import { useAnimatedClose } from '@/hooks/useAnimatedPresence';
import { handleEscapeLayer, useEscapeLayer } from '@/hooks/useEscapeLayer';
import { PluginShellTitle, type PluginShellProps } from './PluginShellTitle';

type Point = { x: number; y: number };

/** 浮窗坐标相对标题栏下方的工作区。拖动中只写 translate，不重绘编辑器或重建网页。 */
function useFloatingPanel(floating: boolean) {
  const pane = useRef<HTMLDivElement>(null);
  const position = useRef<Point | null>(null);
  const limit = useRef({ x: 0, y: 0 });
  const grab = useRef<(Point & { pointer: number }) | null>(null);

  function move(to: Point) {
    const panel = pane.current;
    if (!panel) return;
    const x = Math.min(limit.current.x, Math.max(0, to.x));
    const y = Math.min(limit.current.y, Math.max(0, to.y));
    position.current = { x, y };
    panel.style.translate = `${x}px ${y}px`;
  }

  useLayoutEffect(() => {
    const panel = pane.current;
    const frame = panel?.parentElement;
    if (!floating || !panel || !frame) return;
    const place = () => {
      limit.current = {
        x: Math.max(0, frame.clientWidth - panel.offsetWidth),
        y: Math.max(0, frame.clientHeight - panel.offsetHeight),
      };
      move(position.current ?? { x: limit.current.x - 16, y: 16 });
    };
    place();
    const observer = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(place) : null;
    observer?.observe(frame);
    observer?.observe(panel);
    return () => {
      observer?.disconnect();
      panel.style.translate = '';
      position.current = null;
      grab.current = null;
    };
  }, [floating]);

  const finish = (event: PointerEvent) => {
    if (grab.current?.pointer === event.pointerId) grab.current = null;
  };
  const drag = {
    onPointerDown(event: PointerEvent<HTMLDivElement>) {
      const from = position.current;
      if (!from || event.button !== 0 || grab.current) return;
      event.currentTarget.setPointerCapture(event.pointerId);
      grab.current = {
        pointer: event.pointerId,
        x: event.clientX - from.x,
        y: event.clientY - from.y,
      };
    },
    onPointerMove(event: PointerEvent) {
      const offset = grab.current;
      if (offset?.pointer !== event.pointerId) return;
      move({ x: event.clientX - offset.x, y: event.clientY - offset.y });
    },
    onPointerUp: finish,
    onPointerCancel: finish,
    onLostPointerCapture: finish,
  };

  const nudge = (event: KeyboardEvent) => {
    const from = position.current;
    if (!from) return;
    const keys: Record<string, Point> = {
      ArrowLeft: { x: -16, y: 0 },
      ArrowRight: { x: 16, y: 0 },
      ArrowUp: { x: 0, y: -16 },
      ArrowDown: { x: 0, y: 16 },
    };
    const delta = keys[event.key];
    if (!delta) return;
    event.preventDefault();
    move({ x: from.x + delta.x, y: from.y + delta.y });
  };
  return { pane, drag, nudge };
}

const layout = {
  dialog: 'mx-4 max-h-[95%] w-full max-w-xl rounded-2xl surface-glass',
  panel: 'ml-auto h-full w-full max-w-md border-l border-edge-subtle bg-surface shadow-overlay',
  page: 'h-full w-full bg-surface',
  float: 'left-0 top-0 max-h-full w-full max-w-sm rounded-2xl surface-glass',
};

const animation = {
  dialog: ['modal-panel-enter', 'modal-panel-exit'],
  float: ['modal-panel-enter', 'modal-panel-exit'],
  panel: ['animate-slideInRight motion-reduce:animate-none', 'animate-slideOutRight'],
  page: ['animate-fadeIn motion-reduce:animate-none', 'animate-fadeOut'],
};

const unavailable = '[hidden],[inert],[aria-hidden="true"]';

function tabStops(panel: HTMLElement) {
  return [...panel.querySelectorAll<HTMLElement>(
    'button:enabled,input:enabled,textarea:enabled,iframe,[tabindex="0"]:not([data-focus-end])',
  )].filter((node) => !node.closest(unavailable));
}

// 联网申请是宿主的独立入口；不能把后台插件或其他内联控件带进模态循环。
function resourceEntry() {
  const entry = document.querySelector<HTMLButtonElement>('button[data-plugin-resource-entry]:enabled');
  return entry?.closest(unavailable) ? null : entry;
}

export default function DesktopPluginShell({
  title, pluginName, presentation, front = true, onActivate, onClosing, onClose, children,
}: PluginShellProps) {
  const { closing, requestClose, onAnimationEnd } = useAnimatedClose(onClose, onClosing);
  const floating = presentation === 'float';
  const modal = presentation === 'dialog' || presentation === 'page';
  const { pane, drag, nudge } = useFloatingPanel(floating);
  const close = useRef<HTMLButtonElement>(null);
  const [focused, setFocused] = useState(true);
  // 非模态面板不截获终端里的 Escape；插件内的下拉选单经同一栈优先关闭。
  useEscapeLayer(front && (modal || focused), requestClose);
  const activate = () => {
    if (!front && !closing) onActivate?.();
  };

  useLayoutEffect(() => {
    const trigger = document.activeElement;
    const panel = pane.current;
    return () => {
      if (trigger instanceof HTMLElement && trigger.isConnected && panel?.contains(document.activeElement)) {
        trigger.focus({ preventScroll: true });
      }
    };
  }, [pane]);

  useLayoutEffect(() => {
    const panel = pane.current;
    if (front && panel && !panel.contains(document.activeElement)) {
      panel.focus({ preventScroll: true });
    }
  }, [front, pane]);

  // 入口在面板外，只有前台模态窗口接回它的 Tab，不干预独立请求的浏览顺序。
  useLayoutEffect(() => {
    const panel = pane.current;
    if (!modal || !front || !panel) return;
    function returnToPanel(event: globalThis.KeyboardEvent) {
      if (event.key !== 'Tab' || event.defaultPrevented || event.target !== resourceEntry()) return;
      const nodes = tabStops(panel!);
      event.preventDefault();
      (event.shiftKey ? nodes[nodes.length - 1] : nodes[0])?.focus();
    }
    document.addEventListener('keydown', returnToPanel);
    return () => document.removeEventListener('keydown', returnToPanel);
  }, [front, modal, pane]);

  const keyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    // 保留本地输入和下拉框行为，别触发背景审批或设置搜索。Esc 交给共享弹层栈。
    event.stopPropagation();
    if (event.key === 'Escape') handleEscapeLayer(event.nativeEvent);
    if (!modal || !front || event.key !== 'Tab' || event.defaultPrevented) return;
    const nodes = tabStops(event.currentTarget);
    if (event.shiftKey && (event.target === nodes[0] || event.target === event.currentTarget)) {
      event.preventDefault();
      (resourceEntry() ?? nodes[nodes.length - 1])?.focus();
    } else if (!event.shiftKey && event.target === nodes[nodes.length - 1]) {
      event.preventDefault();
      (resourceEntry() ?? nodes[0])?.focus();
    }
  };

  return createPortal(
    <div
      data-plugin-ui-shell="true"
      data-plugin-ui-front={front}
      className={`fixed inset-x-0 bottom-0 top-8 flex items-center justify-center overflow-clip ${front ? 'z-50' : 'z-[49]'} ${modal ? '' : 'pointer-events-none'}`}
    >
      {presentation === 'dialog' && (
        <div
          aria-hidden
          className={`absolute inset-0 bg-black/50 ${closing ? 'modal-backdrop-exit' : 'modal-backdrop-enter'}`}
          onClick={requestClose}
        />
      )}
      <div
        ref={pane}
        role="dialog"
        aria-label={`${title} · 本机插件 ${pluginName}`}
        aria-modal={(modal && front) || undefined}
        tabIndex={-1}
        onPointerDownCapture={activate}
        onFocus={() => {
          activate();
          setFocused(true);
        }}
        onBlur={(event) => {
          const panel = event.currentTarget;
          if (panel.contains(event.relatedTarget)) return;
          // 操作执行时按钮/输入框会被禁用。Chromium 此时把焦点丢到 body，
          // 不能让用户的下一次回车穿透到后台审批，或让 Esc 失效。
          if (!event.relatedTarget && (modal || event.target.matches(':disabled'))) {
            queueMicrotask(() => {
              if (panel.isConnected && document.activeElement === document.body &&
                  panel.parentElement?.dataset.pluginUiFront === 'true') panel.focus({ preventScroll: true });
            });
          }
          setFocused(false);
        }}
        onKeyDown={keyDown}
        onAnimationEnd={onAnimationEnd}
        className={`${floating ? 'absolute' : 'relative'} pointer-events-auto flex min-h-0 min-w-0 flex-col overflow-hidden text-fg outline-none ${layout[presentation]} ${animation[presentation][closing ? 1 : 0]}`}
      >
        <header className="flex shrink-0 items-center gap-3 px-4 py-3">
          <div
            {...(floating ? drag : {})}
            className={`flex min-w-0 flex-1 items-center gap-2 ${floating ? 'touch-none select-none cursor-grab active:cursor-grabbing' : ''}`}
          >
            {floating && (
              <span
                tabIndex={0}
                role="group"
                aria-label="使用方向键移动浮窗"
                title="拖动或用方向键移动浮窗"
                className="focus-ring shrink-0 rounded-md text-fg-secondary"
                onKeyDown={nudge}
              >
                <GripVertical aria-hidden size={16} strokeWidth={1.5} />
              </span>
            )}
            <PluginShellTitle title={title} pluginName={pluginName} />
          </div>
          <button
            ref={close}
            type="button"
            onClick={requestClose}
            aria-label="关闭"
            className="pressable focus-ring flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-fg-secondary hover:bg-fill-soft hover:text-fg"
          >
            <X aria-hidden size={16} strokeWidth={1.5} />
          </button>
        </header>
        <div className={`min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 pb-4 wrap-anywhere ${presentation === 'panel' || presentation === 'page' ? '[--plugin-viewport:100%]' : ''}`}>
          {children}
        </div>
        {/* iframe 内的 Tab 不会冒泡到父文档，跳出文档时在此接回。 */}
        {modal && <span tabIndex={0} data-focus-end className="sr-only"
          onFocus={() => ((front && resourceEntry()) || close.current)?.focus()} />}
      </div>
    </div>,
    document.body,
  );
}
