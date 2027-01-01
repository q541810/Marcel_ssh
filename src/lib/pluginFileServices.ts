import { invoke } from '@tauri-apps/api/core';
import { cancelPendingPluginRequest, type ProviderKind } from './localPlugins';
import { newId } from './llmRegistry';

export type FileServiceKind = Extract<ProviderKind, 'filePreview' | 'fileEdit' | 'fileTransfer'>;
export type TextServiceKind = Exclude<FileServiceKind, 'fileTransfer'>;
export type FileTransferDirection = 'upload' | 'download';
export interface FileTransferPlan {
  name: string;
  verify?: () => Promise<void>;
}

/** 仅供 Marcel 的确认界面核对，绝不传给插件。 */
export interface FileServiceTarget {
  sessionId: string;
  generation: string;
  kind: FileServiceKind;
  pluginId: string;
  name: string;
  selection: string;
  revision: string;
}

export type FileServiceInput =
  | { name: string; text: string }
  | { name: string; direction: FileTransferDirection };

/** Rust 已按服务校验字段互斥、文件名和授权。 */
export type FileServiceResult = { text: string } | { html: string } | { name?: string } | { deny: string };

export function checkFileService(sessionId: string, kind: FileServiceKind, expected?: FileServiceTarget) {
  // 纯浏览器演示没有本机插件或文件系统。宿主的任何调用错误都必须中止操作。
  if (!('__TAURI_INTERNALS__' in window)) return Promise.resolve(null);
  return invoke<FileServiceTarget | null>('plugin_check_file_service', { sessionId, kind, expected });
}

export async function runFileService(expected: FileServiceTarget, input: FileServiceInput, signal: AbortSignal) {
  if (signal.aborted) throw new Error('文件操作已取消');
  const requestId = newId();
  const task = invoke<FileServiceResult>('plugin_file_service', { expected, input, requestId });
  const cancel = () => cancelPendingPluginRequest(requestId, task);
  signal.addEventListener('abort', cancel, { once: true });
  try {
    return await task;
  } finally {
    signal.removeEventListener('abort', cancel);
  }
}
