import type { UiComponentNode, UiNode, UiRegistration } from '@/lib/pluginUi';
import { resolveComponent, uiToken, type UiRegistry } from '@/lib/pluginUiRegistry';

type Binding = NonNullable<ReturnType<typeof resolveComponent>>;
export interface ComponentPlan extends Binding {
  children: Map<UiComponentNode, ComponentPlan>;
}

/** 安装校验之外的渲染边界。局部替换沿用声明方的模板和组件选择，不继承其宿主能力。 */
export function componentNodeAllowed(node: UiNode, displayOnly: boolean, definition: boolean) {
  switch (node.kind) {
    case 'row': case 'stack': case 'title': case 'text': case 'code': case 'badge': case 'progress':
      return true;
    case 'component': return !definition || node.store === undefined;
    case 'list': case 'table': case 'tree': case 'chart':
      return node.from === undefined && node.channel === undefined && !('field' in node) &&
        !('selectKey' in node) && (definition || !!node.data);
    case 'input': case 'select': case 'toggle': return !displayOnly && !node.shared;
    case 'emit': case 'outlet': case 'reset': return !displayOnly;
    default: return false;
  }
}

/** 每次引用各有独立实例。只在当前祖先链内判环；预先分配整棵树的展开预算，
 * 不在 React 渲染期间计数，避免重绘和 StrictMode 改变结果。 */
export function planComponents(registry: UiRegistry, caller: UiRegistration, root: UiNode) {
  // 先安排同层引用，再展开下一层，避免一个异常分支挤掉所有相邻组件。
  const tree = new Map<UiComponentNode, ComponentPlan>();
  const queue = [{ owner: caller, children: tree, ancestors: [] as string[], refs: inspect([root]).refs }];
  const costs = new Map<UiRegistration, ReturnType<typeof inspect>>();
  let remaining = 4096;
  for (const { owner, children, ancestors, refs } of queue) {
    if (ancestors.length >= 64 || !remaining) continue;
    for (const node of refs) {
      const binding = resolveComponent(registry, owner, node);
      if (!binding) continue;
      const { definition } = binding;
      const key = uiToken(definition);
      if (ancestors.includes(key)) continue;
      const { view, narrow, web } = definition.contribution;
      if (!!view === !!web || web?.actions?.length || (narrow && !view)) continue;
      let shape = costs.get(definition);
      if (!shape) {
        shape = inspect(view ? narrow ? [view, narrow] : [view] : []);
        // 沿用 HTML 的节点和层级预算。独立 Worker 和 iframe 比普通文字占用更多资源。
        if (web) shape.cost = web.script ? 128 : 8;
        costs.set(definition, shape);
      }
      if (shape.cost > remaining) continue;
      remaining -= shape.cost;
      const nested = new Map<UiComponentNode, ComponentPlan>();
      children.set(node, { ...binding, children: nested });
      if (shape.refs.length) queue.push({ owner: definition, children: nested,
        ancestors: [...ancestors, key], refs: shape.refs });
    }
  }
  return tree;
}

function inspect(roots: UiNode[]) {
  let cost = 0;
  const refs: UiComponentNode[] = [];
  function visit(node: UiNode) {
    cost++;
    if (node.kind === 'row' || node.kind === 'stack') node.children.forEach(visit);
    if (node.kind === 'component' || node.kind === 'outlet') {
      if (node.kind === 'component') {
        refs.push(node);
        // slots 和 fallback 属于调用方；定义内部的新引用才改用提供方的绑定。
        if (node.slots) Object.values(node.slots).forEach(visit);
      }
      if (node.fallback) visit(node.fallback);
    }
  }
  roots.forEach(visit);
  return { cost, refs };
}
