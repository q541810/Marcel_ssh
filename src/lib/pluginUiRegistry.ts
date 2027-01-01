import { activePluginShortcuts, formatPluginShortcut } from './pluginUiShortcuts';
import type { UiContext, UiEntry, UiNode, UiRegistration } from './pluginUi';
import slots from './pluginUiSlots.json';

type Slots = typeof slots;
export type LayoutSlot = {
  [K in keyof Slots]: Slots[K] extends { layout: boolean } ? K : never;
}[keyof Slots];
const layouts = new Set(Object.keys(slots).filter((key) => 'layout' in slots[key as keyof Slots]));
export const isLayoutSlot = (name: string): name is LayoutSlot => layouts.has(name);

export const emptyUiContext: UiContext = Object.freeze({});
const noEntries: readonly UiRegistration[] = [];

/** 位置只发布约定字段。新增 JSX 属性或父页面表单字段不会直接变成插件输入。 */
export function slotContext(slot: string, source?: UiContext): UiContext {
  if (!source) return emptyUiContext;
  const fields: Record<string, string | number | boolean> = {};
  if (slot === 'agent.model.label' && typeof source.model === 'string') fields.model = source.model;
  if (slot.startsWith('agent.message.') && typeof source.role === 'string') fields.role = source.role;
  if (slot.startsWith('agent.tool.') && typeof source.tool === 'string') fields.tool = source.tool;
  if (slot === 'agent.card' && typeof source.cardType === 'string') {
    fields.cardType = source.cardType;
    if (typeof source.cardRef === 'string') fields.cardRef = source.cardRef;
  }
  if (slot.startsWith('files.')) {
    if (typeof source.extension === 'string') fields.extension = source.extension;
    if (typeof source.isDirectory === 'boolean') fields.isDirectory = source.isDirectory;
    if (typeof source.size === 'number' && Number.isFinite(source.size)) fields.size = source.size;
  }
  return Object.freeze(fields);
}

export const uiId = (entry: UiRegistration) => entry.pluginId + ':' + entry.contribution.id;
export const uiToken = (entry: UiRegistration) => uiId(entry) + ':' + entry.revision;
export const hasPage = ({ contribution }: UiRegistration) => !!(contribution.view || contribution.web);

function priority(entry: UiRegistration) {
  return entry.contribution.order ?? 0;
}

function compare(a: UiRegistration, b: UiRegistration) {
  const lexical = (x: string, y: string) => x === y ? 0 : x < y ? -1 : 1;
  return priority(a) - priority(b) || lexical(a.pluginId, b.pluginId) ||
    lexical(a.contribution.id, b.contribution.id);
}

/** 宿主快照已经按平台、运行状态、权限和修订过滤。排序、替换和快捷键共用这一份。 */
export function buildUiRegistry(snapshot: readonly UiRegistration[], platform: string) {
  const slots = new Map<string, UiRegistration[]>();
  const byToken = new Map<string, UiRegistration>();
  const all = snapshot.filter(({ contribution }) =>
    !contribution.platforms || contribution.platforms.includes(platform)).sort(compare);
  const keys = activePluginShortcuts(all, platform);
  for (const entry of all) {
    const name = entry.contribution.slot;
    const entries = slots.get(name);
    if (entries) entries.push(entry);
    else slots.set(name, [entry]);
    byToken.set(uiToken(entry), entry);
  }
  return {
    all, byToken,
    find(slot: string, key?: string): readonly UiRegistration[] {
      const candidates = slots.get(slot);
      if (!candidates) return noEntries;
      // 宿主将 agent.card 声明的 key 绑定到插件标识、安装修订及卡片类型。
      // 禁止无键通配或其他插件借同名类型接管历史。
      if (slot === 'agent.card') {
        return candidates.filter(({ pluginId, contribution, cardRenderer }) =>
          !!contribution.key && !!cardRenderer && pluginId + ':' + contribution.key + ':' + cardRenderer === key);
      }
      return candidates.filter(({ contribution }) =>
        contribution.key === undefined || contribution.key === key);
    },
    entry(item: UiRegistration, context: UiContext, open: () => void): UiEntry {
      const { shortcut, label } = item.contribution;
      const shortcutLabel = shortcut && keys.get(shortcut) === item
        ? formatPluginShortcut(shortcut, platform) : undefined;
      return { ...item, id: uiId(item), label, context, open, shortcutLabel };
    },
  };
}
export type UiRegistry = ReturnType<typeof buildUiRegistry>;

/** 页面跳转只能打开同一安装修订的另一个独立入口。不能绕过父入口直达子插件。 */
export function ownPluginPage(registry: UiRegistry, entry: UiRegistration, id: string) {
  const target = registry.byToken.get(entry.pluginId + ':' + id + ':' + entry.revision);
  return target && target.pluginId === entry.pluginId && target.contribution.id === id &&
    target.contribution.id !== entry.contribution.id && !target.contribution.slot.startsWith('plugin:') &&
    target.revision === entry.revision && hasPage(target) ? target : undefined;
}

export function sameUiRegistry(a: UiRegistry, b: UiRegistry) {
  return a.all.length === b.all.length && a.all.every((item, i) => uiToken(item) === uiToken(b.all[i]));
}

/** 同优先级由稳定标识决定，避免安装顺序、扫描顺序和设备差异改变结果。 */
export function composeUi<T extends UiRegistration>(sorted: readonly T[]) {
  const additions: T[] = [];
  const wraps: T[] = [];
  let replacement: T | undefined;
  for (const entry of sorted) {
    switch (entry.contribution.mode) {
      case 'replace':
        if (!replacement || priority(entry) > priority(replacement)) replacement = entry;
        break;
      case 'wrap':
        wraps.push(entry);
        break;
      default:
        additions.push(entry);
    }
  }
  return { replacement, wraps, additions };
}

/** 预先决定子位置归属，渲染为纯函数。环和菱形依赖中的同一入口只挂一次。
 * 一个根最多展开当前已授权的入口数，避免两个插件相互注册造成指数放大。 */
export function planUiChildren(
  registry: UiRegistry,
  root: UiRegistration,
  node: UiNode,
  ancestors: readonly UiRegistration[],
) {
  const edges = new Map<UiRegistration, Map<string, UiRegistration[]>>();
  const visited = new Set([uiToken(root), ...ancestors.map(uiToken)]);
  const queue = [{ entry: root, node }];
  for (const item of queue) {
    const owner = item.entry;
    const collected = new Map<string, UiRegistration[]>();
    function walk(tree: UiNode) {
      if (tree.kind === 'row' || tree.kind === 'stack') tree.children.forEach(walk);
      if (tree.kind !== 'slot') return;
      const children: UiRegistration[] = [];
      const name = 'plugin:' + owner.pluginId + ':' + tree.id;
      for (const child of registry.find(name)) {
        if (visited.has(uiToken(child))) continue;
        visited.add(uiToken(child));
        children.push(child);
        if (child.contribution.inline) queue.push({ entry: child, node: child.contribution.inline });
      }
      collected.set(tree.id, children);
    }
    walk(item.node);
    if (collected.size) edges.set(owner, collected);
  }
  return edges;
}

export function uiHasOutput(node: UiNode): boolean {
  if (node.kind === 'row' || node.kind === 'stack') return node.children.some(uiHasOutput);
  if (node.kind === 'list' || node.kind === 'tree' || node.kind === 'table' || node.kind === 'chart') {
    return !node.data && !node.channel && node.from !== 'source';
  }
  return node.kind === 'output';
}
