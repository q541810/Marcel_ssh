import { isWorkflowApproval, isWorkflowTool, toolSpec } from '@/lib/toolCatalog';
import { canChainTool, isToolCallTarget } from '@/lib/pluginServiceGrants';
import type { PluginRouteSnapshot } from '@/lib/pluginNetwork';
import { serviceLabels, type ServiceOperation } from '@/lib/pluginServices';
import type { ToolCallInfo } from '@/lib/types';

// 对齐宿主的清单标签校验。保留正常的双向文本和表情组合字符。
export const HIDDEN_FORMATTING = /[\u061c\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff]/gu;

export function singleLine(value: unknown): value is string {
  return typeof value === 'string' && !!value.trim() && !/\p{Cc}/u.test(value) &&
    value.search(HIDDEN_FORMATTING) === -1;
}

export type PluginApprovalMetadata = {
  kind: 'pluginApproval';
  pluginId: string;
  pluginName: string;
  pluginVersion: string;
  toolId: string;
  toolName: string;
  routes: PluginRouteSnapshot[];
  serviceRequests?: ServiceOperation[];
  toolRequests?: string[];
  storage: boolean;
  filesRead: boolean;
  filesWrite: boolean;
  handoff?: 'data' | 'files';
};

function identifier(value: unknown): value is string {
  return typeof value === 'string' && /^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/.test(value);
}

function readableKeys(keys: unknown, kind: 'query' | 'path' | 'header') {
  if (keys === undefined) return true;
  if (!Array.isArray(keys)) return false;
  const seen = new Set<string>();
  for (const key of keys) {
    if (!singleLine(key) || /^(?:\s|[\u200c-\u200d]|[\ufe00-\ufe0f])+$/u.test(key)) return false;
    if (kind === 'header' && !/^[a-zA-Z0-9-]+$/.test(key)) return false;
    if (kind === 'path' && !/^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/.test(key)) return false;
    const canonical = kind === 'header' ? key.toLowerCase() : key;
    if (seen.has(canonical)) return false;
    seen.add(canonical);
  }
  return true;
}

function readableEndpoint(value: unknown): boolean {
  if (!singleLine(value)) return false;
  try {
    const url = new URL(value);
    return (url.protocol === 'https:' || url.protocol === 'http:') &&
      !url.username && !url.password && !url.search && !url.hash;
  } catch {
    return false;
  }
}

// 只读这次操作的宿主快照。不能从模型参数、截短的注册名、当前已安装的另一版插件补全。
export function hasSnapshot(value?: ToolCallInfo['metadata']): value is PluginApprovalMetadata {
  const caller = value?.pluginId;
  return value?.kind === 'pluginApproval' && identifier(caller) &&
    [value.pluginName, value.pluginVersion, value.toolId, value.toolName].every(singleLine) &&
    typeof value.storage === 'boolean' && typeof value.filesRead === 'boolean' &&
    (value.handoff === undefined || value.handoff === 'data' ||
      (value.handoff === 'files' && value.filesRead)) &&
    (value.serviceRequests === undefined || (Array.isArray(value.serviceRequests) &&
      value.serviceRequests.every((op) => typeof op === 'string' && Object.prototype.hasOwnProperty.call(serviceLabels, op)) &&
      new Set(value.serviceRequests).size === value.serviceRequests.length)) &&
    (value.toolRequests === undefined || (Array.isArray(value.toolRequests) &&
      value.toolRequests.every((name) => isToolCallTarget(name, caller)) &&
      new Set(value.toolRequests).size === value.toolRequests.length)) &&
    typeof value.filesWrite === 'boolean' && Array.isArray(value.routes) &&
    value.routes.every((route) => route && (route.method === 'GET' || route.method === 'POST') &&
      readableEndpoint(route.endpoint) && typeof route.useAccount === 'boolean' &&
      readableKeys(route.queryKeys, 'query') && readableKeys(route.pathKeys, 'path') &&
      readableKeys(route.headerKeys, 'header') &&
      (route.bodyFormat === undefined || (route.method === 'POST' &&
        (route.bodyFormat === 'binary' || route.bodyFormat === 'form'))) &&
      (route.cookies === undefined || typeof route.cookies === 'boolean') &&
      (route.stream === undefined || (!route.cookies && (route.stream === 'http' ||
        (route.stream === 'websocket' && route.method === 'GET')))));
}

// 只验证 JSON 形状，实际展示必须使用原始字符串，避免破坏整数精度。
function objectJson(raw: unknown): raw is string {
  if (typeof raw !== 'string') return false;
  try {
    const parsed: unknown = JSON.parse(raw);
    return !!parsed && typeof parsed === 'object' && !Array.isArray(parsed);
  } catch {
    return false;
  }
}

