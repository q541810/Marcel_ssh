import { invoke } from '@tauri-apps/api/core';
import { notifyPluginUiAction, publishPluginList, type InstalledPlugin, type PluginManifest } from './localPlugins';

export const CATALOG_PUBLISH = 'catalog.publish';

export interface CatalogPreview {
  token: string;
  manifest: PluginManifest;
  grants: string[];
  dynamicPermissions: string[];
  changes: { added: string[]; changed: string[]; removed: string[] };
}

export async function previewPluginCatalog(plugin: InstalledPlugin, reset: boolean, requestId: string) {
  const target = { id: plugin.manifest.id, revision: plugin.revision };
  try {
    return await invoke<CatalogPreview>('plugin_catalog_preview', { ...target, reset, requestId });
  } finally {
    // 清除只读原包。常规刷新即使中途失败也可能已写入本机数据或使账号失效。
    if (!reset) notifyPluginUiAction(target);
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
