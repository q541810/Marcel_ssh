import type { AgentMessage } from './types';
import { isPluginTool } from './toolCatalog';

type CardValue = string | number | boolean | CardValue[] | { [key: string]: CardValue };

/** 历史可能来自其他设备。只解析展示字段和绑定键，不从历史接受组件、回调或路径。 */
export interface PluginMessageCard {
  pluginId: string;
  renderer: string;
  type: string;
  title: string;
  text: string;
  ref?: string;
  fields?: Record<string, CardValue>;
}

const id = (v: unknown): v is string =>
  typeof v === 'string' && /^[a-z](?:[a-z0-9._-]*[a-z0-9])?$/.test(v);
const publicId = (v: unknown): v is string =>
  id(v) && !/(?:^|[^a-f0-9])[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}(?![a-f0-9])/.test(v) &&
  !/(?:^|\.)(?:sk-|ghp_|github_pat_|xoxb-|xoxp-)[a-z0-9_-]{8,}/.test(v);
const printable = (v: unknown): v is string =>
  typeof v === 'string' && !/[\u061c\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff]/u.test(v)
  && !/\p{Cc}/u.test(v.replace(/[\n\r\t]/g, ''));

const reserved = new Set([
  'path', 'uri', 'handle', 'base64', 'files', 'file', 'bytes', 'output', 'reasoning', 'metadata',
  'session', 'account', 'prototype', 'constructor',
]);

function fieldsOnly(value: unknown): value is NonNullable<PluginMessageCard['fields']> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  // 与宿主 JSON 解析的嵌套深度一致，异常历史只保留原始结果。
  function visible(v: unknown, level: number): boolean {
    if (level >= 128) return false;
    if (Array.isArray(v)) return v.every((item) => visible(item, level + 1));
    if (v && typeof v === 'object') return Object.entries(v)
      .every(([key, item]) => id(key) && !reserved.has(key) && visible(item, level + 1));
    return printable(v) || Number.isFinite(v) || typeof v === 'boolean';
  }
  return visible(value, 0);
}

function cardEnvelope(message: AgentMessage) {
  const result = message.toolResult;
  const meta = result?.metadata;
  if (message.role !== 'tool' || message.isExecuting || message.modelApproval?.status === 'checking' ||
      !result?.success || result.blocked || result.wasAborted || result.wasTimeout || !isPluginTool(result.toolName) ||
      (meta?.kind !== 'pluginCard' && meta?.kind !== 'pluginArtifacts') ||
      !meta.card || typeof meta.card !== 'object' || Array.isArray(meta.card)) return;
  const { pluginId, renderer, toolName, type, title, text, ref, fields } = meta.card as Record<string, unknown>;
  if (!id(pluginId) || !publicId(type) || typeof renderer !== 'string' || !/^[a-f0-9]{64}$/.test(renderer) ||
      (ref !== undefined && !publicId(ref)) ||
      toolName !== result.toolName || typeof toolName !== 'string' ||
      !toolName.startsWith('plugin__' + pluginId.slice(0, 16).replace(/[^a-z0-9]/g, '_') + '__') ||
      typeof title !== 'string' || !title || typeof text !== 'string' || !text ||
      (fields !== undefined && (!fields || typeof fields !== 'object' || Array.isArray(fields)))) return;
  return { pluginId, renderer, type, title, text, ref, fields };
}

/** 每次流式更新都会重算折叠和分组。只判断是否需要保留这一行，不遍历旧报告。 */
export function hasPluginCard(message: AgentMessage): boolean {
  return !!cardEnvelope(message);
}

/** 显示时按当前结果完整校验。同步、恢复、重发都不复用之前的正文或授权。 */
export function pluginMessageCard(message: AgentMessage): PluginMessageCard | undefined {
  const card = cardEnvelope(message);
  if (!card) return;
  const { title, text, fields } = card;
  if (!printable(title) || !title.trim() || /[\r\n\t]/.test(title) || !printable(text) || !text.trim() ||
      (fields !== undefined && !fieldsOnly(fields))) return;
  return { ...card, fields };
}

/** 加工记录只供宿主与原输出并排回看。同步来的历史同样不能指定脚本、路径或渲染器。 */
export function pluginProcessedOutput(message: AgentMessage) {
  const result = message.toolResult;
  const meta = result?.metadata;
  const record = meta?.pluginOutput;
  if (!record || typeof record !== 'object' || Array.isArray(record) ||
      message.role !== 'tool' || message.isExecuting || message.modelApproval?.status === 'checking' ||
      !result?.success || result.blocked || result.wasAborted || result.wasTimeout ||
      message.imagePaths?.length || meta?.files || meta?.kind === 'pluginArtifacts') return;
  if (!['job_list', 'web_search', 'http_get'].includes(result.toolName) &&
      !(isPluginTool(result.toolName) && typeof meta?.publicText === 'string')) return;
  const { plugins, text } = record as Record<string, unknown>;
  if (!Array.isArray(plugins) || !plugins.length || !plugins.every(id) || !printable(text) || !text.trim()) return;
  return { authors: plugins.join(' → '), text };
}
