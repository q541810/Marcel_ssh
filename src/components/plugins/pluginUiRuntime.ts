import { createContext, useContext, useMemo } from 'react';
import { buildUiRegistry, slotContext } from '@/lib/pluginUiRegistry';
import type { UiContext, UiEntry, UiRegistration } from '@/lib/pluginUi';
import type { PluginControls } from '@/components/settings/PluginDialog';

export interface PluginPage {
  entry: UiRegistration;
  context: UiContext;
  parents: readonly UiRegistration[];
}

export const emptyRegistry = buildUiRegistry([], '');

interface PluginRuntime {
  registry: typeof emptyRegistry;
  mobile: boolean;
  show: (page: PluginPage) => void;
  reload: () => void;
  Picker?: PluginControls['Picker'];
}

export const PluginUiRuntime = createContext<PluginRuntime>({
  registry: emptyRegistry,
  mobile: false,
  show() {},
  reload() {},
});

/** 菜单、工具条和嵌入区域从同一快照取入口。点击只携带入口激活时的公开字段。 */
export function usePluginEntries(name: string, slotKey?: string, context?: UiContext): UiEntry[] {
  const { registry, show } = useContext(PluginUiRuntime);
  return useMemo(() => {
    const safe = slotContext(name, context);
    return registry.find(name, slotKey).map((item) => registry.entry(item, safe,
      () => show({ entry: item, context: safe, parents: [] })));
  }, [registry, show, name, slotKey, context]);
}
