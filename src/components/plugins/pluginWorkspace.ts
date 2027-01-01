import { createContext, useCallback, useContext, useState, type Dispatch } from 'react';
import { uiToken, type UiRegistry } from '@/lib/pluginUiRegistry';
import { PluginUiRuntime, usePluginEntries } from './pluginUiRuntime';

export const workspaceTabSlot = 'app.workspace.tab';
export const rightPanelSlot = 'app.panel.right';
export const bottomPanelSlot = 'app.panel.bottom';
type Area = typeof workspaceTabSlot | typeof rightPanelSlot | typeof bottomPanelSlot;
type Tabs = { tokens: string[]; active?: string };
type Change =
  | { type: 'open' | 'close' | 'select'; token: string }
  | { type: 'hide' }
  | { type: 'prune'; registry: UiRegistry };

type Workspace = Record<Area, Tabs>;
type WorkspaceChange = Change & { area?: Area };
export const emptyTabs: Workspace = {
  [workspaceTabSlot]: { tokens: [] },
  [rightPanelSlot]: { tokens: [] },
  [bottomPanelSlot]: { tokens: [] },
};
export const PluginWorkspace = createContext<[Workspace, Dispatch<WorkspaceChange>]>([emptyTabs, () => {}]);

export function workspaceReducer(state: Workspace, change: WorkspaceChange): Workspace {
  let next = state;
  const areas = change.type === 'prune'
    ? Object.keys(state) as Area[] : [change.area ?? workspaceTabSlot];
  for (const area of areas) {
    const tabs = tabsReducer(state[area], change);
    if (tabs !== state[area]) next = { ...next, [area]: tabs };
  }
  return next;
}

/** 标签只记录本次打开的入口和修订。表单留在各自的页面，不落盘、不同步。 */
function tabsReducer(state: Tabs, change: Change): Tabs {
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

export function usePluginWorkspace(area: Area = workspaceTabSlot) {
  const { registry } = useContext(PluginUiRuntime);
  const [workspace, dispatch] = useContext(PluginWorkspace);
  const { tokens, active } = workspace[area];
  const tabs = tokens.flatMap((token) => registry.byToken.get(token) ?? []);
  return {
    tabs,
    selected: tabs.find((tab) => uiToken(tab) === active),
    select: (token: string) => dispatch({ type: 'select', token, area }),
    close: (token: string) => dispatch({ type: 'close', token, area }),
    hide: () => dispatch({ type: 'hide', area }),
  };
}

/** 宿主明确跳到某个终端、文件或对话时，不能停在替代内容上。
 * 只收起工作区标签，保留表单和仍展示原生内容的包裹。 */
export function useHostWorkspace() {
  const [, dispatch] = useContext(PluginWorkspace);
  const replaced = usePluginEntries('app.workspace.body').some((item) => item.contribution.mode === 'replace');
  const [reveal, setReveal] = useState(0);
  const showHost = useCallback((body = true) => {
    dispatch({ type: 'hide' });
    if (body && replaced) setReveal((previous) => previous + 1);
  }, [dispatch, replaced]);
  return { reveal, showHost };
}
