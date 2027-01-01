import { Blocks } from 'lucide-react';
import { PluginLayoutSlot, PluginSlot } from '@/components/plugins/PluginSlot';
import { APP_NAME } from '@/lib/constants';
import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { PluginWorkbench } from '@/components/plugins/PluginWorkbench';
import { stopPluginNavigationKey, usePluginWorkbench } from '@/components/plugins/usePluginWorkbench';
import MobileSheet from './ui/MobileSheet';
import MobilePluginWorkspace from './MobilePluginWorkspace';
import { handlePluginPageKey } from './mobilePluginPage';

/** 独立于四个滑动页签，和页签一起由壳层量高，不盖住终端的辅助键或文件操作。 */
export default function MobilePluginBar() {
  const workbench = usePluginWorkbench(true);
  const hasStatus = usePluginEntries('app.status').length > 0;
  const hasHeader = usePluginEntries('app.header').length > 0;
  if (!workbench.available && !hasStatus && !hasHeader) return null;

  return (
    <>
      <div
        data-plugin-bar
        role="group"
        aria-label="插件栏"
        className={`pointer-events-auto relative mx-auto flex min-h-8 max-w-lg items-center justify-end gap-2 bg-surface-raised text-meta text-fg shadow-sm ${
          hasStatus || hasHeader ? 'w-[calc(100%-2rem)] rounded-xl px-2' : 'w-fit rounded-full px-1'
        }`}
      >
        {hasHeader && (
          <PluginLayoutSlot name="app.header" className="flex-[2]"
            bodyClassName="max-h-[var(--plugin-bar-height)] overflow-auto overscroll-contain [scrollbar-width:none]">
            <span className="truncate text-meta font-medium">{APP_NAME}</span>
          </PluginLayoutSlot>
        )}
        <PluginSlot
          name="app.status"
          className="flex max-h-[var(--plugin-bar-height)] min-w-0 flex-1 items-start gap-2 overflow-auto overscroll-contain [scrollbar-width:none] [&>*]:shrink-0"
        />
        {workbench.available && (
          <button
            type="button"
            data-plugin-ui-inline
            onKeyDown={stopPluginNavigationKey}
            onClick={workbench.show}
            aria-haspopup="dialog"
            aria-expanded={workbench.open}
            className="hit-area pressable focus-ring flex shrink-0 items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-caption font-medium active:bg-state-soft"
          >
            <Blocks size={15} aria-hidden />
            <span className={hasHeader ? 'sr-only' : undefined}>插件工作台</span>
          </button>
        )}
      </div>
      <MobilePluginWorkspace openWorkbench={workbench.show} />
      {workbench.available && (
        <MobileSheet title="插件工作台" open={workbench.open} onClose={workbench.close}>
          {workbench.open && (
            <div onKeyDown={handlePluginPageKey}>
              <PluginLayoutSlot name="app.sidebar.body" className="[&>[data-plugin-layout-toggle]]:mx-3">
                {workbench.searchable && <PluginWorkbench groups={workbench.groups} onClose={workbench.close} mobile />}
              </PluginLayoutSlot>
              <PluginSlot name="app.sidebar.inline" className="divide-y divide-edge-subtle px-4 pb-3" />
            </div>
          )}
        </MobileSheet>
      )}
    </>
  );
}
