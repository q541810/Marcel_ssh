import { createContext, useContext, type Dispatch } from 'react';
import { uiToken, type UiRegistry } from '@/lib/pluginUiRegistry';
import { PluginUiRuntime } from './pluginUiRuntime';

export const workspaceTabSlot = 'app.workspace.tab';
type Tabs = { tokens: string[]; active?: string };
type Change =
  | { type: 'open' | 'close' | 'select'; token: string }
  | { type: 'hide' }
  | { type: 'prune'; registry: UiRegistry };

export const emptyTabs: Tabs = { tokens: [] };
export const PluginWorkspace = createContext<[Tabs, Dispatch<Change>]>([emptyTabs, () => {}]);

/** 标签只记录本次打开的入口和修订。表单留在各自的页面，不落盘、不同步。 */
export function workspaceReducer(state: Tabs, change: Change): Tabs {
  const { tokens, active } = state;
  if (change.type === 'prune') {
    const kept = tokens.filter((token) => change.registry.byToken.has(token));
    if (kept.length === tokens.length) return state;
    // 失效时回到宿主，不能擅自激活另一家插件。
    return { tokens: kept, active: active && kept.includes(active) ? active : undefined };
  }
  if (change.type === 'hide') return active ? { tokens } : state;
  const { token } = change;
  const index = tokens.indexOf(token);
  if (change.type === 'open' && index < 0) return { tokens: [...tokens, token], active: token };
  if (index < 0) return state;
  if (change.type === 'close') {
    const kept = tokens.filter((item) => item !== token);
    return { tokens: kept, active: active === token ? kept[index] ?? kept[index - 1] : active };
  }
  return active === token ? state : { tokens, active: token };
}

export function usePluginWorkspace() {
  const { registry } = useContext(PluginUiRuntime);
  const [{ tokens, active }, dispatch] = useContext(PluginWorkspace);
  const tabs = tokens.flatMap((token) => registry.byToken.get(token) ?? []);
  return {
    tabs,
    selected: tabs.find((tab) => uiToken(tab) === active),
    select: (token: string) => dispatch({ type: 'select', token }),
    close: (token: string) => dispatch({ type: 'close', token }),
    hide: () => dispatch({ type: 'hide' }),
  };
}
