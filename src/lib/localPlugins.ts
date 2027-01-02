import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { parseAppError } from './errors';
import { NETWORK_REQUEST, resourcePermissions, type PluginResource } from './pluginResources';
import serviceOperations from './pluginServiceOperations.json';
import { subscribeTauriEvent, waitForTauriSubscription } from './tauriEvent';
import { withForegroundKeepAlive } from './mobileBridge';
import { isDialogCancelled } from './sftp-helpers';
import callTools from './pluginCallTools.json';
import {
  bindingUnavailable, hasExchange, subscribedPermission, type ExchangeBinding, type ExchangeServices,
} from './pluginExchange';
import type { UiContribution, UiRegistration } from './pluginUi';

export const MODEL_PROVIDER_PERMISSION = 'model.provider';
export const MODEL_NETWORK_ROUTE = '$network';
export const CODE_EXECUTE = 'code.execute';
export const MODEL_KEY_UNAVAILABLE = '暂时无法读取插件密钥';
export const ACCOUNT_USE = 'account.use';
export const ACCOUNT_QUOTA = 'account.quota';
export const STORAGE_LOCAL = 'storage.local';
export const FILES_READ = 'files.read';
export const FILES_WRITE = 'files.write';
export const FILES_SHARE = 'files.share';
export const OUTPUT_SHARE = 'output.share';
export const pluginKeyPattern = /^[!-~]+$/;

export interface OAuthSpec {
  authorizationEndpoint: string;
  tokenEndpoint: string;
  issuer?: string | null;
  clientId: string;
  scopes: string[];
  authorizationParams?: Record<string, string>;
  tokenParams?: Record<string, string>;
}

export interface AccountSpec {
  header: string;
  prefix: string;
  oauth?: OAuthSpec | null;
}

export interface ServiceRoute {
  id: string;
  name: string;
  endpoint: string;
  method: 'GET' | 'POST';
  useAccount: boolean;
  queryKeys?: string[];
  pathKeys?: string[];
  headerKeys?: string[];
  bodyFormat?: 'form' | 'binary';
  cookies?: boolean;
  stream?: 'http' | 'websocket';
}

export interface SettingField {
  id: string;
  label: string;
  kind: 'text' | 'toggle' | 'select';
  options: string[];
  default: string | boolean;
}

export interface PluginTool {
  id: string;
  name: string;
  description: string;
  parameters: Record<string, unknown>;
  op: number;
}

export const toolProviderLabels = {
  'tool.search_files': callTools.search_files.label,
  'tool.read_file': callTools.read_file.label,
  'tool.list_directory': callTools.list_directory.label,
  'tool.system_info': callTools.system_info.label,
  'tool.connection_info': callTools.connection_info.label,
} as const;

/** 这些服务可由对话组合单独选择。其余服务始终跟随本机设置。 */
export const profileProviderLabels = {
  memory: '长期记忆',
  webSearch: '联网搜索',
  webFetch: '网页获取',
  imageGeneration: '图片生成',
  conversationTitle: '对话标题',
  historySummary: '历史压缩',
  modelRouting: '模型路由',
  ...toolProviderLabels,
};
export const providerLabels = {
  ...profileProviderLabels,
  historySearch: '历史搜索',
  filePreview: '文件预览',
  fileEdit: '文件编辑',
  fileTransfer: '文件传输',
  notification: '完成通知',
  taskPolicy: '任务排序',
};
export type ProviderKind = keyof typeof providerLabels;
export const builtinProviderLabel = (kind: ProviderKind) =>
  kind === 'imageGeneration' ? '不使用' : kind in toolProviderLabels ? '内置工具' : '内置服务';

export interface ServiceProvider {
  kind: ProviderKind;
  op: number;
}

export interface ProviderBinding {
  kind: ProviderKind;
  selection: string;
  pluginId: string | null;
  name: string | null;
  /** 已选插件的修订为空表示选择失效。必须手动重选，不能用同名插件自动顶替。 */
  revision: string | null;
  changedAt: number;
}

