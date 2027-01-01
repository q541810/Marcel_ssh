import { invoke } from '@tauri-apps/api/core';
import { findChannel, findModel, isPluginChannel } from './llmRegistry';
import {
  canProvide, hasTaskEngine, hookPermission, profileProviderLabels, providerLabels, toolPermission,
  type InstalledPlugin, type ProviderKind,
} from './localPlugins';
import { exchangeAccess, type ExchangeBinding } from './pluginExchange';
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
    services.hooks?.some((hook) => grants.includes(hookPermission(hook))) ||
    services.providers?.some(({ kind }) => profileKinds.includes(kind) && canProvide(plugin, kind)) ||
    exchangeAccess(services, grants).any);
}

function bindingUnavailable(dep: ExchangeBinding, revision: string | null | undefined) {
  return !dep.pluginId || !dep.revision || !dep.granted || !!dep.problem ||
    dep.waitingForDependencies || dep.consumerRevision !== revision;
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
  const missing = bindings.find((dep) => dep.required && dep.consumerId === plugin.manifest.id &&
    bindingUnavailable(dep, plugin.revision));
  return missing
    ? '模型插件「' + missing.consumerName + '」需要「' + missing.name + '」，请先到本机插件检查协作设置'
    : null;
}

/** 本机选择器只提示当前能发现的缺项。完整资格、依赖和竞态由宿主复核。 */
export function profileIssue(draft: ProfileDraft, catalog: ProfileCatalog) {
  const members = new Map(draft.plugins.map((member) => [member.id, member]));
  let engine: ProfileMember | undefined;
  for (const member of members.values()) {
    const plugin = catalog.plugins.find((p) => p.manifest.id === member.id && p.revision === member.revision);
    if (!member.revision || !plugin || !canParticipate(plugin)) {
      return '「' + member.name + '」已失效，请移除或重新选择';
    }
    if (hasTaskEngine(plugin.manifest, plugin.grants)) {
      if (engine) return `「${engine.name}」和「${member.name}」都会接管任务流程，请只选择其中一个`;
      engine = member;
    }
  }
  for (const { kind, pluginId } of draft.providers) {
    if (!pluginId) continue;
    if (!members.has(pluginId) || !catalog.plugins.some((plugin) =>
      plugin.manifest.id === pluginId && canProvide(plugin, kind))) {
      return '请重新选择' + providerLabels[kind] + '服务';
    }
  }
  for (const dep of catalog.bindings) {
    if (!dep.required || !members.has(dep.consumerId)) continue;
    const need = '「' + dep.consumerName + '」需要「' + dep.name + '」';
    if (!dep.pluginId || bindingUnavailable(dep, members.get(dep.consumerId)?.revision)) {
      return need + '，请先到本机插件检查协作设置';
    }
    if (dep.revision !== members.get(dep.pluginId)?.revision) {
      return need + '，请把「' + (dep.providerName || dep.pluginId) + '」加入组合';
    }
  }
  return profileModelIssue(draft.modelId, catalog);
}
