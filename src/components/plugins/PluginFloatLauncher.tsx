import { useRef, useState, type ComponentType, type PointerEvent, type ReactNode } from 'react';
import { PluginEntryIcon } from './PluginEntryIcon';
import { usePluginEntries } from './pluginUiRuntime';
import { PluginWorkbench } from './PluginWorkbench';
import { stopPluginNavigationKey } from './usePluginWorkbench';
import { clamp } from '@/lib/motion';
import type { UiEntry } from '@/lib/pluginUi';

interface LauncherProps {
  mobile: boolean;
  Panel: ComponentType<{ title: string; open: boolean; onClose: () => void; children: ReactNode }>;
}

/** 多个授权入口共用一个按钮，避免堆在主界面上遮住操作。弹层由各自平台提供。 */
export function PluginFloatLauncher(props: LauncherProps) {
  const entries = usePluginEntries('app.floating');
  if (!entries.length) return null;
  return <FloatingButton {...props} entries={entries} />;
}

function FloatingButton({ mobile, Panel, entries }: LauncherProps & { entries: UiEntry[] }) {
  const [open, setOpen] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const track = useRef<HTMLDivElement>(null);
  const thumb = useRef<HTMLDivElement>(null);
  const ratio = useRef(mobile ? 0.5 : 1);
  const drag = useRef<{ id: number; y: number; height: number; offset: number }>();
  const moved = useRef(false);

  // 贴边上下拖。只在按下时量一次，手指移动只写位移，落下再按百分比适配键盘和横竖屏。
  function start(event: PointerEvent<HTMLButtonElement>) {
    if (!event.isPrimary || event.button !== 0) return;
    moved.current = false;
    const height = track.current?.clientHeight;
    if (!height) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    drag.current = { id: event.pointerId, y: event.clientY, height, offset: 0 };
  }

  function move(event: PointerEvent<HTMLButtonElement>) {
    const state = drag.current;
    if (!state || state.id !== event.pointerId || !thumb.current) return;
    const delta = event.clientY - state.y;
    if (!moved.current && Math.abs(delta) < 5) return;
    moved.current = true;
    const origin = ratio.current * state.height;
    state.offset = clamp(origin + delta, 0, state.height) - origin;
    thumb.current.style.transform = `translateY(${state.offset}px)`;
  }

  function finish(event: PointerEvent<HTMLButtonElement>) {
    const state = drag.current;
    if (!state || state.id !== event.pointerId || !thumb.current) return;
    drag.current = undefined;
    ratio.current = clamp(ratio.current + state.offset / state.height, 0, 1);
    thumb.current.style.top = ratio.current * 100 + '%';
    thumb.current.style.transform = '';
  }

  function close() {
    setOpen(false);
    if (!mobile) button.current?.focus({ preventScroll: true });
  }

  const single = entries.length === 1 ? entries[0] : undefined;
  const title = single ? `${single.label} · ${single.pluginName}` : '悬浮插件';
  return (
    <>
      <div
        ref={track}
        data-plugin-float-track
        className={mobile ? 'pointer-events-none absolute z-[2]' : 'pointer-events-none fixed right-3 top-16 bottom-24 z-20'}
        style={mobile ? {
          top: 'calc(var(--safe-top) + 4rem)',
          right: 'max(env(safe-area-inset-right, 0px), 0.75rem)',
          bottom: 'calc(var(--mobile-content-bottom) + 5rem)',
        } : undefined}
      >
        <div ref={thumb} className={`absolute right-0 w-max ${mobile ? 'top-1/2' : 'top-full'}`}>
          <button
            ref={button}
            type="button"
            data-plugin-ui-inline
            onKeyDown={stopPluginNavigationKey}
            className={`pressable focus-ring surface-glass pointer-events-auto flex -translate-y-1/2 touch-none select-none items-center gap-1.5 rounded-full px-2.5 py-1.5 font-medium text-fg ${
              mobile ? 'hit-area max-w-[40vw] text-caption' : 'max-w-52 cursor-grab text-meta hover:bg-state-mid active:cursor-grabbing'
            }`}
            title={single?.shortcutLabel ? title + ' · ' + single.shortcutLabel : title}
            aria-label={title}
            aria-haspopup="dialog"
            aria-expanded={single ? undefined : open}
            onPointerDown={start}
            onPointerMove={move}
            onPointerUp={finish}
            onPointerCancel={finish}
            onLostPointerCapture={finish}
            onClick={(event) => {
              if (event.detail !== 0 && moved.current) return;
              if (single) single.open();
              else setOpen(true);
            }}
          >
            <PluginEntryIcon entry={single} size={15} className="shrink-0" />
            <span className="truncate">{single ? single.label : `插件 · ${entries.length}`}</span>
          </button>
        </div>
      </div>
      <Panel title="悬浮插件" open={open} onClose={close}>
        <PluginWorkbench
          mobile={mobile}
          groups={[{ title: '悬浮入口', entries }]}
          onClose={close}
        />
      </Panel>
    </>
  );
}
