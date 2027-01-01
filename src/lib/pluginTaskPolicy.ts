import { invoke } from '@tauri-apps/api/core';
import { newId } from './llmRegistry';
import { cancelPendingPluginRequest } from './localPlugins';
import type { AgentTask, JobInfo } from './types';

export type TaskTab = 'agents' | 'jobs';
export interface TaskOrder {
  provider: string;
  order: number[];
}

/** 不传整张卡片。把投影用作请求标识，命令输出或正文变化不会重复触发排序。 */
export function taskView(tab: TaskTab, tasks: AgentTask[], jobs: JobInfo[]): string {
  const items = tab === 'agents'
    ? tasks.map(({ status, parentTaskId }) => ({ status, subtask: !!parentTaskId }))
    : jobs.map(({ status }) => ({ status }));
  return items.length < 2 ? '' : JSON.stringify({ tab, items });
}

export async function requestTaskOrder(view: string, signal: AbortSignal) {
  if (!view || signal.aborted || !('__TAURI_INTERNALS__' in window)) return null;
  const requestId = newId();
  const payload = JSON.parse(view);
  const request = invoke<TaskOrder | null>('plugin_task_order', { requestId, view: payload });
  const cancel = () => cancelPendingPluginRequest(requestId, request);
  signal.addEventListener('abort', cancel, { once: true });
  try {
    const result = await request;
    if (!result) return null;
    // 后端已校验排列。交给 React 的卡片仍必须对应当前页的每一个位置。
    const count = payload.items.length;
    const order = result.order;
    if (!Array.isArray(order) || order.length !== count || new Set(order).size !== count
      || order.some((index) => !Number.isInteger(index) || index < 0 || index >= count)) {
      throw new Error('插件返回的卡片顺序不完整');
    }
    return result;
  } finally {
    signal.removeEventListener('abort', cancel);
  }
}
