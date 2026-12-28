import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { withForegroundKeepAlive } from './mobileBridge';

/** 清单只用于展示。平台、权限、版本和入口均由宿主检查。 */
export interface PluginManifest {
  formatVersion: number;
  id: string;
  name: string;
  description: string;
  version: string;
  api: string;
  app?: string | null;
  runtime: string;
  platforms: string[];
  permissions: { required: string[]; optional: string[] };
  actions: { id: string; name: string; op: number }[];
  bufferBytes: number;
  moduleSha256: string;
}

export interface InstalledPlugin {
  manifest: PluginManifest;
  digest: string;
  revision: string;
  enabled: boolean;
  grants: string[];
  needsRegrant: boolean;
  previous: PluginManifest | null;
  problem: string | null;
}

export interface PluginPreview {
  manifest: PluginManifest;
  digest: string;
  current: InstalledPlugin | null;
  downgrade: boolean;
}

export type PluginChange = 'disable' | 'enable' | 'rollback' | 'remove';

export interface PluginResult {
  output: string;
  elapsedMs: number;
  memoryBytes: number;
}

export const listPlugins = () => invoke<InstalledPlugin[]>('plugin_list');

/** 手机的系统文件选择器可能无法按自定义扩展名筛选，原样保留 SAF URI。
 * 不在 WebView 读入或缓存插件字节，安装时宿主会重新读文件并核对摘要。 */
export function choosePlugin(mobile: boolean, keepAlive: boolean) {
  return withForegroundKeepAlive(keepAlive, () =>
    open({
      title: '选择插件包',
      multiple: false,
      filters: mobile ? undefined : [{ name: 'Marcel 插件', extensions: ['marcel-plugin', 'zip'] }],
    }),
  );
}

export const inspectPlugin = (path: string, requestId: string) =>
  invoke<PluginPreview>('plugin_inspect', { path, requestId });

export const installPlugin = (
  path: string,
  preview: PluginPreview,
  grants: string[],
  requestId: string,
) =>
  invoke<InstalledPlugin>('plugin_install', {
    path,
    digest: preview.digest,
    expectedRevision: preview.current?.revision ?? null,
    grants,
    requestId,
  });

function target(plugin: InstalledPlugin) {
  return { id: plugin.manifest.id, revision: plugin.revision };
}

export const changePlugin = (
  plugin: InstalledPlugin,
  change: PluginChange,
  grants: string[],
  requestId: string,
) =>
  invoke<InstalledPlugin | null>('plugin_change', {
    ...target(plugin), change, grants, requestId,
  });

export const runPlugin = (
  plugin: InstalledPlugin,
  action: string,
  input: string,
  requestId: string,
) => invoke<PluginResult>('plugin_run', { ...target(plugin), action, input, requestId });

export const cancelPluginRequest = (requestId: string) =>
  invoke<boolean>('plugin_cancel', { requestId });