export const profileHookLabels = {
  agentMode: '自定义模式', agentContext: '上下文与历史压缩', workflow: '任务流程',
  promptSections: '组装提示词',
  historyText: '整理历史正文',
  requestTransform: '改写模型输入',
  replyTransform: '改写模型回复',
  toolPlan: '调整工具调用',
  toolResult: '处理工具结果',
  agentDriver: '决定下一步',
  modelRequest: '控制模型请求',
  replyStream: '分段处理模型回复',
  toolPolicy: '调整工具超时与重试',
  toolOutput: '加工指定工具的输出',
  agentTeam: '编排多角色子任务',
  agentEngine: '接管任务流程',
  historyView: '编排历史轮次',
  contextAssembly: '组装模型上下文',
  toolRegistry: '编排可用工具',
  toolChain: '按顺序处理查询工具',
} as const;
export type HookEvent = 'userMessage' | 'beforeModel' | 'beforeTool' | 'afterTool' | 'taskFinished' | 'conversationEnd'
  | keyof typeof profileHookLabels;
export interface HookSpec {
  event: HookEvent;
  op: number;
}

const publicLifecycle = {
  appStarted: '应用启动', appStopping: '应用即将退出', foreground: '应用回到前台', background: '应用进入后台',
  networkOnline: '网络恢复', networkOffline: '网络断开', reconnected: 'SSH 重新连接成功',
} as const;

export const automationLabels = {
  ...publicLifecycle, connected: 'SSH 连接成功后', disconnected: 'SSH 断开后', filesChanged: '在文件管理器改动远程文件后',
  activated: '插件启用并就绪', deactivated: '插件结束运行前（仍有授权时）', updated: '插件更新或回退后',
  accountChanged: '当前插件账号变更后', dependencyChanged: '插件的协作依赖变化并就绪后',
} as const;

export interface AutomationSpec {
  id: string;
  name: string;
  event: 'timer' | keyof typeof automationLabels;
  op: number;
  intervalSeconds?: number;
}

export const jobWaitLabels = {
  ...publicLifecycle, timer: '定时唤醒', message: '连接消息',
  input: '输入文字',
  connected: 'SSH 会话连接',
  disconnected: 'SSH 会话断开',
  filesChanged: '文件管理器改动远程文件',
} as const;
export type JobWait = keyof typeof jobWaitLabels;

export interface JobSpec {
  id: string;
  name: string;
  op: number;
  waitFor?: JobWait[];
  service?: { start: 'auto' | 'onDemand' | 'manual'; restore?: boolean; background?: boolean; route?: string };
}

export function jobServiceDescription(service: NonNullable<JobSpec['service']>) {
  const start = { auto: '启用后自动启动', onDemand: '首次使用插件时启动', manual: '手动启动' }[service.start];
  return `${start}。${service.route ? `持续连接「${service.route}」，可接收消息并重连。` : ''}` +
    (service.restore ? '重启后可自动恢复安全的等待。' : '重启后需手动恢复已有进度。') +
    (service.background ? '手机上需另行开启后台保活，可能增加耗电和流量。' : '手机切到后台时暂停。');
}

export interface PluginImporter {
  id: string;
  name: string;
  extensions: string[];
  archive: boolean;
  op: number;
}

export interface PluginStoreSpec {
  id: string;
  name: string;
  persist?: boolean;
  share?: boolean;
}

/** 预览和安装使用同一次选择的转换器，不能按名称重新查找。 */
export interface PluginImportTarget {
  id: string;
  revision: string;
  format: string;
}

export interface PluginImportSource {
  adapterId: string;
  adapterName: string;
  adapterVersion: string;
  format: string;
  sourceId: string;
  sourceDigest: string;
}

export function jobWaitDescription(job: JobSpec) {
  const waits = job.waitFor ?? [];
  const events = waits.filter((event) => event !== 'input').map((event) => jobWaitLabels[event]);
  const input = waits.includes('input') ? '任务可等待你提交文字。' : '';
  if (job.service) return jobServiceDescription(job.service) + input +
    (events.length ? `可由${events.join('、')}唤醒。` : '');
  return events.length
    ? `${input}等待期间，${events.join('、')}可让任务自动继续。只会收到事件类型，应用重启后需要手动恢复等待。`
    : input;
}

