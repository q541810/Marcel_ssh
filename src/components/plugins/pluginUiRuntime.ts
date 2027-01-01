import { createContext, useContext, useMemo } from 'react';
import { buildUiRegistry, isLayoutSlot, slotContext } from '@/lib/pluginUiRegistry';
import type { UiContext, UiEntry, UiRegistration } from '@/lib/pluginUi';
import type { HostOperation, PluginHost } from '@/lib/pluginHost';
import type { ServiceOperation } from '@/lib/pluginServices';
import type { PluginControls } from '@/components/settings/PluginDialog';

export interface PluginPage {
  entry: UiRegistration;
  context: UiContext;
  parents: readonly UiRegistration[];
  /** 仅宿主私有。不能放入 context，不能继承给子位置或其他入口。 */
  host?: PluginHost;
  /** 不提供宿主动作的消息卡片，也能按对话隔离选择。绝不携带宿主动作。 */
  choiceTarget?: ChoiceTarget;
}

export type ChoiceTarget = Pick<PluginHost, 'key' | 'scopeId' | 'choiceScope' | 'signal'>;

export const emptyRegistry = buildUiRegistry([], '');

export interface HostQuestion {
  entry: UiRegistration;
  operation: HostOperation | ServiceOperation;
  input: string;
  target?: string;
  reason?: string;
  /** 由宿主提供。对话或会话切换时，记住的选择随该目标释放。 */
  grant?: { remember: boolean; permissionOnly: boolean };
  shareMetrics?: boolean;
  options?: { label: string; value: string }[];
  /** 只在宿主内选本次请求的目标。选完仍要按实际目标重新展示并确认操作。 */
  pickTarget?: boolean;
  /** 只有主动申请模型的确认层能批复本次运行的次数。 */
  modelBudget?: boolean;
}

export interface HostNotice { plugin: string; text: string }
export interface PromptApi {
  ask: (question: HostQuestion, signal: AbortSignal) => Promise<string | undefined>;
  notify: (notice: HostNotice) => void;
}

export const HostPrompts = createContext<PromptApi | null>(null);
export const HostPromptVisible = createContext(false);

export function hostPreview(text: string) {
  // 保留换行和缩进，明确标出可能改变显示顺序的字符。
  return text.replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g,
    (char) => '\\u' + char.charCodeAt(0).toString(16).padStart(4, '0'));
}

const lifetimes = new WeakMap<AbortSignal, number>();
let nextLifetime = 0;
/** 即使从同一个路径离开再立即返回，也不能拿旧表单操作刚重连的目标。 */
export function hostKey(host?: ChoiceTarget) {
  if (!host) return '';
  const { signal } = host;
  if (signal && !lifetimes.has(signal)) lifetimes.set(signal, ++nextLifetime);
  return JSON.stringify([host.key, signal && lifetimes.get(signal)]);
}

interface PluginRuntime {
  registry: typeof emptyRegistry;
  /** 只有无关组件变化时，普通入口的只读频道继续使用原快照。 */
  channelRegistry?: typeof emptyRegistry;
  /** 异步脚本回包还要核对当前注册快照，刷新期间不得写回。 */
  componentLive?: (snapshot: typeof emptyRegistry) => boolean;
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
