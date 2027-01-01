import { useContext, useId, useLayoutEffect, useState, type ReactNode } from 'react';
import { ChevronDown } from 'lucide-react';
import type { UiRegistration } from '@/lib/pluginUi';
import { emptyUiContext } from '@/lib/pluginUiRegistry';
import { MobileSurfaceVisible } from '@/mobile/ui/MobileSurfaceVisible';
import { PluginEntryIcon } from './PluginEntryIcon';
import { PluginUiRuntime, type PluginPage } from './pluginUiRuntime';

/** 表单、操作和上下文各归各自入口。自定义 HTML 页面要等用户打开才加载脚本。 */
export function PluginWorkspacePane({ owner, panel, active, narrow, row, children }: {
  owner: UiRegistration;
  panel: UiRegistration;
  active: boolean;
  narrow: boolean;
  row: boolean;
  children: (page: PluginPage, visible: boolean) => ReactNode;
}) {
  const { mobile, show } = useContext(PluginUiRuntime);
  const id = useId();
  const [expanded, setExpanded] = useState(false);
  useLayoutEffect(() => {
    if (!narrow) setExpanded(false);
  }, [narrow]);
  const page: PluginPage = { entry: panel, context: emptyUiContext, parents: [owner] };
  const title = panel.contribution.label + ' · ' + panel.pluginName;
  const label = (
    <>
      <PluginEntryIcon entry={panel} size={14} className="shrink-0" />
      <bdi className="min-w-0 truncate">{panel.contribution.label}</bdi>
    </>
  );
  const embedded = !mobile && !panel.contribution.web;
  const buttonWidth = row && !narrow ? 'max-w-64' : 'max-w-full';
  const launch = (
    <button type="button" title={title} aria-label={(embedded && expanded ? '收起面板 · ' : '打开面板 · ') + title}
      aria-haspopup={mobile ? 'dialog' : undefined} aria-expanded={embedded ? expanded : undefined}
      aria-controls={embedded ? id : undefined}
      className={'hit-area pressable focus-ring inline-flex w-fit min-w-0 shrink-0 items-center gap-1.5 self-start rounded-lg bg-fill px-2.5 py-1.5 text-meta font-medium text-fg hover:bg-fill-strong ' + buttonWidth}
      disabled={!active} onClick={() => embedded ? setExpanded((current) => !current) : show(page)}>
      {label}
      {embedded && <ChevronDown size={14} aria-hidden className={expanded ? 'rotate-180' : ''} />}
    </button>
  );
  if (!embedded) return launch;
  const size = row && !narrow ? 'w-80 max-w-[45%]' : 'h-60 w-full max-h-[45%]';
  const hidden = narrow && !expanded;
  const visible = active && !hidden;
  return (
    <>
      {narrow && launch}
      {/* 窗口收窄再展开时保留嵌入表单，但不可继续交互或发出申请。 */}
      <section id={id} hidden={hidden} data-plugin-pane={panel.contribution.id} aria-label={title}
        className={hidden ? undefined : 'flex min-h-0 min-w-0 flex-col rounded-xl border border-edge-subtle bg-surface ' + size}>
        {!narrow && <h3 title={title} className="flex shrink-0 items-center gap-1.5 px-3 py-2 text-meta font-medium text-fg-secondary">
          {label}
        </h3>}
        <div className={'min-h-0 flex-1 overflow-auto overscroll-contain px-3 pb-3 text-fg wrap-anywhere' + (narrow ? ' pt-3' : '')}>
          <MobileSurfaceVisible.Provider value={visible}>
            {children(page, visible)}
          </MobileSurfaceVisible.Provider>
        </div>
      </section>
    </>
  );
}