export interface Services extends ExchangeServices {
  importers?: PluginImporter[];
  accounts?: AccountSpec | null;
  quotaOp?: number;
  catalog?: { op: number; models?: boolean; live?: boolean } | null;
  migration?: { from: string; op: number; keys: string[]; settings: string[] } | null;
  modelProviders?: NamedModelProvider[];
  resources?: PluginResource[];
  automations?: AutomationSpec[];
  jobs?: JobSpec[];
  routes: ServiceRoute[];
  settings: SettingField[];
  tools?: PluginTool[];
  providers?: ServiceProvider[];
  hooks?: HookSpec[];
  /** 只在对话组合实际启用本插件的 agentEngine 时生效。 */
  independentEngine?: boolean;
  engineTools?: string[];
  hostOperations?: string[];
  callTools?: string[];
  chainTools?: string[];
  stores?: PluginStoreSpec[];
  storeImports?: string[];
  outputTools?: string[];
  shareOutput?: boolean;
}

/** 账号原文凭据不会随列表返回，账号标识和别名只用于本机管理。 */
export interface AccountInfo {
  id: string;
  label: string;
  needsLogin: boolean;
}

export type SettingValues = Record<string, string | boolean>;

export interface ServiceState {
  settings: SettingValues;
  accounts: AccountInfo[];
  activeAccount: string | null;
  hasData: boolean;
}

export type ServiceChange =
  | { type: 'settings'; values: SettingValues }
  | { type: 'clearData' }
  | { type: 'addKey'; label: string; key: string }
  | { type: 'selectAccount' | 'removeAccount'; accountId: string };

export interface PluginModelProvider {
  endpoint: string;
  auth: 'none' | 'bearer' | 'account';
  modelsOp: number;
  requestOp: number;
  eventOp: number;
  streamFormat?: 'sse' | 'ndjson' | 'json';
}

export interface NamedModelProvider extends Omit<PluginModelProvider, 'endpoint' | 'auth'> {
  id: string;
  name: string;
  /** 固定 POST 路由标识，或按需申请目标地址的 $network。 */
  route: string;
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
  runtimeFeatures?: string[];
  imported?: PluginImportSource;
  platforms: string[];
  permissions: { required: string[]; optional: string[] };
  actions: { id: string; name: string; op: number }[];
  ui?: UiContribution[];
  modelProvider?: PluginModelProvider | null;
  services?: Services | null;
  bufferBytes: number;
  moduleSha256: string;
}

export interface InstalledPlugin {
  manifest: PluginManifest;
  digest: string;
  revision: string;
  enabled: boolean;
  grants: string[];
  /** 已发布的动态项也可能只有模型供应商，不含可单独开关的权限。 */
  hasCatalog?: boolean;
  dynamicPermissions?: string[];
  needsRegrant: boolean;
  services?: ServiceState | null;
  hasModelKey?: boolean;
  /** 本机仍有密钥登记，但系统读取失败。保留撤销入口，不能提示从未设置。 */
  modelKeyUnavailable?: boolean;
  previous: PluginManifest | null;
  problem: string | null;
}

export type EnabledModelPlugin = InstalledPlugin & {
  manifest: PluginManifest & { modelProvider: PluginModelProvider };
};

/** 凭据缺失时仍允许列模型。只有插件实际请求需要账号的服务时才会要求登录。 */
export function isModelPluginEnabled(plugin: InstalledPlugin): plugin is EnabledModelPlugin {
  return plugin.enabled && !plugin.problem && !plugin.needsRegrant &&
    !!plugin.manifest.modelProvider &&
    (!plugin.manifest.services || !!plugin.services) &&
    (plugin.manifest.modelProvider.auth !== 'account' || !!plugin.manifest.services?.accounts) &&
    (!plugin.manifest.services?.accounts || plugin.grants.includes(ACCOUNT_USE)) &&
    plugin.manifest.permissions.required.includes(MODEL_PROVIDER_PERMISSION) &&
    plugin.grants.includes(MODEL_PROVIDER_PERMISSION);
}

export function canConfigureServices(plugin: InstalledPlugin) {
  const spec = plugin.manifest.services;
  return !!(plugin.enabled && !plugin.problem && !plugin.needsRegrant && spec && plugin.services &&
    (!spec.accounts || plugin.grants.includes(ACCOUNT_USE)) &&
    (spec.accounts || spec.settings.length || plugin.manifest.actions.length ||
      plugin.services.hasData || plugin.grants.includes(STORAGE_LOCAL)));
}

