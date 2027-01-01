import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { getErrorMessage } from './errors';
import { API_PROTOCOL_PLUGIN, channelApiProtocol, pluginChannelBinding, pluginChannelUrl } from './llmRegistry';
import {
  ACCOUNT_USE,
  isModelPluginEnabled,
  listPlugins,
  MODEL_KEY_UNAVAILABLE,
  MODEL_NETWORK_ROUTE,
  MODEL_PROVIDER_PERMISSION,
  pluginAccountIssue,
  publishPluginList,
  routePermission,
  subscribePluginChanges,
  supportsPluginResource,
  type InstalledPlugin,
  type PluginManifest,
  type PluginModelProvider,
  type ServiceRoute,
} from './localPlugins';
import { NETWORK_REQUEST } from './pluginResources';
import type { ChannelConfig } from './types';

interface ModelPlugins {
  plugins: InstalledPlugin[] | null;
  error: string | null;
}

const pending: ModelPlugins = { plugins: null, error: null };

/** 仅在展示插件渠道时读取。安装、停用和授权变更会作废更早的列表请求。 */
export function useModelPlugins(active: boolean) {
  const [catalog, setCatalog] = useState(pending);
  const pendingRequest = useRef<symbol | null>(null);
  const read = useCallback((background: boolean) => {
    if (!active) return;
    const id = Symbol();
    pendingRequest.current = id;
    if (!background) setCatalog(pending);
    void listPlugins().then(
      (plugins) => {
        if (pendingRequest.current !== id) return;
        if (background) publishPluginList(plugins);
        else setCatalog({ plugins, error: null });
      },
      (err) => {
        if (!background && pendingRequest.current === id) setCatalog({ plugins: null, error: getErrorMessage(err) });
      },
    );
  }, [active]);
  const reload = useCallback(() => read(false), [read]);
  // 服务拒绝凭据后重读本机状态，保留原始报错，不在后台重发网络请求。
  const recheckAccount = useCallback(() => read(true), [read]);
  useEffect(() => {
    if (!active) {
      setCatalog(pending);
      return;
    }
    const unsubscribe = subscribePluginChanges((plugins) => {
      if (!plugins) return reload();
      pendingRequest.current = null;
      setCatalog({ plugins, error: null });
    });
    reload();
    return () => {
      pendingRequest.current = null;
      unsubscribe();
    };
  }, [active, reload]);
  return useMemo(() => ({ ...catalog, reload, recheckAccount }), [catalog, reload, recheckAccount]);
}

export type ModelTarget =
  | (Pick<PluginModelProvider, 'endpoint' | 'auth'> & { route?: ServiceRoute; onDemand?: false })
  | { onDemand: true; auth: 'none'; endpoint?: never; route?: never };

interface PluginChannelStatus {
  label: string;
  issue: string | null;
  plugin?: InstalledPlugin;
  canList: boolean;
  provider?: ModelTarget;
}

/** 只有具名渠道可显式申请按需联网。固定目标失效时不能改为按需或换一个供应商。 */
export function modelProviderTarget(manifest: PluginManifest, providerId?: string): ModelTarget | null {
  if (providerId === undefined) return manifest.modelProvider ?? null;
  const selected = manifest.services?.modelProviders?.find(({ id }) => id === providerId);
  if (selected?.route === MODEL_NETWORK_ROUTE) {
    return supportsPluginResource(manifest, NETWORK_REQUEST) && manifest.permissions.required.includes(NETWORK_REQUEST)
      ? { onDemand: true, auth: 'none' } : null;
  }
  const route = selected && manifest.services?.routes.find(({ id }) => id === selected.route);
  if (!route || route.method !== 'POST') return null;
  return { endpoint: route.endpoint, auth: route.useAccount ? 'account' : 'none', route };
}

function providerLabel(plugin: InstalledPlugin, providerId?: string) {
  const { name, services } = plugin.manifest;
  if (providerId === undefined) return name;
  const providers = services?.modelProviders;
  const selected = providers?.find((p) => p.id === providerId);
  const duplicate = selected && providers?.some((p) => p.id !== selected.id && p.name === selected.name);
  return [name, selected?.name || providerId, duplicate && providerId].filter(Boolean).join(' · ');
}

