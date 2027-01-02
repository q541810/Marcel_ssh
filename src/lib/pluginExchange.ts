import type { UiContribution, UiNode } from './pluginUi';
import type { PluginManifest } from './localPlugins';
import { invoke } from '@tauri-apps/api/core';

export interface ExchangeDeclaration {
  id: string;
  name: string;
  /** 提供端填完整版本，使用端填接口版本范围。两者都与包版本无关。 */
  version: string;
}

interface ExchangeOutput extends ExchangeDeclaration {
  parameters?: Record<string, unknown>;
}

export type EventDispatch = 'collect' | 'first' | 'around';

interface EventDeclaration extends ExchangeDeclaration {
  /** 省略时为原有的单向事件，不能读取接收方的结果。 */
  dispatch?: EventDispatch;
}

export interface ExchangeServices {
  provides?: (ExchangeOutput & { op: number; returns?: Record<string, unknown> })[];
  requires?: ExchangeDeclaration[];
  publishes?: (EventDeclaration & ExchangeOutput & { returns?: Record<string, unknown> })[];
  subscribes?: (EventDeclaration & { op: number })[];
}

export type ExchangeKind = 'capability' | 'event' | 'component';

/** 宿主保留的协作身份，不是本机安装包。只能作为能力的调用方或提供方。 */
export const NATIVE_EXCHANGE_ID = 'native:marcel';

export interface ExchangeCandidate {
  pluginId: string;
  revision: string;
  name: string;
  version: string;
  /** 由宿主统一判断平台、接口版本和授权。不在前端实现第二套版本比较。 */
  problem: string | null;
}

interface ExchangeChange {
  consumerId: string;
  consumerRevision: string;
  kind: ExchangeKind;
  id: string;
  selection: string;
  pluginId: string | null;
  revision: string | null;
}

export interface ExchangeBinding extends ExchangeChange {
  dispatch?: EventDispatch;
  consumerName: string;
  /** 仅由宿主契约说明本机自动调用的数据范围和授权影响，不能取自候选插件。 */
  description?: string;
  name: string;
  version: string;
  required: boolean;
  granted: boolean;
  providerName: string | null;
  problem: string | null;
  /** 原选择有效，但依赖的插件尚未完成它自己的选择。无需重新绑定。 */
  waitingForDependencies: boolean;
  candidates: ExchangeCandidate[];
}

export function isNativeConsumer(row: ExchangeBinding) {
  return row.kind === 'capability' && row.consumerId === NATIVE_EXCHANGE_ID;
}

/** 设置和对话组合都只认当前修订已经连接、授权且依赖齐备的服务。 */
export function bindingUnavailable(dep: ExchangeBinding, revision: string | null | undefined) {
  return !dep.pluginId || !dep.revision || !dep.granted || !!dep.problem ||
    dep.waitingForDependencies || dep.consumerRevision !== revision;
}

export function componentExchange(ui: UiContribution[] = [], platform?: string, permissions?: PluginManifest['permissions']) {
  const imports = new Map<string, string>();
  const offers: ExchangeDeclaration[] = [];
  function visit(node?: UiNode) {
    if (!node) return;
    if (node.kind === 'component') {
      if (node.version) imports.set(node.id, node.version);
      Object.values(node.slots ?? {}).forEach(visit);
      visit(node.fallback);
    } else if (node.kind === 'outlet') visit(node.fallback);
    else if ((node.kind === 'row' || node.kind === 'stack') && Array.isArray(node.children)) node.children.forEach(visit);
  }
  for (const entry of ui) {
    if (platform && entry.platforms && !entry.platforms.includes(platform)) continue;
    if (entry.slot === 'ui.component' && entry.version && (!permissions ||
      permissions.required.includes('component.share:' + entry.id) || permissions.optional.includes('component.share:' + entry.id))) {
      offers.push({ id: entry.id, version: entry.version, name: entry.label });
    }
    visit(entry.inline);
    visit(entry.view);
    visit(entry.narrow);
  }
  return { imports, offers };
}

export function needsExchange(services?: ExchangeServices | null, ui?: UiContribution[]) {
  return !!(services?.requires?.length || services?.subscribes?.length || componentExchange(ui).imports.size);
}

export function hasExchange(services?: ExchangeServices | null, ui?: UiContribution[]) {
  return needsExchange(services, ui) || !!(services?.provides?.length || services?.publishes?.length || componentExchange(ui).offers.length);
}

export function canShareFiles(services: ExchangeServices) {
  return !!(services.requires?.length || services.publishes?.length);
}

export const dispatchModes = {
  collect: { label: '收集全部结果', detail: '按处理方的插件标识顺序逐个调用，收集每一份结果。' },
  first: { label: '取首个有效结果', detail: '按处理方的插件标识顺序逐个调用，收到首个非空结果后停止。' },
  around: {
    label: '环绕调用',
    detail: '处理方可读取和改写输入与结果，也可直接返回结果，跳过后续处理方和原服务。调用前按插件标识升序处理，返回时由已放行的处理方逆序处理。此调用不传文件。',
  },
} as const satisfies Record<EventDispatch, { label: string; detail: string }>;

/** 发布和响应扩展点会交换结果，不能沿用同名的单向事件权限。 */
export function publishedPermission(item: EventDeclaration) {
  return (item.dispatch ? 'point:' : 'publish:') + item.id;
}

export function subscribedPermission(item: EventDeclaration) {
  return (item.dispatch ? 'respond:' : 'subscribe:') + item.id;
}

/** 与宿主一致，只有授权和声明都匹配时才能加入组合或转发数据。 */
export function exchangeAccess(services: ExchangeServices | null | undefined, grants: string[]) {
  const publishes = services?.publishes?.filter((item) => grants.includes(publishedPermission(item))) ?? [];
  const subscribes = services?.subscribes?.filter((item) => grants.includes(subscribedPermission(item))) ?? [];
  const forward = publishes.length > 0 || !!services?.requires?.some(({ id }) => grants.includes('require:' + id));
  const receive = subscribes.length > 0 || !!services?.provides?.some(({ id }) => grants.includes('provide:' + id));
  return {
    forward, any: forward || receive,
    point: publishes.some((item) => item.dispatch),
    respond: subscribes.some((item) => item.dispatch),
  };
}

export const listPluginExchange = () => invoke<ExchangeBinding[]>('plugin_exchange_list');

/** 只提交用户核对过的双方修订和原选择令牌。失效或冲突后必须重新选择。 */
export function selectPluginExchange(binding: ExchangeBinding, target: ExchangeCandidate | null) {
  const { consumerId, consumerRevision, kind, id, selection } = binding;
  const change: ExchangeChange = {
    consumerId, consumerRevision, kind, id, selection,
    pluginId: target?.pluginId ?? null, revision: target?.revision ?? null,
  };
  return invoke<ExchangeBinding[]>('plugin_exchange_select', { change });
}
