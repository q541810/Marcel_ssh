import { useMemo } from 'react';
import { Check } from 'lucide-react';
import { PluginEntryIcon } from '@/components/plugins/PluginEntryIcon';
import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { uiToken } from '@/lib/pluginUiRegistry';
import { choosePluginTheme, pluginThemeColors, usePluginTheme } from '@/stores/pluginTheme';

/** 与内置主题同页。配色由用户逐台选用，基础配色始终留在原设置里。 */
export function PluginThemeChooser() {
  const entries = usePluginEntries('app.theme');
  const active = usePluginTheme();
  const options = useMemo(() => entries.flatMap((entry) => {
    const colors = pluginThemeColors(entry);
    return colors ? [{ entry, colors, token: uiToken(entry) }] : [];
  }), [entries]);
  if (!options.length) return null;
  return (
    <section aria-label="插件配色" className="space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-body font-medium text-fg">插件配色</h3>
        {active && (
          <button type="button" onClick={() => choosePluginTheme()}
            className="focus-ring pressable hit-area rounded-lg bg-fill px-3 py-2 text-meta text-fg hover:bg-fill-strong">
            恢复原配色
          </button>
        )}
      </div>
      <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
        {options.map(({ entry, colors, token }) => (
          <button key={token} type="button" aria-pressed={active?.token === token}
            title={entry.label + ' · ' + entry.pluginName + ' · ' + entry.pluginId}
            onClick={() => choosePluginTheme(token)}
            className="focus-ring pressable flex min-w-0 items-center gap-3 rounded-xl border border-edge-subtle px-3 py-2.5 text-left text-fg hover:bg-fill-soft aria-pressed:border-edge-strong aria-pressed:bg-fill">
            <span className="grid h-9 w-9 shrink-0 place-items-center rounded-lg border border-edge"
              style={{ backgroundColor: colors.bg }}>
              <span className="rounded-md p-1" style={{ backgroundColor: colors.card, color: colors.accent }}>
                <PluginEntryIcon entry={entry} />
              </span>
            </span>
            <span className="min-w-0 flex-1">
              <bdi className="block truncate text-body font-medium">{entry.label}</bdi>
              <span className="block truncate text-meta text-fg-secondary">
                <bdi>{entry.pluginName}</bdi> · <bdi>{entry.pluginId}</bdi>
              </span>
            </span>
            {active?.token === token && <Check size={16} aria-hidden className="shrink-0" />}
          </button>
        ))}
      </div>
      <p className="text-meta text-fg-secondary">仅在本机使用。停用、修改权限或更换插件后自动恢复原配色。</p>
    </section>
  );
}
