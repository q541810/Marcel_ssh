import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { getErrorMessage } from './errors';
import { API_PROTOCOL_PLUGIN, channelApiProtocol, pluginChannelId } from './llmRegistry';
import {
  isModelPluginEnabled,
  listPlugins,
  MODEL_KEY_UNAVAILABLE,
  pluginAccountIssue,
  publishPluginList,
  subscribePluginChanges,
  type InstalledPlugin,
} from './localPlugins';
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

interface PluginChannelStatus {
  label: string;
  issue: string | null;
  plugin?: InstalledPlugin;
  canList: boolean;
}

/** 原渠道和模型仍保留在设置里。缺少凭据时允许列模型，具体服务是否需要账号由宿主逐次检查。 */
export function pluginChannelStatus(
  channel: Pick<ChannelConfig, 'apiProtocol' | 'baseUrl'>,
  { plugins, error }: ModelPlugins,
): PluginChannelStatus {
  const id = pluginChannelId(channel.baseUrl);
  if (!id || channelApiProtocol(channel) !== API_PROTOCOL_PLUGIN) {
    return { label: '本机插件', issue: '插件绑定无效，请重新添加渠道', canList: false };
  }
  const plugin = plugins?.find((p) => p.manifest.id === id);
  const label = plugin?.manifest.name || id;
  const unavailable = (issue: string) => ({ label, issue, plugin, canList: false });
  if (error) return unavailable('无法读取本机插件');
  if (!plugins) return unavailable('正在检查本机插件…');
  if (!plugin) return unavailable('本机未安装该插件');
  if (plugin.problem) return unavailable(plugin.problem);
  if (!plugin.enabled) return unavailable('插件已停用');
  if (!plugin.manifest.modelProvider) return unavailable('当前插件版本不提供模型');
  if (!isModelPluginEnabled(plugin)) return unavailable('插件需要重新授权');
  if (plugin.modelKeyUnavailable) return { label, plugin, issue: MODEL_KEY_UNAVAILABLE, canList: true };
  const { auth } = plugin.manifest.modelProvider;
  // 只有模型端点本身的凭据要求能够阻止选择模型。额外服务可能只用于某个手动操作。
  const issue = auth === 'account' ? pluginAccountIssue(plugin)
    : auth === 'bearer' && !plugin.hasModelKey ? '请先设置插件密钥' : null;
  return { label, plugin, issue, canList: true };
}
