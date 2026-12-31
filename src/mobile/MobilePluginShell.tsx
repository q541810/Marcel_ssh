import { useLayoutEffect, useRef, type KeyboardEvent } from 'react';
import { ChevronLeft } from 'lucide-react';
import { PluginShellTitle, type PluginShellProps } from '@/components/plugins/PluginShellTitle';
import { useAnimatedClose } from '@/hooks/useAnimatedPresence';
import MobileFullscreenPage from './ui/MobileFullscreenPage';
import MobileSheet from './ui/MobileSheet';

function handleKey(event: KeyboardEvent) {
  event.stopPropagation();
  // 外接键盘和网页转发的 Escape 也交给栈顶（可能是页内的选项抽屉）。
  if (event.key !== 'Escape' || event.defaultPrevented || event.nativeEvent.isComposing) return;
  event.preventDefault();
  if (!event.repeat) window.__marcelHandleBack?.();
}

function PluginPageContent({ title, pluginName, onClose, children }: PluginShellProps) {
  const scroll = useRef<HTMLDivElement>(null);
  // 全屏壳会在开场动画开始后才挂载内容，因此在内容自己的挂载周期监听高度变化。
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
  return (
    <div
      data-plugin-ui-shell="true"
      role="dialog"
      aria-modal="true"
      aria-label={`${title} · 本机插件 ${pluginName}`}
      className="flex min-h-0 flex-1 flex-col text-fg"
      onKeyDown={handleKey}
    >
      <header
        className="flex shrink-0 items-center gap-2 px-3 pb-3"
        style={{ paddingTop: 'max(0.5rem, var(--safe-top))' }}
      >
        <button
          type="button"
          className="hit-area pressable focus-ring flex h-8 w-8 shrink-0 items-center justify-center rounded-full text-fg-secondary active:bg-fill-soft"
          onClick={onClose}
          aria-label="返回"
        >
          <ChevronLeft aria-hidden size={20} strokeWidth={1.5} />
        </button>
        <PluginShellTitle title={title} pluginName={pluginName} />
      </header>
      <div ref={scroll} className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 pb-4 wrap-anywhere [--plugin-viewport:100%] [&_input]:scroll-my-2 [&_textarea]:scroll-my-2">
        {children}
      </div>
    </div>
  );
}

export default function MobilePluginShell(props: PluginShellProps) {
  const { presentation, pluginName, title, onClose, onClosing, children } = props;
  const { closing, requestClose, onAnimationEnd } = useAnimatedClose(onClose, onClosing);
  const sheet = presentation === 'dialog' || presentation === 'float';
  const sheetBody = useRef<HTMLDivElement>(null);

  // MobileSheet 自己掌管开合与返回键。等它实际收回才卸载外层，子控件的动效不能提前结束收回。
  useLayoutEffect(() => {
    if (!sheet) return;
    const panel = sheetBody.current?.closest<HTMLElement>('[role="dialog"]');
    if (!panel) return;
    panel.dataset.pluginUiShell = 'true';
    panel.setAttribute('aria-label', `${title} · 本机插件 ${pluginName}`);
    panel.addEventListener('animationend', onAnimationEnd);
    return () => panel.removeEventListener('animationend', onAnimationEnd);
  }, [sheet, pluginName, title, onAnimationEnd]);

  if (sheet) {
    return (
      <MobileSheet
        open={!closing}
        onClose={requestClose}
        maxHeightClassName="max-h-[min(85dvh,calc(100dvh-var(--ime-bottom,0px)-var(--safe-top,0px)))] pl-[env(safe-area-inset-left,0px)] pr-[env(safe-area-inset-right,0px)]"
        title={<PluginShellTitle title={title} pluginName={pluginName} />}
      >
        <div ref={sheetBody} onKeyDown={handleKey} className="px-4 pb-4 text-fg wrap-anywhere [&_input]:scroll-my-2 [&_textarea]:scroll-my-2">
          {children}
        </div>
      </MobileSheet>
    );
  }

  return (
    <MobileFullscreenPage
      region="mobile-plugin-shell"
      className="bg-surface"
      closing={closing}
      onExitAnimationEnd={onAnimationEnd}
      onBack={requestClose}
    >
      <PluginPageContent {...props} onClose={requestClose} />
    </MobileFullscreenPage>
  );
}