export function pluginActionOptions({ actions }: PluginManifest) {
  const distinguish = new Set(actions.map(({ name }) => name)).size !== actions.length;
  return actions.map(({ id, name }) => ({
    value: id, label: distinguish ? `${name} · ${id}` : name,
  }));
}

export const routePermission = (route: ServiceRoute) => `network:${route.id}`;
export const toolPermission = (tool: PluginTool) => `tool:${tool.id}`;
export const providerPermission = (kind: ProviderKind) => `provider:${kind}`;
export const hookPermission = (hook: Pick<HookSpec, 'event'>) => `hook:${hook.event}`;
export const AGENT_ENGINE_PERMISSION = hookPermission({ event: 'agentEngine' });
export const ENGINE_TOOL_RESULTS = 'engine.toolResults';
export const engineTextAccess = new Map<string, [string, string]>([
  ['engine.userText', ['读取本轮用户正文', '决定下一步时，可读取本轮最近接收的用户输入或插话，包括其他插件改写后的文字。']],
  ['engine.replyText', ['读取最终回复正文', '模型答复后，可读取本次最终可见的回复正文。']],
  [ENGINE_TOOL_RESULTS, ['接收指定工具的公开结果', '仅限本引擎提议并经你确认调用的下列工具。提供方也须允许分享，才会交出公开文字。']],
]);

/** 旧包中同名的预留权限不构成引擎声明。 */
export function hasTaskEngine(manifest: PluginManifest, permissions: string[]) {
  return permissions.includes(AGENT_ENGINE_PERMISSION) &&
    !!manifest.services?.hooks?.some((hook) => hook.event === 'agentEngine');
}

export const servicePermission = (operation: string) => `invoke:${operation}`;
export const automationPermission = (task: AutomationSpec) => `automation:${task.id}`;
export const jobPermission = (job: JobSpec) => `job:${job.id}`;
export const importerPermission = (format: PluginImporter) => `importer:${format.id}`;

export function importerFileTypes(format: PluginImporter) {
  const extensions = format.extensions.map((item) => '.' + item).join('、');
  return [format.archive ? 'ZIP 格式' : '单个文件', extensions].filter(Boolean).join(' · ');
}

export function grantedImporters(plugin: InstalledPlugin) {
  if (!plugin.enabled || plugin.problem || plugin.needsRegrant || !plugin.services) return [];
  return plugin.manifest.services?.importers?.filter((format) =>
    plugin.grants.includes(importerPermission(format))) ?? [];
}

function resourceListIssue(resources: PluginResource[]) {
  if (new Set(resources).size !== resources.length ||
      resources.some((name) => !resourcePermissions.some(([known]) => name === known))) {
    return 'services.resources 只能逐项声明支持的资源，不能重复。';
  }
  if (resources.includes('responseHeaders') && !resources.includes('network')) {
    return '读取指定响应头须同时声明 responseHeaders 和 network 资源。';
  }
  return null;
}

/** 旧包预留的同名可选权限不代表已经声明外部代码或资源。 */
export function supportsPluginResource(manifest: PluginManifest, permission: string) {
  if (permission === CODE_EXECUTE) {
    return !!manifest.services && manifest.runtime === 'javascript' && !!manifest.runtimeFeatures?.includes('js.external') &&
      manifest.permissions.required.includes(CODE_EXECUTE);
  }
  const resources = manifest.services?.resources ?? [];
  return !resourceListIssue(resources) &&
    resourcePermissions.some(([name, key]) => key === permission && resources.includes(name));
}

export function pluginResourceIssue(manifest: PluginManifest) {
  const { required, optional } = manifest.permissions;
  if ((manifest.runtimeFeatures?.includes('js.external') || required.includes(CODE_EXECUTE)) &&
      !supportsPluginResource(manifest, CODE_EXECUTE)) {
    return '运行外部代码须声明 JavaScript 服务、js.external 和必需权限 code.execute。';
  }
  const resources = manifest.services?.resources ?? [];
  const issue = resourceListIssue(resources);
  if (issue) return issue;
  const network = resources.includes('network');
  if (manifest.services?.modelProviders?.some(({ route }) => route === MODEL_NETWORK_ROUTE) &&
      (!network || !required.includes(NETWORK_REQUEST) || !required.includes(MODEL_PROVIDER_PERMISSION))) {
    return '按需模型渠道须声明 network 资源和必需权限 model.provider、network.request。';
  }
  for (const [name, key] of resourcePermissions) {
    const declared = resources.includes(name);
    if (declared ? !required.includes(key) && !optional.includes(key) : required.includes(key)) {
      return `须同时声明 ${name} 资源和 ${key} 权限。`;
    }
  }
  return null;
}

