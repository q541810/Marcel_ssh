import { ChevronRight } from 'lucide-react';
import { PluginEntryIcon } from '@/components/plugins/PluginEntryIcon';
import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { stopPluginNavigationKey } from '@/components/plugins/usePluginWorkbench';
import { pluginSettingsGroup } from '@/lib/settingsCatalog';

/** 沿用宿主的独立页面和返回路径。打开插件不提交或销毁尚未保存的应用设置。 */
export function PluginSettingsCategories({ mobile = false, query = '', showEmpty }: {
  mobile?: boolean; query?: string; showEmpty?: boolean;
}) {
  const group = pluginSettingsGroup(usePluginEntries('settings.category'), query);
  if (!group.pages.length) return showEmpty
    ? <div className="py-12 text-center text-fg-tertiary">未找到匹配的设置项</div> : null;
  return (
    <section data-plugin-ui-inline aria-label={group.title} onKeyDown={stopPluginNavigationKey}
      className={mobile ? 'mt-6 flex flex-col gap-2' : 'mt-3 space-y-1'}>
      <h3 className={mobile ? 'px-4 text-meta text-fg-tertiary' : 'px-3 py-1 text-caption font-medium text-fg-tertiary'}>
        {group.title}
      </h3>
      <div className={mobile ? 'divide-y divide-edge-subtle overflow-hidden rounded-xl bg-surface-raised' : 'space-y-1'}>
        {group.pages.map((entry) => (
          <button type="button" key={entry.id} onClick={entry.open} aria-haspopup="dialog"
            title={entry.label + ' · ' + entry.pluginName + ' · ' + entry.pluginId}
            className={`pressable focus-ring flex w-full items-center gap-3 text-left text-body text-fg ${mobile
              ? 'min-h-12 px-4 py-3 active:bg-state-mid'
              : 'rounded-lg px-3 py-1.5 hover:bg-fill-soft'}`}>
            <PluginEntryIcon entry={entry} size={mobile ? 17 : 16} className="shrink-0 text-fg-secondary" />
            <span className="min-w-0 flex-1">
              <bdi className="block truncate font-medium">{entry.label}</bdi>
              <bdi className="block truncate text-meta text-fg-secondary">{entry.pluginName} · {entry.pluginId}</bdi>
            </span>
            <ChevronRight size={16} aria-hidden className="shrink-0 text-fg-tertiary" />
          </button>
        ))}
      </div>
    </section>
  );
}
