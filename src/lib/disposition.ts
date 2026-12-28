import type { Disposition } from './types';

/**
 * 把任何来源的处置档位字符串归一到 {@link Disposition}。
 *
 * 旧版数据库 tool_calls_json 里的 risk_level 使用五档严重度，新记录使用四档。
 *
 * 认不出的值一律落到 `Approval`（保守：宁可多问一句），而不是抛错 —— 一条读不懂的
 * 历史记录不该让整个会话打不开。
 */
export function normalizeDisposition(raw: unknown): Disposition {
  switch (raw) {
    case 'Allow':
    case 'ReadOnly':
    case 'LowRisk':
      return 'Allow';
    case 'Approval':
    case 'Moderate':
      return 'Approval';
    case 'ForceApproval':
    case 'HighRisk':
    case 'Destructive':
      return 'ForceApproval';
    case 'Deny':
      return 'Deny';
    default:
      return 'Approval';
  }
}
