import { invoke } from '@tauri-apps/api/core';
import { newId } from './llmRegistry';
import { cancelPendingPluginRequest } from './localPlugins';
import type { PluginArtifact } from './pluginArtifacts';
import operations from './pluginServiceOperations.json';
import { subscribeTauriEvent, waitForTauriSubscription } from './tauriEvent';

export type ServiceOperation = keyof typeof operations;
export type ConversationService = Extract<ServiceOperation, `objects.${string}` | 'task.context'>;

/** 只由业务入口申请；不加入插件界面按钮的操作目录。 */
export function isConversationService(operation: ServiceOperation): operation is ConversationService {
  return operation.startsWith('objects.') || operation === 'task.context';
}

export function needsBoundConversation(operation: ServiceOperation, source?: string | null) {
  if (source != null) return true;
  return operations[operation].target === 'conversation' && operation !== 'chat.create' &&
    operation !== 'objects.list' && operation !== 'objects.open' && operation !== 'objects.create';
}

export const serviceEntryPrefix = '@invoke:';
export const serviceLabels = Object.fromEntries(
  Object.entries(operations).map(([operation, spec]) => [operation, spec.label]),
) as Record<ServiceOperation, string>;

export interface ServiceRequest {
  ticket: string;
  pluginId: string;
  pluginName: string;
  revision: string;
  operation: ServiceOperation;
  input: string;
  source: string;
  conversationId?: string | null;
}

const changed = 'plugin-service-changed';

/** 通知没有参数，只有本机宿主能提供实际的请求。一次回执失联也不能重新执行操作。 */
export function watchServiceRequests(
  update: (requests: ServiceRequest[]) => void,
  error: (message: string) => void,
) {
  let active = true;
  let sequence = 0;
  let waiting: ServiceRequest[] = [];
  const finished = new Map<string, 'sending' | 'cancel' | 'done'>();
  let unsubscribe: (() => void) | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;

  async function connect() {
    if (!active) return;
    unsubscribe?.();
    unsubscribe = subscribeTauriEvent<null>(changed, () => { void refresh(); });
    const ready = await waitForTauriSubscription(changed);
    if (!active) return;
    if (!ready) retry = setTimeout(connect, 5000);
    await refresh();
  }

  function resume() {
    if (document.visibilityState === 'visible') void refresh();
  }

  // 回执丢失后只发取消。重试时不再递归刷新，等待下一次事件或前台恢复。
  async function discard(ticket: string) {
    finished.set(ticket, 'sending');
    try {
      await invoke<void>('plugin_service_reply', { ticket, result: null });
      if (finished.has(ticket)) finished.set(ticket, 'done');
    } catch {
      if (active && finished.has(ticket)) finished.set(ticket, 'cancel');
    }
  }

  async function refresh() {
    if (!active) return;
    const version = ++sequence;
    try {
      const next = await invoke<ServiceRequest[]>('plugin_service_requests');
      if (!active || version !== sequence) return;
      const byTicket = new Map(next.map((item) => [item.ticket, item]));
      for (const [id, state] of finished) {
        if (!byTicket.has(id)) finished.delete(id);
        else if (state === 'cancel') void discard(id);
      }
      // 刷新不能挤走已经在核对的请求，也不能复活已关闭的目标。
      waiting = waiting.filter(({ ticket }) => byTicket.delete(ticket));
      for (const item of byTicket.values()) {
        if (!finished.has(item.ticket)) waiting.push(item);
      }
      update([...waiting]);
    } catch {
      if (!active || version !== sequence) return;
      for (const item of [...waiting]) reply(item.ticket, null);
      error('未能核对插件请求，已停止等待。请重试。');
    }
  }

  function reply(ticket: string, result: string | null) {
    if (!waiting.some((item) => item.ticket === ticket)) return;
    waiting = waiting.filter((item) => item.ticket !== ticket);
    finished.set(ticket, 'sending');
    if (active) update(waiting);
    void invoke<void>('plugin_service_reply', { ticket, result }).then(() => {
      if (finished.has(ticket)) finished.set(ticket, 'done');
    }, async () => {
      if (active) error('未能向插件交付结果。已提交的操作可能生效，请先核对。');
      if (finished.has(ticket)) await discard(ticket);
    }).finally(refresh);
  }

  document.addEventListener('visibilitychange', resume);
  void connect();
  return {
    reply,
    dispose() {
      active = false;
      document.removeEventListener('visibilitychange', resume);
      clearTimeout(retry);
      unsubscribe?.();
      for (const [id, state] of finished) if (state === 'cancel') void discard(id);
      for (const { ticket } of waiting) reply(ticket, null);
    },
  };
}

export const requestServicePermit = (ticket: string, scope: string) =>
  invoke<string>('plugin_service_permit', { ticket, scope });

export function setPluginTaskContext(request: {
  permit: string; id: string; revision: string; entry: string;
  sessionId: string; connectionId: string; conversationId: string; input: string;
}) {
  return invoke<string>('plugin_task_context', { request });
}

/** null 仅核对现有授权。允许上限包含本次，实际扣减与生存期由宿主管理。 */
export const serviceModelBudget = (ticket: string, selection: string, limit: number | null) =>
  invoke<boolean>('plugin_service_model_budget', { ticket, selection, limit });

type WebOperation = 'web.search' | 'web.fetch' | 'image.generate';
interface WebTarget {
  name: string;
  selection: string;
}
interface WebResponse {
  text: string;
  files: PluginArtifact[];
}

export function isWebService(operation: ServiceOperation): operation is WebOperation {
  return operation === 'web.search' || operation === 'web.fetch' || operation === 'image.generate';
}

/** 目标只留在本次确认的闭包里。插件永远拿不到授权票据、会话标识或附件描述。 */
export async function prepareWebService(request: {
  id: string;
  revision: string;
  entry: string;
  operation: WebOperation;
  input: string;
  conversationId: string;
  connectionId: string;
  permit: string;
}, signal: AbortSignal, deliver: (files: PluginArtifact[]) => void) {
  const expected = await invoke<WebTarget>('plugin_service_web_target', {
    request: { ...request, requestId: newId() },
  });
  return {
    target: expected.name,
    async perform() {
      if (signal.aborted) throw new DOMException('已取消', 'AbortError');
      const requestId = newId();
      const pending = invoke<WebResponse>('plugin_service_web_run', { request: { ...request, requestId, expected } });
      const stop = () => cancelPendingPluginRequest(requestId, pending);
      signal.addEventListener('abort', stop, { once: true });
      try {
        const { files, text } = await pending;
        if (!signal.aborted && files.length) deliver(files);
        return text;
      } finally {
        signal.removeEventListener('abort', stop);
      }
    },
  };
}
