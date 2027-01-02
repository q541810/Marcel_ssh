import { invoke } from '@tauri-apps/api/core';
import { decideSaveAction, type SaveAction } from './editorModel';
import { getErrorMessage } from './errors';
import { newId } from './llmRegistry';
import { cancelPendingPluginRequest } from './localPlugins';
import { DEFAULT_FILE_ORDER, FILE_ORDER_FIELDS, type FileOrderKey } from './sftpFileOpen';

/** 只有纯浏览器和无窗口的单测没有模块宿主。宿主报错不能改走本地实现。 */
export function hasModuleHost() {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

async function callModule(id: string, input: Record<string, unknown>, signal: AbortSignal) {
  if (signal.aborted) throw signal.reason;
  const requestId = newId();
  const request = invoke<unknown>('plugin_module_call', { id, arguments: input, requestId });
  const cancel = () => cancelPendingPluginRequest(requestId, request);
  signal.addEventListener('abort', cancel, { once: true });
  try {
    const result = await request;
    // 取消和原请求可能交错返回。即使宿主已提交结果，也不能再据此执行后续操作。
    if (signal.aborted) throw signal.reason;
    return result;
  } catch (err) {
    throw new Error(getErrorMessage(signal.aborted ? signal.reason : err));
  } finally {
    signal.removeEventListener('abort', cancel);
  }
}

function singleField(result: unknown, key: string): unknown {
  if (!result || typeof result !== 'object' || Array.isArray(result)) return;
  const fields = Object.keys(result);
  if (fields.length === 1 && fields[0] === key) return (result as Record<string, unknown>)[key];
}

function isFileOrderKey(key: unknown): key is FileOrderKey {
  if (!key || typeof key !== 'object' || Array.isArray(key)) return false;
  const fields = Object.keys(key);
  const { field, descending } = key as Record<string, unknown>;
  return fields.length === 2 && fields.includes('field') && fields.includes('descending') &&
    FILE_ORDER_FIELDS.some((allowed) => field === allowed) && typeof descending === 'boolean';
}

/** 只询问排序规则，连条目对象、目录身份都不交给插件。 */
export async function requestFileOrder(
  showHidden: boolean, count: number, signal: AbortSignal,
): Promise<readonly FileOrderKey[]> {
  if (!hasModuleHost()) return DEFAULT_FILE_ORDER;
  const result = await callModule('marcel.files.order', { showHidden, count }, signal);
  const keys = singleField(result, 'keys');
  if (!Array.isArray(keys) || !keys.length || keys.length > FILE_ORDER_FIELDS.length ||
      !keys.every(isFileOrderKey) || new Set(keys.map((key) => key.field)).size !== keys.length) {
    throw new Error('文件排序模块返回的规则无效');
  }
  return keys;
}

export async function requestSaveAction(
  remoteMtime: number | null, loadedMtime: number, signal: AbortSignal,
): Promise<SaveAction> {
  if (!hasModuleHost()) return decideSaveAction(remoteMtime, loadedMtime);
  const result = await callModule('marcel.editor.save', { remoteMtime, loadedMtime }, signal);
  const action = singleField(result, 'action');
  if (action !== 'save' && action !== 'conflict' && action !== 'cancel') {
    throw new Error('保存模块返回的操作无效');
  }
  return decideSaveAction(remoteMtime, loadedMtime, action);
}

export async function requestModelCandidate(models: readonly { vision?: boolean }[], signal: AbortSignal) {
  const candidates = models.map(({ vision }) => ({ vision: !!vision }));
  const result = await callModule('marcel.conversation.model', { candidates }, signal);
  const candidate = singleField(result, 'candidate');
  if (typeof candidate !== 'number' || !Number.isInteger(candidate) || candidate < 0 || candidate >= candidates.length) {
    throw new Error('选模模块返回的候选序号无效');
  }
  return candidate;
}