function providerGrantIssue(plugin: InstalledPlugin, target: ModelTarget) {
  if (!target.route && !target.onDemand) return isModelPluginEnabled(plugin) ? null : '插件需要重新授权';
  // 额外供应商逐条按地址授权。不能借用默认模型的地址、密钥或其他路由的授权。
  if (plugin.needsRegrant || !plugin.services ||
      !plugin.manifest.permissions.required.includes(MODEL_PROVIDER_PERMISSION) ||
      !plugin.grants.includes(MODEL_PROVIDER_PERMISSION) ||
      (target.route?.useAccount && (!plugin.manifest.services?.accounts || !plugin.grants.includes(ACCOUNT_USE)))) {
    return '插件需要重新授权';
  }
  if (target.route) return plugin.grants.includes(routePermission(target.route)) ? null : '此模型供应商尚未获得联网授权';
  return plugin.grants.includes(NETWORK_REQUEST) ? null : '此模型供应商缺少申请联网的权限';
}

/** 原渠道和模型仍保留在设置里。缺少凭据时允许列模型，具体服务是否需要账号由宿主逐次检查。 */
export function pluginChannelStatus(
  channel: Pick<ChannelConfig, 'apiProtocol' | 'baseUrl'>,
  { plugins, error }: ModelPlugins,
): PluginChannelStatus {
  const binding = pluginChannelBinding(channel.baseUrl);
  if (!binding || channelApiProtocol(channel) !== API_PROTOCOL_PLUGIN) {
    return { label: '本机插件', issue: '插件绑定无效，请重新添加渠道', canList: false };
  }
  const { pluginId, providerId } = binding;
  // 2.5 允许安装与编码标识同名的包。即使旧包停用也不能擅自更换渠道接收方。
  if (providerId && plugins?.some((item) => item.manifest.id === binding.id)) {
    return { label: `${pluginId} · ${providerId}`, issue: '此模型渠道与旧插件标识冲突，请先核对本机插件', canList: false };
  }
  const plugin = plugins?.find((p) => p.manifest.id === pluginId);
  const label = plugin ? providerLabel(plugin, providerId) : [pluginId, providerId].filter(Boolean).join(' · ');
  const unavailable = (issue: string) => ({ label, issue, plugin, canList: false });
  if (error) return unavailable('无法读取本机插件');
  if (!plugins) return unavailable('正在检查本机插件…');
  if (!plugin) return unavailable('本机未安装该插件');
  if (plugin.problem) return unavailable(plugin.problem);
  if (!plugin.enabled) return unavailable('插件已停用');
  const provider = modelProviderTarget(plugin.manifest, providerId);
  if (!provider) return unavailable(providerId ? '当前插件版本不提供此模型供应商' : '当前插件版本不提供模型');
  const grantIssue = providerGrantIssue(plugin, provider);
  if (grantIssue) return unavailable(grantIssue);
  // 只有模型端点本身的凭据要求能够阻止选择模型。额外服务可能只用于某个手动操作。
  const issue = provider.auth === 'account' ? pluginAccountIssue(plugin)
    : provider.auth === 'bearer' && plugin.modelKeyUnavailable ? MODEL_KEY_UNAVAILABLE
      : provider.auth === 'bearer' && !plugin.hasModelKey ? '请先设置插件密钥' : null;
  return { label, plugin, provider, issue, canList: true };
}

/** 添加渠道和管理页都按实际绑定检查。仅缺凭据的供应商仍可配置和读取公开模型列表。 */
export function modelPluginOptions(plugins: InstalledPlugin[] | null) {
  const options: { pluginId: string; value: string; label: string; hint: string }[] = [];
  const installedIds = new Set(plugins?.map(({ manifest }) => manifest.id));
  for (const plugin of plugins ?? []) {
    if (!plugin.enabled || plugin.problem) continue;
    const { manifest } = plugin;
    const ids = manifest.services?.modelProviders?.map(({ id }) => id) ?? [];
    for (const providerId of [undefined, ...ids]) {
      if (providerId === undefined && !manifest.modelProvider) continue;
      const provider = modelProviderTarget(manifest, providerId);
      if (!provider || providerGrantIssue(plugin, provider)) continue;
      const binding = pluginChannelBinding(pluginChannelUrl(manifest.id, providerId));
      if (!binding || binding.pluginId !== manifest.id || binding.providerId !== providerId) continue;
      if (providerId && installedIds.has(binding.id)) continue;
      options.push({
        pluginId: manifest.id, value: binding.id, label: providerLabel(plugin, providerId),
        hint: [manifest.id, providerId].filter(Boolean).join(' · '),
      });
    }
  }
  return options;
}
