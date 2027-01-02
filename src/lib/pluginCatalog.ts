import { invoke } from '@tauri-apps/api/core';
import { notifyPluginUiAction, publishPluginList, type InstalledPlugin, type PluginManifest } from './localPlugins';
import { subscribeTauriEvent, waitForTauriSubscription } from './tauriEvent';

export const CATALOG_PUBLISH = 'catalog.publish';

export interface CatalogPreview {
  token: string;
  manifest: PluginManifest;
  grants: string[];
  dynamicPermissions: string[];
  changes: { added: string[]; changed: string[]; removed: string[] };
}

export interface CatalogRequest {
  id: string;
  revision: string;
}

/** 通知不携带清单或授权。订阅就绪后再取快照，旧请求不能覆盖更新或撤回。 */
export function watchCatalogRequests(update: (requests: CatalogRequest[] | null) => void) {
  const event = 'plugin-catalog-changed';
  let disposed = false;
  let sequence = 0;
  let unsubscribe: (() => void) | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;

  async function connect() {
    if (disposed) return;
    unsubscribe?.();
    unsubscribe = subscribeTauriEvent<null>(event, () => { void refresh(); });
    const ready = await waitForTauriSubscription(event);
    if (disposed) return;
    // 注册失败时快照仍可用；重连后再补读断开期间新增或撤回的提案。
    if (!ready) retry = setTimeout(connect, 5000);
    await refresh();
  }

  async function refresh() {
    if (disposed) return;
    const current = ++sequence;
    try {
      const requests = await invoke<CatalogRequest[]>('plugin_catalog_requests');
      if (!disposed && current === sequence) update(requests);
    } catch {
      if (!disposed && current === sequence) update(null);
    }
  }
  const resume = () => {
    if (document.visibilityState === 'visible') void refresh();
  };
  document.addEventListener('visibilitychange', resume);
  void connect();
  return () => {
    disposed = true;
    clearTimeout(retry);
    unsubscribe?.();
    document.removeEventListener('visibilitychange', resume);
  };
}

export async function previewPluginCatalog(
  plugin: InstalledPlugin, action: 'refresh' | 'clear' | 'pending', requestId: string,
) {
  const target = { id: plugin.manifest.id, revision: plugin.revision };
  try {
    return await invoke<CatalogPreview>('plugin_catalog_preview', {
      ...target, reset: action === 'clear', requestId, ...(action === 'pending' && { pending: true }),
    });
  } finally {
    // 读取主动提案和清除都不运行插件。只有手动刷新可能写入本机数据或使账号失效。
    if (action === 'refresh') notifyPluginUiAction(target);
  }
}

/** 只回传经过确认的令牌和授权。静态权限沿用宿主预览的值，清单本身不回传。 */
export async function applyPluginCatalog(
  plugin: InstalledPlugin, preview: CatalogPreview, selected: string[], requestId: string,
) {
  const dynamic = new Set(preview.dynamicPermissions);
  const grants = [
    ...preview.grants.filter((id) => !dynamic.has(id)),
    ...selected.filter((id) => dynamic.has(id)),
  ];
  const result = await invoke<InstalledPlugin>('plugin_catalog_apply', {
    id: plugin.manifest.id, revision: plugin.revision, token: preview.token, grants, requestId,
  });
  publishPluginList();
  return result;
}

export function discardPluginCatalog(token: string) {
  return invoke<void>('plugin_catalog_discard', { token });
}
