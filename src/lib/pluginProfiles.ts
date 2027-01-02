import { invoke } from '@tauri-apps/api/core';
import { findChannel, findModel, isPluginChannel } from './llmRegistry';
import {
  canProvide, hasTaskEngine, profileProviderLabels, providerLabels, toolPermission,
  type HookEvent, type InstalledPlugin, type ProviderKind,
} from './localPlugins';
import { grantedHook } from './pluginServiceGrants';
import { bindingUnavailable, exchangeAccess, NATIVE_EXCHANGE_ID, type ExchangeBinding } from './pluginExchange';
import { pluginChannelStatus } from './useModelPlugins';
import type { LlmRegistry } from './types';

export interface ProfileMember {
  id: string;
  name: string;
  /** 修订失效时必须由用户重新指定，即使重装前后的插件标识相同。 */
  revision: string | null;
}

export interface ProfileDraft {
  id: string | null;
  revision: string | null;
  name: string;
  modelId: string | null;
  /** 数组就是本机组合的事件处理顺序，保存时保持成员和修订一一对应。 */
  plugins: ProfileMember[];
  providers: { kind: ProviderKind; pluginId: string | null }[];
}

export interface PluginProfile extends ProfileDraft {
  id: string;
  revision: string;
  problem: string | null;
  inUse: number;
}

export interface ProfileState {
  profiles: PluginProfile[];
  activeId: string | null;
  selection: string;
}

export interface ProfileCatalog {
  plugins: InstalledPlugin[];
  bindings: ExchangeBinding[];
  registry: LlmRegistry;
}

export type ProfileChange =
  | { op: 'save'; profile: Omit<ProfileDraft, 'plugins'> & { plugins: { id: string; revision: string }[] } }
  | { op: 'select'; id: string | null; revision: string | null; selection: string }
  | { op: 'remove'; id: string; revision: string; detach: boolean };

export const listProfiles = (conversationId: string) =>
  invoke<ProfileState>('plugin_profiles', { conversationId });

export const changeProfile = (conversationId: string, change: ProfileChange) =>
  invoke<ProfileState>('plugin_profile_change', { conversationId, change });

export const profileKinds = Object.keys(profileProviderLabels) as ProviderKind[];

export function newProfile(): ProfileDraft {
  return {
    id: null, revision: null, name: '', modelId: null, plugins: [],
    providers: profileKinds.map((kind) => ({ kind, pluginId: null })),
  };
}

/** 只给后端发送核对过的修订，不从当前目录按 id 自动补齐旧选择。 */
export function saveProfile(draft: ProfileDraft): ProfileChange {
  const { id, revision, name, modelId, providers } = draft;
  const plugins = draft.plugins.map((member) => {
    if (!member.revision) throw new Error('请重新选择已失效的插件');
    return { id: member.id, revision: member.revision };
  });
  return { op: 'save', profile: { id, revision, name: name.trim(), modelId, plugins, providers } };
}

export function canParticipate(plugin: InstalledPlugin) {
  const services = plugin.manifest.services;
  if (!plugin.enabled || plugin.problem || plugin.needsRegrant || !plugin.services || !services) return false;
  const { grants } = plugin;
  return !!(services.tools?.some((tool) => grants.includes(toolPermission(tool))) ||
    services.hooks?.some((hook) => grantedHook(plugin, hook)) ||
    services.providers?.some(({ kind }) => profileKinds.includes(kind) && canProvide(plugin, kind)) ||
    exchangeAccess(services, grants).any);
}

const decisions = new Set<HookEvent>(['workflow', 'agentDriver', 'agentTeam', 'agentEngine']);
const notifications = new Set<HookEvent>(['afterTool', 'taskFinished', 'conversationEnd']);