/** 引擎可声明注册名或稳定的插件工具名，不等于获得相应工具的调用权限。 */
function validEngineTools(tools: string[]) {
  const identifier = /^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/;
  return tools.length > 0 && new Set(tools).size === tools.length && tools.every((name) => {
    if (typeof name !== 'string') return false;
    if (/^[a-zA-Z0-9_.-]+$/.test(name)) return true;
    const [prefix, plugin, tool, extra] = name.split(':');
    return prefix === 'plugin' && !!plugin && !!tool && extra === undefined &&
      identifier.test(plugin) && identifier.test(tool);
  });
}

export function requestedOperation(manifest: PluginManifest, id: string) {
  return manifest.services?.hostOperations?.find((name): name is keyof typeof serviceOperations =>
    servicePermission(name) === id && Object.prototype.hasOwnProperty.call(serviceOperations, name));
}

/** 安装、管理、回退都从清单复核候选授权，不能把预留权限或旧授权当作声明。 */
export function supportsPluginGrant(manifest: PluginManifest, id: string, grants: string[]) {
  const { required, optional } = manifest.permissions;
  if (!required.includes(id) && !optional.includes(id)) return false;
  if (id === CODE_EXECUTE || resourcePermissions.some(([, key]) => key === id)) {
    return supportsPluginResource(manifest, id);
  }
  if (id === AGENT_ENGINE_PERMISSION || engineTextAccess.has(id)) {
    return hasTaskEngine(manifest, grants) &&
      (id !== ENGINE_TOOL_RESULTS || validEngineTools(manifest.services?.engineTools ?? []));
  }
  // invoke:tool.* 由工具申请目录和 filterServiceGrants 独立复核。
  if (id.startsWith('invoke:') && !id.startsWith('invoke:tool.')) return !!requestedOperation(manifest, id);
  return true;
}

export function pluginPermissionIssue(manifest: PluginManifest) {
  const resourceIssue = pluginResourceIssue(manifest);
  if (resourceIssue) return resourceIssue;
  const { required, optional } = manifest.permissions;
  const declared = [...required, ...optional];
  const { independentEngine, engineTools = [], hostOperations = [] } = manifest.services ?? {};
  if ((independentEngine || engineTools.length) && !hasTaskEngine(manifest, declared)) {
    return '独立任务引擎和工具结果须声明 agentEngine 及「接管任务流程」权限。';
  }
  if ((engineTools.length || required.includes(ENGINE_TOOL_RESULTS)) &&
      (!validEngineTools(engineTools) || !declared.includes(ENGINE_TOOL_RESULTS))) {
    return '须在 engineTools 中逐项指定不同的工具并声明 engine.toolResults 权限，不能使用通配符。';
  }
  if (required.some((id) => engineTextAccess.has(id)) && !hasTaskEngine(manifest, required)) {
    return '此版本要求任务引擎读取正文或工具结果，却未将「接管任务流程」列为必需权限。请选择兼容的插件版本。';
  }
  if (required.includes(AGENT_ENGINE_PERMISSION) && !hasTaskEngine(manifest, required)) {
    return '「接管任务流程」须声明 agentEngine。';
  }
  if (new Set(hostOperations).size !== hostOperations.length ||
      hostOperations.some((op) => !Object.prototype.hasOwnProperty.call(serviceOperations, op) || !declared.includes(servicePermission(op))) ||
      required.some((id) => id.startsWith('invoke:') && !supportsPluginGrant(manifest, id, required))) {
    return '主动申请须逐项声明不重复的 hostOperations 和对应的 invoke: 权限。';
  }
  return null;
}

/** 旧包可能预留同名可选权限。只有实际声明的扩展才允许授权。 */
export function supportsPluginFiles(services: Services) {
  return !!(hasExchange(services) || services.tools?.length ||
    services.providers?.some(({ kind }) => kind === 'imageGeneration'));
}

