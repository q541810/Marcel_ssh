import { invoke } from '@tauri-apps/api/core';
import {
  ACCOUNT_QUOTA,
  activePluginAccount,
  canConfigureServices,
  notifyPluginUiAction,
  type InstalledPlugin,
} from './localPlugins';

export interface PluginQuota {
  remaining: number;
  limit?: number;
  unit?: string;
  resetsAt?: string;
}

export function canQueryPluginQuota(plugin: InstalledPlugin, accountId: string) {
  const current = activePluginAccount(plugin);
  const spec = plugin.manifest.services;
  return !!(canConfigureServices(plugin) && spec?.accounts && spec.quotaOp &&
    plugin.grants.includes(ACCOUNT_QUOTA) && current?.id === accountId && !current.needsLogin);
}

/** 只由用户点击发起。不将额度记录写入清单、缓存或跨设备设置。 */
export async function queryPluginQuota(plugin: InstalledPlugin, accountId: string, requestId: string) {
  const target = { id: plugin.manifest.id, revision: plugin.revision };
  try {
    return await invoke<PluginQuota>('plugin_query_quota', { ...target, accountId, requestId });
  } finally {
    // 插件可能已经写入本机数据，服务也可能要求重新登录。
    notifyPluginUiAction(target);
  }
}
