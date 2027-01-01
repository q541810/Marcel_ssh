import { useContext, useMemo, useSyncExternalStore } from 'react';
import { AgentPluginContext } from '@/components/agent/agentPluginContext';
import { MessageJumpContext } from '@/components/agent/messageJumpContext';
import type { UiNode, UiRegistration, UiValues } from '@/lib/pluginUi';
import { uiToken, type UiRegistry } from '@/lib/pluginUiRegistry';
import { hostKey, type ChoiceTarget } from './pluginUiRuntime';
import { inspectView } from './pluginViewModel';

/** 工具与插件卡片没有宿主按钮，仅沿用当前主对话的寿命。历史预览、子对话不继承。 */
export function useConversationChoiceTarget(slot: string): ChoiceTarget | undefined {
  const agent = useContext(AgentPluginContext);
  const live = useContext(MessageJumpContext);
  if (!agent || agent.input.signal?.aborted) return;
  if (slot !== 'agent.empty' &&
      (!(slot === 'agent.card' || slot.startsWith('agent.tool.')) ||
       !live || live.conversationId !== agent.conversationId)) return;
  const { key, signal, scopeId, choiceScope } = agent.input;
  return { key, signal, scopeId, choiceScope };
}

function domain(slot: string) {
  if (slot.startsWith('app.') || slot.startsWith('settings.')) return 'window';
  if (slot.startsWith('plugin:')) return slot;
  return slot.split('.')[0];
}

type Selection = string | boolean;
interface Choice {
  value: Selection;
  revision: number;
}

// 只存明确标明共享的用户输入，不缓存表单快照、原文、脚本状态或操作结果。
type Groups = Map<string, ReturnType<typeof createGroup>>;
const snapshots = new WeakMap<UiRegistry, Groups>();
let sequence = 0;

/** 与消息临时缓存一样，只淘汰离开页面后的旧数据，绝不截断正在编辑的字段。 */
const scheduled = new WeakSet<Groups>();
function pruneIdle(groups: Groups) {
  if (scheduled.has(groups)) return;
  scheduled.add(groups);
  queueMicrotask(() => {
    scheduled.delete(groups);
    let count = 0, chars = 0;
    for (const [key, group] of Array.from(groups).reverse()) {
      if (group.listeners.size) continue;
      let size = 0;
      for (const field of group.options.values()) {
        if (typeof field.value === 'string') size += field.value.length;
      }
      if (++count > 64 || chars + size > 2 * 1024 * 1024) groups.delete(key);
      else chars += size;
    }
  });
}

/** 只迁移授权入口完全不变的插件。换包或撤权即使随后恢复，也不能复活旧输入。 */
export function refreshChoices(previous: UiRegistry, next?: UiRegistry) {
  const groups = snapshots.get(previous);
  if (!groups || previous === next) return;
  const changed = new Set<string>();
  for (const item of previous.all) {
    if (!next?.byToken.has(uiToken(item))) changed.add(item.pluginId);
  }
  for (const item of next?.all ?? []) {
    if (!previous.byToken.has(uiToken(item))) changed.add(item.pluginId);
  }
  const keep: Groups = new Map();
  for (const [key, group] of groups) {
    if (group.owners.some((id) => changed.has(id))) {
      group.valid = false;
      group.options.clear();
    } else keep.set(key, group);
  }
  if (next) snapshots.set(next, keep);
}

function createGroup(registry: UiRegistry, entry: UiRegistration, parents: readonly UiRegistration[]) {
  const options = new Map<string, Choice>();
  const listeners = new Set<() => void>();
  for (const item of registry.all) {
    if (item.pluginId !== entry.pluginId || item.revision !== entry.revision ||
        domain(item.contribution.slot) !== domain(entry.contribution.slot)) continue;
    for (const root of [item.contribution.inline, item.contribution.view]) {
      if (!root) continue;
      const { defaults, sharedFields } = inspectView(root);
      for (const [id, name] of sharedFields) {
        options.set(name, { value: defaults[id], revision: ++sequence });
      }
    }
  }
  return {
    options, listeners, valid: true,
    owners: [entry.pluginId, ...parents.map((p) => p.pluginId)],
    change(updates: Map<string, Selection>) {
      let changed = false;
      for (const [name, value] of updates) {
        const previous = options.get(name);
        if (!previous || previous.value === value) continue;
        options.set(name, { value, revision: ++sequence });
        changed = true;
      }
      if (changed) listeners.forEach((listener) => listener());
    },
  };
}