export function canProvide(plugin: InstalledPlugin, kind: ProviderKind) {
  const { manifest, grants } = plugin;
  return !!(plugin.enabled && !plugin.problem && !plugin.needsRegrant && plugin.services &&
    manifest.services?.providers?.some((item) => item.kind === kind) &&
    grants.includes(providerPermission(kind)));
}

/** 仅判断清单中谁必须选，版本、传递依赖和授权由宿主检查。 */
export function requiredDependencies({ services, permissions }: PluginManifest) {
  const required = new Set(permissions.required);
  return [
    ...(services?.requires ?? []).filter((item) => required.has('require:' + item.id))
      .map((item) => ({ ...item, kind: 'capability' as const })),
    ...(services?.subscribes ?? []).filter((item) => required.has(subscribedPermission(item)))
      .map((item) => ({ ...item, kind: 'event' as const })),
  ];
}

export function providerDependencyIssue(plugin: InstalledPlugin, rows: ExchangeBinding[] | null, error?: string) {
  const requirements = requiredDependencies(plugin.manifest);
  if (!requirements.length) return null;
  if (error) return '无法核对依赖，请刷新本机插件列表。';
  if (!rows) return '正在核对依赖…';
  for (const requirement of requirements) {
    const dep = rows.find((row) => row.consumerId === plugin.manifest.id &&
      row.kind === requirement.kind && row.id === requirement.id);
    if (!dep || !dep.required || dep.consumerRevision !== plugin.revision) {
      return '依赖信息已变化，请刷新本机插件列表。';
    }
    if (bindingUnavailable(dep, plugin.revision)) {
      return '「' + requirement.name + '」尚未就绪，请前往「插件协作」检查依赖。';
    }
  }
  return null;
}

export function invalidProviderReason(binding: ProviderBinding, plugins: InstalledPlugin[]) {
  const plugin = plugins.find((item) => item.manifest.id === binding.pluginId);
  if (!plugin) return '本机找不到此插件。';
  if (plugin.problem) return plugin.problem;
  if (!plugin.enabled) return '插件已停用，请先在「管理」中启用。';
  if (plugin.needsRegrant) return '插件需要重新授权。';
  if (!plugin.manifest.services?.providers?.some((item) => item.kind === binding.kind)) {
    return '当前版本不再提供这项服务。';
  }
  if (!plugin.grants.includes(providerPermission(binding.kind))) return '请先在「管理」中授权这项服务。';
  if (!plugin.services) return '本机暂时无法使用此插件的服务。';
  return '插件或授权已更改。';
}

export function grantedRoutes(manifest: PluginManifest, grants: string[]) {
  return manifest.services?.routes.filter((route) => grants.includes(routePermission(route))) ?? [];
}

export function activePluginAccount(plugin: InstalledPlugin) {
  const state = plugin.services;
  return state?.accounts.find(({ id }) => state.activeAccount === id);
}

/** 未授予的可选服务不触发登录提示。账号按整个插件选取，不跟随渠道同步。 */
export function pluginAccountIssue(plugin: InstalledPlugin): string | null {
  const { manifest, grants } = plugin;
  const accounts = manifest.services?.accounts;
  if (!accounts || !grants.includes(ACCOUNT_USE)) return null;
  if (manifest.modelProvider?.auth !== 'account' &&
      !grantedRoutes(manifest, grants).some((route) => route.useAccount)) return null;
  const current = activePluginAccount(plugin);
  const saved = plugin.services?.accounts ?? [];
  if (current?.needsLogin || (saved.length && saved.every((account) => account.needsLogin))) {
    const alternative = saved.some((account) => !account.needsLogin) ? '或切换账号' : '';
    return (accounts.oauth ? '账号已失效，请在「插件设置」重新登录' : '密钥已失效，请在「插件设置」更换密钥') + alternative;
  }
  if (current) return null;
  if (saved.length) return '请在「插件设置」选择可用账号';
  return accounts.oauth ? '请在「插件设置」登录账号' : '请在「插件设置」添加账号密钥';
}

export interface PluginPreview {
  manifest: PluginManifest;
  digest: string;
  current: InstalledPlugin | null;
  downgrade: boolean;
  migrationCompatible?: boolean;
  nativeProvides?: string[];
}

export type PluginChange = 'disable' | 'enable' | 'permissions' | 'rollback' | 'remove';

export interface PluginResult {
  output: string;
  elapsedMs: number;
  memoryBytes: number;
}

