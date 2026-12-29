import type { HostKeyMismatchData } from '@/lib/types';

/**
 * Best-effort extraction of a human-readable message from anything thrown by
 * Tauri invoke (string, Error, or structured `{ kind, message, data? }`).
 */
export function getErrorMessage(err: unknown): string {
  if (typeof err === 'string') return err;
  if (err instanceof Error) return err.message;
  if (err && typeof err === 'object') {
    const obj = err as Record<string, unknown>;
    if (typeof obj.message === 'string') return obj.message;
  }
  try {
    return JSON.stringify(err);
  } catch {
    return '未知错误';
  }
}

/** Agent 终态流事件只传一条字符串，可能同时带 AppError 和模型错误的标题。
 * 仅去掉开头的外层标题，服务端状态码、正文和换行原样保留。 */
export function formatAgentStreamError(message: string): string {
  if (message.startsWith('Config error: ')) return `配置错误：${message.slice('Config error: '.length)}`;
  const detail = message.replace(/^LLM error: /, '');
  return detail.startsWith('LLM ') || detail.startsWith('模型服务')
    ? detail
    : `LLM 错误：${detail}`;
}

export interface ParsedAppError {
  kind: string;
  message: string;
  data?: Record<string, unknown>;
}

/**
 * Parse a Tauri command error into its structured `{ kind, message, data }`
 * form. The Rust side serialises `AppError` this way (see error.rs) so the
 * frontend can branch on `kind` without string parsing.
 *
 * Returns `{ kind: 'Other', message }` if the error isn't in the expected
 * shape (e.g. a bare string or an `Error` thrown outside Tauri).
 */
export function parseAppError(err: unknown): ParsedAppError {
  if (err && typeof err === 'object') {
    const obj = err as Record<string, unknown>;
    if (typeof obj.kind === 'string' && typeof obj.message === 'string') {
      const data =
        obj.data && typeof obj.data === 'object'
          ? obj.data as Record<string, unknown>
          : undefined;
      return { kind: obj.kind, message: obj.message, data };
    }
  }
  return { kind: 'Other', message: getErrorMessage(err) };
}

/** Narrow a parsed AppError to a HostKeyMismatchData, or null if it isn't one. */
export function asHostKeyMismatch(e: ParsedAppError): HostKeyMismatchData | null {
  if (e.kind !== 'HostKeyMismatch' || !e.data) return null;
  const d = e.data as Partial<HostKeyMismatchData>;
  if (
    typeof d.host !== 'string' ||
    typeof d.port !== 'number' ||
    typeof d.storedAlgorithm !== 'string' ||
    typeof d.storedFingerprint !== 'string' ||
    typeof d.presentedAlgorithm !== 'string' ||
    typeof d.presentedFingerprint !== 'string'
  ) {
    return null;
  }
  return d as HostKeyMismatchData;
}
/**
 * 把错误展开成**用于上报/反馈**的完整文本：Error 取 stack（含消息与调用栈），
 * 字符串原样，其余对象转 JSON 形状。与 getErrorMessage 的分工：
 * getErrorMessage 给界面显示一行可读文案，describeError 给开发者完整现场。
 * 兜底界面的「复制错误信息」用的就是它。
 */
export function describeError(error: unknown): string {
  if (error instanceof Error) {
    return error.stack || error.message;
  }
  if (typeof error === 'string' && error) return error;
  try {
    return JSON.stringify(error, null, 2) ?? String(error);
  } catch {
    return String(error);
  }
}