/** 调用和交付分开授权。缺失任一方身份、实际参数或待交付文本时禁用确认。 */
export function toolTransferApproval({ name: workflow, metadata, arguments: args }: ToolCallInfo) {
  if (!isWorkflowApproval(workflow, metadata)) return undefined;
  const { action, pluginId, requester, recipient } = metadata;
  if (action !== 'toolInvoke' && action !== 'toolShare') return undefined;
  const { name, argumentsJson, preview } = args ?? {};
  if (!isToolCallTarget(name, pluginId) || !objectJson(argumentsJson) ||
      !hasSnapshot(requester) || requester.pluginId !== pluginId ||
      (requester.toolRequests && !requester.toolRequests.includes(name))) return null;
  if (recipient !== undefined && !hasSnapshot(recipient)) return null;
  if (name.startsWith('plugin:')) {
    if (!recipient || name !== `plugin:${recipient.pluginId}:${recipient.toolId}`) return null;
  } else if (recipient && (!toolSpec(name)?.web || recipient.pluginId === pluginId)) return null;
  if (action === 'toolShare' ? typeof preview !== 'string' || !preview.trim() : preview !== undefined) return null;
  return { name, argumentsJson, requester, recipient, preview: typeof preview === 'string' ? preview : undefined };
}

/** 按本轮顺序逐个核对接收方。前置拒绝会阻止查询，后置拒绝仅跳过加工。 */
export function toolChainApproval({ name: workflow, metadata, arguments: args }: ToolCallInfo) {
  if (!isWorkflowApproval(workflow, metadata) || metadata.action !== 'toolChain') return undefined;
  const { name, phase, plugins, argumentsJson, text } = args ?? {};
  const { recipients, pluginId } = metadata;
  if (!canChainTool(name) ||
      !Array.isArray(plugins) || plugins[0] !== pluginId || !plugins.every(identifier) ||
      new Set(plugins).size !== plugins.length || !Array.isArray(recipients) ||
      recipients.length !== plugins.length || !recipients.every(hasSnapshot) ||
      !recipients.every((entry, i) => entry.pluginId === plugins[i] && entry.toolId === 'toolChain')) return null;
  if (phase === 'before' && objectJson(argumentsJson) && text === undefined) {
    return { name, recipients, before: true, content: argumentsJson };
  }
  if (phase === 'after' && typeof text === 'string' && text.trim() && argumentsJson === undefined) {
    return { name, recipients, before: false, content: text };
  }
  return null;
}

type ModelTarget = { channel: string; model: string; service: string };

function modelTarget(value: unknown): value is ModelTarget {
  if (!value || typeof value !== 'object') return false;
  const target = value as Record<string, unknown>;
  return [target.channel, target.model, target.service].every(singleLine);
}

/** 是否允许提交与展示的目标取自同一份宿主快照。 */
export function routeApproval(toolCall: ToolCallInfo) {
  if (!isWorkflowApproval(toolCall.name, toolCall.metadata) || toolCall.metadata.action !== 'routeModel') {
    return undefined;
  }
  const { from, to, phase, status } = toolCall.arguments ?? {};
  if (!modelTarget(from) || !modelTarget(to)) return null;
  if (phase === 'initial' && status === undefined) return { from, to, status: undefined };
  if (phase === 'retry' && (status === 429 || status === 503)) return { from, to, status };
  return null;
}

export function continuationApproval(toolCall: ToolCallInfo) {
  if (!isWorkflowApproval(toolCall.name, toolCall.metadata) || toolCall.metadata.action !== 'continueTask') {
    return undefined;
  }
  const reason = toolCall.arguments?.reason;
  return typeof reason === 'string' && singleLine(reason.replace(/[\r\n\t]/g, ' '))
    ? { reason } : null;
}

/** 明确告知会产生新请求的操作。两端都要核实依据，不能用全局回车快捷批准。 */
export function workflowConfirmation(toolCall: ToolCallInfo) {
  if (!isWorkflowTool(toolCall.name)) return undefined;
  if (!isWorkflowApproval(toolCall.name, toolCall.metadata)) return { label: '无法确认', disabled: true };
  const transfer = toolTransferApproval(toolCall);
  if (transfer !== undefined) return {
    label: toolCall.metadata.action === 'toolInvoke' ? '允许调用' : '分享结果',
    disabled: transfer === null,
  };
  const chain = toolChainApproval(toolCall);
  if (chain !== undefined) return {
    label: chain === null ? '无法确认' : chain.before ? '分享参数' : '分享结果',
    disabled: chain === null,
  };
  const route = routeApproval(toolCall);
  if (route !== undefined) return { label: '同意切换', disabled: route === null };
  const continuation = continuationApproval(toolCall);
  if (continuation !== undefined) return { label: '同意继续', disabled: continuation === null };
  return undefined;
}
