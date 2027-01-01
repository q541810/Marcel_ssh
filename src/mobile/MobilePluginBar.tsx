import { Blocks } from 'lucide-react';
import { PluginSlot } from '@/components/plugins/PluginSlot';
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
  if (!workbench.available && !hasStatus) return null;

  return (
    <>
      <div
        data-plugin-bar
        role="group"
        aria-label="插件栏"
        className={`pointer-events-auto relative mx-auto flex min-h-8 max-w-lg items-center justify-end gap-2 bg-surface-raised text-meta text-fg shadow-sm ${
          hasStatus ? 'w-[calc(100%-2rem)] rounded-xl px-2' : 'w-fit rounded-full px-1'
        }`}
      >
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
            插件工作台
          </button>
        )}
      </div>
      <MobilePluginWorkspace openWorkbench={workbench.show} />
      {workbench.available && (
        <MobileSheet title="插件工作台" open={workbench.open} onClose={workbench.close}>
          {workbench.searchable && <PluginWorkbench groups={workbench.groups} onClose={workbench.close} mobile />}
          {workbench.open && (
            <div onKeyDown={handlePluginPageKey}>
              <PluginSlot name="app.sidebar.inline" className="divide-y divide-edge-subtle px-4 pb-3" />
            </div>
          )}
        </MobileSheet>
      )}
    </>
  );
}