export const listPlugins = () => invoke<InstalledPlugin[]>('plugin_list');

/** 常驻界面只需要授权后的入口。此处不取完整清单、账号、设置或密钥状态。 */
export const listPluginUi = () => invoke<UiRegistration[]>('plugin_ui_list');

export function readPluginStore(entry: UiRegistration, key: string) {
  return invoke<{ key: string; version: string; exists: boolean; value: unknown }>('plugin_ui_store', {
    id: entry.pluginId, revision: entry.revision, contributionId: entry.contribution.id, key,
  });
}

export async function subscribePluginStores(listener: () => void) {
  const event = 'plugin-stores-changed';
  const stop = subscribeTauriEvent(event, () => listener());
  if (await waitForTauriSubscription(event)) return stop;
  stop();
  throw new Error('插件状态监听未就绪');
}

type UiTarget = { id: string; revision: string };

// 只通知当前可见的插件设置区。操作可能已提交多步中的一部分，即使最终失败或取消。
// 不广播插件清单变化，避免一次按钮点击触发其他界面重读密钥、重建入口。
const uiActions = new EventTarget();

export function subscribePluginUiActions(listener: (target: UiTarget) => void) {
  const handle = (event: Event) => listener((event as CustomEvent<UiTarget>).detail);
  uiActions.addEventListener('settled', handle);
  return () => uiActions.removeEventListener('settled', handle);
}

export function notifyPluginUiAction(target: UiTarget) {
  uiActions.dispatchEvent(new CustomEvent('settled', { detail: target }));
}

export const pluginUiServiceState = ({ id, revision }: UiTarget) =>
  invoke<ServiceState>('plugin_ui_service_state', { id, revision });

/** 只核验操作身份。草稿、消息、终端选区等输入留在对应界面。 */
export function checkPluginUiHost(entry: UiRegistration, operation: string, grant?: { permit: string; scope: string }) {
  return invoke<void>('plugin_ui_check_host', {
    id: entry.pluginId, revision: entry.revision, entry: entry.contribution.id, operation, ...grant,
  });
}

export function grantPluginUiOnce(entry: UiRegistration, operation: string, scope: string) {
  return invoke<string>('plugin_ui_grant_once', {
    id: entry.pluginId, revision: entry.revision, entry: entry.contribution.id, operation, scope,
  });
}

export function releasePluginUi(permit: string) {
  return invoke<void>('plugin_ui_release', { permit });
}

export async function runPluginUi(
  entry: UiRegistration,
  action: string,
  input: string,
  requestId: string,
) {
  const target = { id: entry.pluginId, revision: entry.revision };
  try {
    return await invoke<PluginResult>('plugin_ui_run', {
      ...target, contributionId: entry.contribution.id, action, input, requestId,
    });
  } finally {
    notifyPluginUiAction(target);
  }
}

// 桌面搜索可能在一轮渲染中同时打开记忆与插件设置。只合并这一轮的读取，
// 下一次刷新即使上个请求未返回也必须读新清单，避免复用已撤销的授权。
let settingsList: Promise<InstalledPlugin[]> | undefined;
export function listSettingsPlugins() {
  if (!settingsList) {
    settingsList = listPlugins();
    queueMicrotask(() => { settingsList = undefined; });
  }
  return settingsList;
}

// 桌面设置页会保留已挂载的模型分区。宿主确认写入后通知它重读，手动刷新时
// 共享这一次读取的结果，避免再触发系统密钥链弹窗。通知不含凭据或草稿。
const changes = new EventTarget();

export function subscribePluginChanges(listener: (plugins?: InstalledPlugin[]) => void) {
  const handle = (event: Event) => listener(event instanceof CustomEvent ? event.detail : undefined);
  changes.addEventListener('change', handle);
  return () => changes.removeEventListener('change', handle);
}

export function publishPluginList(plugins?: InstalledPlugin[]) {
  changes.dispatchEvent(plugins ? new CustomEvent('change', { detail: plugins }) : new Event('change'));
}

function notifyChange<T>(result: T): T {
  publishPluginList();
  return result;
}

export const pluginProviders = () => invoke<ProviderBinding[]>('plugin_providers');

