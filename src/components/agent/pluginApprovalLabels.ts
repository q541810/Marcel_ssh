import { isWorkflowApproval } from '@/lib/toolCatalog';
import type { ToolCallInfo } from '@/lib/types';

// 对齐宿主的清单标签校验。保留正常的双向文本和表情组合字符。
export const HIDDEN_FORMATTING = /[\u061c\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff]/gu;

export function singleLine(value: unknown): value is string {
  return typeof value === 'string' && !!value.trim() && !/\p{Cc}/u.test(value) &&
    value.search(HIDDEN_FORMATTING) === -1;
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