/** 可组合事件按成员顺序增强，通知只保证投递顺序。流程入口共存时提示冲突风险。 */
export function profileHandlers(active: InstalledPlugin[], providers: ProfileDraft['providers']) {
  const handlers = new Map<HookEvent, InstalledPlugin[]>();
  const tools = new Map<string, InstalledPlugin[]>();
  const controllers = new Set<InstalledPlugin>();
  let decisionCount = 0;
  for (const plugin of active) {
    for (const hook of plugin.manifest.services?.hooks ?? []) {
      if (!grantedHook(plugin, hook)) continue;
      if (decisions.has(hook.event)) {
        decisionCount++;
        controllers.add(plugin);
      } else if (hook.event === 'toolChain') {
        // 只有处理同一项查询的插件才组成一条链。
        for (const name of plugin.manifest.services?.chainTools ?? []) {
          const chain = tools.get(name) ?? [];
          chain.push(plugin);
          tools.set(name, chain);
        }
      } else {
        const chain = handlers.get(hook.event) ?? [];
        chain.push(plugin);
        handlers.set(hook.event, chain);
      }
    }
  }
  const replaced = new Set(providers.flatMap(({ kind, pluginId }) => {
    if (!pluginId) return [];
    if (kind === 'webSearch') return ['web_search'];
    if (kind === 'webFetch') return ['http_get'];
    return kind.startsWith('tool.') ? [kind.slice('tool.'.length)] : [];
  }));
  return {
    chains: [...handlers].flatMap(([event, chain]) => chain.length > 1
      ? [{ event, chain, notification: notifications.has(event) }] : []),
    toolChains: [...tools].filter(([tool, chain]) => !replaced.has(tool) && chain.length > 1),
    skippedTools: [...tools.keys()].filter((tool) => replaced.has(tool)),
    controllers: decisionCount > 1 ? [...controllers] : [],
  };
}

export function profileModelIssue(modelId: string | null, { registry, plugins, bindings }: ProfileCatalog) {
  if (!modelId) return null;
  const model = findModel(registry, modelId);
  if (!model) return '组合指定的模型已移除，请编辑组合';
  const channel = findChannel(registry, model.channelId);
  if (!channel?.enabled) return '模型渠道已停用或移除';
  if (!isPluginChannel(channel)) return null;
  const { issue, plugin } = pluginChannelStatus(channel, { plugins, error: null });
  if (issue || !plugin) return issue;
  // 模型渠道独立使用本机协作绑定，无需把它的依赖再加入 Agent 组合。
  const missing = bindings.find((dep) => dep.kind !== 'component' && dep.required && dep.consumerId === plugin.manifest.id &&
    bindingUnavailable(dep, plugin.revision));
  return missing
    ? '模型插件「' + missing.consumerName + '」需要「' + missing.name + '」，请先到本机插件检查协作设置'
    : null;
}

interface ProfileIssue {
  message: string;
  /** 只提供与本机已选协作目标修订完全一致的候选，用户仍需亲自加入。 */
  missing?: InstalledPlugin;
}

/** 本机选择器只提示当前能发现的缺项。完整资格、依赖和竞态由宿主复核。 */
export function profileIssue(draft: ProfileDraft, catalog: ProfileCatalog): ProfileIssue | null {
  const members = new Map(draft.plugins.map((member) => [member.id, member]));
  let engine: ProfileMember | undefined;
  for (const member of members.values()) {
    const plugin = catalog.plugins.find((p) => p.manifest.id === member.id && p.revision === member.revision);
    if (!member.revision || !plugin || !canParticipate(plugin)) {
      return { message: '「' + member.name + '」已失效，请移除或重新选择' };
    }
    if (hasTaskEngine(plugin.manifest, plugin.grants)) {
      if (engine) return { message: `「${engine.name}」和「${member.name}」都会接管任务流程，请只选择其中一个` };
      engine = member;
    }
  }
  for (const { kind, pluginId } of draft.providers) {
    if (!pluginId) continue;
    if (!members.has(pluginId) || !catalog.plugins.some((plugin) =>
      plugin.manifest.id === pluginId && canProvide(plugin, kind))) {
      return { message: '请重新选择「' + providerLabels[kind] + '」的提供方，或恢复内置设置' };
    }
  }
  for (const dep of catalog.bindings) {
    if (dep.kind === 'component' || !dep.required || !members.has(dep.consumerId)) continue;
    const need = '「' + dep.consumerName + '」需要「' + dep.name + '」';
    if (!dep.pluginId || bindingUnavailable(dep, members.get(dep.consumerId)?.revision)) {
      return { message: need + '，请先到本机插件检查协作设置' };
    }
    // 内置原实现只作为能力依赖的终点，不是需要加入组合的安装包。
    if (dep.kind === 'capability' && dep.pluginId === NATIVE_EXCHANGE_ID) continue;
    if (dep.revision !== members.get(dep.pluginId)?.revision) {
      const missing = catalog.plugins.find((plugin) => plugin.manifest.id === dep.pluginId &&
        plugin.revision === dep.revision && canParticipate(plugin));
      if (!missing || members.has(dep.pluginId)) {
        return { message: need + '，协作插件已变化，请先到本机插件重新检查连接' };
      }
      return { message: need + '，请把「' + (dep.providerName || dep.pluginId) + '」加入组合', missing };
    }
  }
  const message = profileModelIssue(draft.modelId, catalog);
  return message ? { message } : null;
}