/** 只撤回用户确认的整组选择，另一窗口有改动时整批重选。 */
export const pluginResetProviders = (bindings: ProviderBinding[]) =>
  invoke<ProviderBinding[]>('plugin_reset_providers', {
    expected: bindings.map(({ kind, selection }) => ({ kind, selection })),
  }).then(notifyChange);

/** 只提交确认时看到的选择和插件修订。切换不隐式安装、启用或修改权限。 */
export const pluginSelectProvider = (
  kind: ProviderKind,
  selection: string,
  target: { id: string; revision: string } | null,
) => invoke<ProviderBinding[]>('plugin_select_provider', {
  kind, selection, target: target && { id: target.id, revision: target.revision },
}).then(notifyChange);

/** 手机的系统文件选择器可能无法按自定义扩展名筛选，原样保留 SAF URI。
 * 不在 WebView 读入或缓存插件字节，安装时宿主会重新读文件并核对摘要。 */
export function choosePlugin(mobile: boolean, keepAlive: boolean, format?: PluginImporter) {
  const extensions = format ? format.extensions : ['marcel-plugin', 'zip'];
  return withForegroundKeepAlive(keepAlive, () =>
    open({
      title: format ? '选择要转换的插件' : '选择插件包',
      multiple: false,
      filters: mobile || !extensions.length ? undefined : [{ name: format ? '兼容插件' : 'Marcel 插件', extensions }],
    }),
  ).catch((err: unknown) => {
    // Android 取消系统选择器会抛错。普通安装、兼容导入、热重载均按桌面的空结果处理。
    if (isDialogCancelled(err)) return null;
    throw err;
  });
}

export const inspectPlugin = (path: string, requestId: string, importer?: PluginImportTarget) =>
  invoke<PluginPreview>('plugin_inspect', { path, requestId, ...(importer && { importer }) });

export const installPlugin = (
  path: string,
  preview: PluginPreview,
  grants: string[],
  requestId: string,
  importer?: PluginImportTarget,
  migrate = false,
) =>
  invoke<InstalledPlugin>('plugin_install', {
    path,
    ...(migrate && { migrate }),
    digest: preview.digest,
    expectedRevision: preview.current?.revision ?? null,
    grants,
    requestId,
    ...(importer && { importer }),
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

export async function configurePlugin(plugin: InstalledPlugin, change: ServiceChange, requestId: string) {
  try {
    return notifyChange(await invoke<InstalledPlugin>('plugin_configure', {
      ...target(plugin), change, requestId,
    }));
  } catch (err) {
    if (change.type !== 'addKey') throw err;
    // IPC 本身的错误可能包含序列化的参数，只保留供界面分流的错误类型。
    const { kind } = parseAppError(err);
    if (kind === 'PluginConflict') throw { kind, message: '插件已更改，请重新打开管理页。' };
    if (kind === 'Cancelled') throw { kind, message: '已取消' };
    throw new Error('无法保存账号密钥，请检查别名和设备密钥存储后重试。');
  }
}

/** 手机跳出应用时沿用文件选择器的临时保活。授权网址和浏览器回调均由宿主处理。 */
export const loginPlugin = (
  plugin: InstalledPlugin,
  label: string,
  requestId: string,
  keepAlive: boolean,
) => withForegroundKeepAlive(keepAlive, () =>
  invoke<InstalledPlugin>('plugin_login', { ...target(plugin), label, requestId }),
).then(notifyChange);

export const runPlugin = (
  plugin: InstalledPlugin,
  action: string,
  input: string,
  requestId: string,
) => invoke<PluginResult>('plugin_run', { ...target(plugin), action, input, requestId });

/** 取消可能早于宿主登记请求，也可能晚于原操作提交。只在未找到且原请求
 * 尚未结束时重试同一编号。操作最终是否成功仍以原请求为准。 */
export function cancelPendingPluginRequest(
  requestId: string,
  request: Promise<unknown>,
  onError?: (error: unknown) => void,
) {
  let settled = false;
  let interval = 25;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const finish = () => {
    settled = true;
    clearTimeout(timer);
  };
  void request.then(finish, finish);
  async function cancel() {
    if (settled) return;
    try {
      if (await invoke<boolean>('plugin_cancel', { requestId }) || settled) return;
    } catch (error) {
      if (!settled) onError?.(error);
      return;
    }
    timer = setTimeout(cancel, interval);
    interval = Math.min(interval * 2, 500);
  }
  void cancel();
}
