import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { parseAppError } from './errors';
import { withForegroundKeepAlive } from './mobileBridge';

export const MODEL_PROVIDER_PERMISSION = 'model.provider';
export const MODEL_KEY_UNAVAILABLE = '暂时无法读取插件密钥';

export interface PluginModelProvider {
  endpoint: string;
  auth: 'none' | 'bearer';
  modelsOp: number;
  requestOp: number;
  eventOp: number;
}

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
  modelProvider?: PluginModelProvider | null;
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
  hasModelKey?: boolean;
  /** 本机仍有密钥登记，但系统读取失败。保留撤销入口，不能提示从未设置。 */
  modelKeyUnavailable?: boolean;
  previous: PluginManifest | null;
  problem: string | null;
}

export type EnabledModelPlugin = InstalledPlugin & {
  manifest: PluginManifest & { modelProvider: PluginModelProvider };
};

/** 是否能在本机列模型。密钥只在实际向服务发请求时使用。 */
export function isModelPluginEnabled(plugin: InstalledPlugin): plugin is EnabledModelPlugin {
  return plugin.enabled && !plugin.problem && !plugin.needsRegrant &&
    !!plugin.manifest.modelProvider &&
    plugin.manifest.permissions.required.includes(MODEL_PROVIDER_PERMISSION) &&
    plugin.grants.includes(MODEL_PROVIDER_PERMISSION);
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

// 桌面设置页会保留已挂载的模型分区。宿主确认写入后通知它重读，手动刷新时
// 共享这一次读取的结果，避免再触发系统密钥链弹窗。通知不含凭据或草稿。
const changes = new EventTarget();

export function subscribePluginChanges(listener: (plugins?: InstalledPlugin[]) => void) {
  const handle = (event: Event) => listener(event instanceof CustomEvent ? event.detail : undefined);
  changes.addEventListener('change', handle);
  return () => changes.removeEventListener('change', handle);
}

export function publishPluginList(plugins: InstalledPlugin[]) {
  changes.dispatchEvent(new CustomEvent('change', { detail: plugins }));
}

function notifyChange<T>(result: T): T {
  changes.dispatchEvent(new Event('change'));
  return result;
}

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
  }).then(notifyChange);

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
  }).then(notifyChange);

/** 密钥只随这一次提交进入本机密钥链。即使 IPC 自身失败，也不要原样展示可能含参数的错误。 */
export async function setPluginModelKey(plugin: InstalledPlugin, key: string | null) {
  try {
    return notifyChange(await invoke<InstalledPlugin>('plugin_set_model_key', { ...target(plugin), key }));
  } catch (err) {
    if (parseAppError(err).kind === 'PluginConflict') {
      throw { kind: 'PluginConflict', message: '插件已更改，请重新打开管理页。' };
    }
    throw new Error(key === null
      ? '无法清除密钥，请检查设备密钥存储后再试。'
      : '无法保存密钥，请检查设备密钥存储后重新输入。');
  }
}

export const runPlugin = (
  plugin: InstalledPlugin,
  action: string,
  input: string,
  requestId: string,
) => invoke<PluginResult>('plugin_run', { ...target(plugin), action, input, requestId });

export const cancelPluginRequest = (requestId: string) =>
  invoke<boolean>('plugin_cancel', { requestId });
