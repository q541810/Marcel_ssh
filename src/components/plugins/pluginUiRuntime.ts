import { createContext, useContext, useMemo } from 'react';
import { buildUiRegistry, isLayoutSlot, slotContext } from '@/lib/pluginUiRegistry';
import type { UiContext, UiEntry, UiRegistration } from '@/lib/pluginUi';
import type { HostOperation, PluginHost } from '@/lib/pluginHost';
import type { PluginControls } from '@/components/settings/PluginDialog';

export interface PluginPage {
  entry: UiRegistration;
  context: UiContext;
  parents: readonly UiRegistration[];
  /** 仅宿主私有。不能放入 context，不能继承给子位置或其他入口。 */
  host?: PluginHost;
}

export const emptyRegistry = buildUiRegistry([], '');

export interface HostQuestion {
  entry: UiRegistration;
  operation: HostOperation;
  input: string;
  target?: string;
  reason?: string;
  /** 由宿主提供。对话或会话切换时，记住的选择随该目标释放。 */
  grant?: { remember: boolean; permissionOnly: boolean };
  shareMetrics?: boolean;
  options?: { label: string; value: string }[];
}

export interface HostNotice { plugin: string; text: string }
export interface PromptApi {
  ask: (question: HostQuestion, signal: AbortSignal) => Promise<string | undefined>;
  notify: (notice: HostNotice) => void;
}

export const HostPrompts = createContext<PromptApi | null>(null);

const lifetimes = new WeakMap<AbortSignal, number>();
let nextLifetime = 0;
/** 即使从同一个路径离开再立即返回，也不能拿旧表单操作刚重连的目标。 */
export function hostKey(host?: PluginHost) {
  if (!host) return '';
  const { signal } = host;
  if (signal && !lifetimes.has(signal)) lifetimes.set(signal, ++nextLifetime);
  return JSON.stringify([host.key, signal && lifetimes.get(signal)]);
}

interface PluginRuntime {
  registry: typeof emptyRegistry;
  mobile: boolean;
  show: (page: PluginPage) => void;
  reload: () => void;
  Picker?: PluginControls['Picker'];
  builtinLayout?: boolean;
  setBuiltinLayout?: (enabled: boolean) => void;
}

export const PluginUiRuntime = createContext<PluginRuntime>({
  registry: emptyRegistry,
  mobile: false,
  show() {},
  reload() {},
});

/** 菜单、工具条和嵌入区域从同一快照取入口。点击只携带入口激活时的公开字段。 */
export function usePluginEntries(name: string, slotKey?: string, context?: UiContext, host?: PluginHost): UiEntry[] {
  const { registry, show, builtinLayout } = useContext(PluginUiRuntime);
  return useMemo(() => {
    if (builtinLayout && isLayoutSlot(name)) return [];
    const safe = slotContext(name, context);
    return registry.find(name, slotKey).map((item) => registry.entry(item, safe,
      () => show({ entry: item, context: safe, parents: [], host })));
  }, [registry, show, name, slotKey, context, host, builtinLayout]);
}