function bind(registry: UiRegistry, entry: UiRegistration, parents: readonly UiRegistration[],
  node?: UiNode, target?: ChoiceTarget) {
  if (!node || target?.signal?.aborted) return;
  const { defaults, sharedFields, displays } = inspectView(node);
  if (!sharedFields.size && !displays.size) return;
  if (!registry.byToken.has(uiToken(entry)) || parents.some((p) => !registry.byToken.has(uiToken(p)))) return;
  const area = domain((parents[0] ?? entry).contribution.slot);
  if (area !== 'window' && !target) return;
  // 手机切到终端再返回时，动作的 signal 会重建。只按同一连接代次恢复表单，
  // 新动作始终使用当前 signal。文件目标另按路径和选择寿命隔离。
  const identity = area === 'agent' ? target?.choiceScope ??
    hostKey(target?.scopeId ? { key: target.scopeId, signal: target.signal } : target)
    : area === 'files' ? hostKey(target) : target?.key;
  const key = JSON.stringify([entry.pluginId, entry.revision, area, identity,
    domain(entry.contribution.slot), ...parents.map(uiToken)]);
  const groups: Groups = snapshots.get(registry) ?? new Map();
  snapshots.set(registry, groups);
  const group = groups.get(key) ?? createGroup(registry, entry, parents);
  groups.set(key, group);

  function version(displaysToo = false) {
    let stamp = 0;
    for (const name of sharedFields.values()) stamp = Math.max(stamp, group.options.get(name)?.revision ?? 0);
    if (displaysToo) {
      for (const name of displays) stamp = Math.max(stamp, group.options.get(name)?.revision ?? 0);
    }
    return stamp;
  }
  return {
    subscribe(listener: () => void) {
      group.listeners.add(listener);
      groups.delete(key);
      groups.set(key, group);
      return () => {
        group.listeners.delete(listener);
        if (!group.listeners.size) pruneIdle(groups);
      };
    },
    read: () => version(true),
    snapshot() {
      const values: UiValues = Object.create(null);
      for (const [id, name] of sharedFields) values[id] = group.options.get(name)?.value ?? defaults[id];
      const revision = version();
      const current = () => group.valid && !target?.signal?.aborted && revision === version();
      return {
        values, revision, current,
        display: (name: string) => group.options.get(name)?.value,
        choose(control: Extract<UiNode, { kind: 'select' | 'toggle' | 'input' }>, value: Selection) {
          if (!control.shared || !current() || sharedFields.get(control.id) !== control.shared) return;
          if (control.kind === 'toggle' ? typeof value !== 'boolean' : typeof value !== 'string') return;
          if (control.kind === 'select' && !control.options.includes(String(value))) return;
          group.change(new Map([[control.shared, value]]));
        },
        reset() {
          if (!current()) return;
          const changes = new Map<string, Selection>();
          for (const [id, name] of sharedFields) changes.set(name, defaults[id]);
          group.change(changes);
        },
      };
    },
  };
}

const idle = () => () => {};
const empty = () => 0;

export function useSharedChoices(registry: UiRegistry, entry: UiRegistration, parents: readonly UiRegistration[],
  node?: UiNode, target?: ChoiceTarget) {
  const binding = useMemo(() => bind(registry, entry, parents, node, target),
    [registry, entry, parents, node, target]);
  useSyncExternalStore(binding?.subscribe ?? idle, binding?.read ?? empty, binding?.read ?? empty);
  return binding?.snapshot();
}

export type SharedChoices = ReturnType<typeof useSharedChoices>;
