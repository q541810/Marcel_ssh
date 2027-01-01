import { Suspense, useId, useLayoutEffect, useRef, type KeyboardEvent } from 'react';
import { ChevronLeft, PanelsTopLeft, Plus, X } from 'lucide-react';
import { PluginEntryIcon } from './PluginEntryIcon';
import { emptyUiContext, uiToken } from '@/lib/pluginUiRegistry';
import { MobileSurfaceVisible } from '@/mobile/ui/MobileSurfaceVisible';
import { PluginPageContent } from './PluginSlot';
import type { usePluginWorkspace } from './pluginWorkspace';
import { stopPluginNavigationKey } from './usePluginWorkbench';

type Workspace = ReturnType<typeof usePluginWorkspace>;
interface Props {
  workspace: Workspace;
  /** 手机没有常驻导航栏，在页签旁提供打开其它插件的入口。 */
  openWorkbench?: () => void;
  panelTitle?: string;
}

/** 各页共用一条宿主标题栏。只把插件自己的页面交给渲染器，不能从来源页继承目标。 */
export function PluginWorkspaceTabs({ workspace, openWorkbench, panelTitle }: Props) {
  const { tabs, selected, select, hide, close } = workspace;
  const mobile = !!openWorkbench;
  const active = selected && uiToken(selected);
  const previous = useRef(active);
  const shown = active ?? (mobile ? previous.current : undefined);
  const id = useId();
  const list = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    if (active) previous.current = active;
    const tab = list.current?.querySelector<HTMLElement>('[aria-selected=true]');
    if (!active || !tab || document.querySelector('[data-plugin-host-prompt], [role="alertdialog"]')) return;
    tab.focus({ preventScroll: true });
    tab.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }, [active]);

  function navigate(event: KeyboardEvent, index: number) {
    if (event.nativeEvent.isComposing || event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
    const { key } = event;
    if (key === 'Delete' && !event.repeat) {
      event.preventDefault();
      close(uiToken(tabs[index]));
      return;
    }
    const next = key === 'ArrowRight' ? (index + 1) % tabs.length
      : key === 'ArrowLeft' ? (index + tabs.length - 1) % tabs.length
      : key === 'Home' ? 0 : key === 'End' ? tabs.length - 1 : undefined;
    if (next === undefined) return;
    event.preventDefault();
    select(uiToken(tabs[next]));
  }

  if (!tabs.length) return null;
  return (
    <>
      <div data-plugin-ui-inline role="group" aria-label={panelTitle ?? '插件工作区'}
        className="flex shrink-0 items-center gap-1 border-b border-edge-subtle bg-surface px-2 py-1.5 text-meta text-fg"
        onKeyDown={stopPluginNavigationKey}>
        {!panelTitle && <button type="button" aria-label="返回主界面" title="返回主界面，保留已打开的标签页"
          aria-pressed={!mobile ? !selected : undefined}
          className="hit-area pressable focus-ring flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-2 text-fg-secondary hover:bg-fill-soft aria-pressed:bg-fill"
          onClick={hide}>
          {mobile ? <ChevronLeft size={20} aria-hidden /> : <><PanelsTopLeft size={15} aria-hidden />主界面</>}
        </button>}
        <div ref={list} role="tablist" aria-label={(panelTitle ?? '工作区') + '标签页'}
          className="flex min-w-0 flex-1 gap-1 overflow-x-auto overscroll-contain [scrollbar-width:none]">
          {tabs.map((entry, index) => {
            const token = uiToken(entry);
            const title = `${entry.contribution.label} · ${entry.pluginName}（${entry.pluginId}）`;
            return (
              <button key={token} role="tab" type="button" title={title} aria-label={title}
                id={id + '-tab-' + index} aria-controls={id + '-panel-' + index}
                aria-selected={active === token} tabIndex={active === token || (!active && index === 0) ? 0 : -1}
                className="pressable focus-ring flex max-w-full shrink-0 items-center gap-1.5 rounded-lg px-2.5 py-1 text-left text-fg-secondary hover:bg-fill-soft aria-selected:bg-fill aria-selected:text-fg"
                onClick={() => select(token)} onKeyDown={(event) => navigate(event, index)}>
                <PluginEntryIcon entry={entry} size={14} className="shrink-0" />
                <span className="min-w-0 max-w-48">
                  <bdi className="block truncate font-medium">{entry.contribution.label}</bdi>
                  <bdi className="block truncate text-caption text-fg-secondary">{entry.pluginName}</bdi>
                </span>
              </button>
            );
          })}
        </div>
        {openWorkbench && (
          <button type="button" aria-label="打开其他插件" aria-haspopup="dialog"
            className="pressable focus-ring grid h-11 w-11 shrink-0 place-items-center rounded-lg text-fg-secondary active:bg-fill"
            onClick={openWorkbench}><Plus size={18} aria-hidden /></button>
        )}
        {selected && (
          <button type="button" aria-label={`关闭标签页 · ${selected.contribution.label}`} title="关闭当前标签页"
            className="hit-area pressable focus-ring grid h-8 w-8 shrink-0 place-items-center rounded-lg text-fg-secondary hover:bg-fill-soft active:bg-fill"
            onClick={() => close(uiToken(selected))}><X size={16} aria-hidden /></button>
        )}
      </div>
      {panelTitle && !selected && (
        <p role="status" className="p-4 text-meta text-fg-secondary">当前面板已失效，请选择其它标签页。</p>
      )}
      {tabs.map((entry, index) => {
        const token = uiToken(entry);
        return (
          <div key={token} data-plugin-ui-inline role="tabpanel" id={id + '-panel-' + index}
            aria-labelledby={id + '-tab-' + index} hidden={shown !== token}
            className="min-h-0 min-w-0 flex-1 overflow-auto overscroll-contain p-4 text-fg wrap-anywhere [--plugin-viewport:100%] [&_input]:scroll-my-2 [&_textarea]:scroll-my-2"
            onKeyDown={stopPluginNavigationKey}>
            <MobileSurfaceVisible.Provider value={active === token}>
              <Suspense fallback={<span role="status" className="text-body text-fg-secondary">正在打开标签页…</span>}>
                <PluginPageContent page={{ entry, context: emptyUiContext, parents: [] }} active={active === token} />
              </Suspense>
            </MobileSurfaceVisible.Provider>
          </div>
        );
      })}
    </>
  );
}
