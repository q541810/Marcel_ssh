import { createContext, useCallback, useContext, useLayoutEffect, useMemo, useRef, useState, type Dispatch } from 'react';
import { composeUi, ownPluginPage, uiToken, type LayoutSlot, type UiRegistry } from '@/lib/pluginUiRegistry';
import type { UiEntry, UiNode, UiRegistration } from '@/lib/pluginUi';
import slots from '@/lib/pluginUiSlots.json';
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

const workspaceBodySlot = 'app.workspace.body';

export interface PaneLayout {
  targets: ReadonlyMap<string, UiRegistration>;
  populated: ReadonlySet<UiNode>;
  embedded: ReadonlySet<UiNode>;
  empty: ReadonlySet<UiNode>;
}

function planPanes(entry: UiEntry, registry: UiRegistry): PaneLayout {
  const targets = new Map<string, UiRegistration>();
  const populated = new Set<UiNode>();
  const embedded = new Set<UiNode>();
  const empty = new Set<UiNode>();
  function visit(node: UiNode) {
    if (node.kind === 'row' || node.kind === 'stack') {
      node.children.forEach(visit);
      // 省略空组，但不改变原树中其它同级节点的 key。
      if (node.children.every((child) => empty.has(child))) empty.add(node);
      if (node.children.some((child) => populated.has(child))) populated.add(node);
      if (node.children.some((child) => embedded.has(child))) embedded.add(node);
    } else if (node.kind === 'pane') {
      const panel = ownPluginPage(registry, entry, node.id);
      if (!panel || !slots[workspaceBodySlot].paneSlots.includes(panel.contribution.slot)) {
        empty.add(node);
      } else {
        targets.set(node.id, panel);
        populated.add(node);
        if (!panel.contribution.web) embedded.add(node);
      }
    }
  }
  if (entry.contribution.inline) visit(entry.contribution.inline);
  return { targets, populated, embedded, empty };
}

/** 只从本次已授权快照查找同一修订的页面。不可用的面板不占位，
 * 纯面板布局在最后一项撤权时交还主区域，不能改投另一家同名面板。 */
export function useLayoutPanes(name: LayoutSlot, entries: UiEntry[]) {
  const { registry, mobile } = useContext(PluginUiRuntime);
  const container = useRef<HTMLDivElement>(null);
  const layout = useMemo(() => {
    const { replacement, wraps } = composeUi(entries);
    const panes = new Map<UiRegistration, PaneLayout>();
    let count = 0;
    if (name === workspaceBodySlot) {
      for (const entry of replacement ? [...wraps, replacement] : wraps) {
        const plan = planPanes(entry, registry);
        if (entry.contribution.inline && plan.empty.has(entry.contribution.inline)) {
          return { wraps, panes, count, replacement: undefined };
        }
        panes.set(entry, plan);
        count += plan.targets.size;
      }
    }
    return { replacement, wraps, panes, count };
  }, [entries, name, registry]);

  // 应用窗口很宽时，展开宿主侧栏也可能把主区挤窄。只观察真实工作区，
  // 不给每条消息/每块面板各建一个观察器，隐藏页签的零宽度不触发布局切换。
  const [narrow, setNarrow] = useState(false);
  useLayoutEffect(() => {
    const el = container.current;
    if (mobile || !el || !layout.count) return;
    const measure = (width: number) => {
      if (width > 0) setNarrow(width < 360 + 280 * layout.count);
    };
    measure(el.clientWidth || window.innerWidth);
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(([entry]) => { if (entry) measure(entry.contentRect.width); });
    observer.observe(el);
    return () => observer.disconnect();
  }, [layout.count, mobile]);
  return { ...layout, container, narrow: mobile || narrow };
}
