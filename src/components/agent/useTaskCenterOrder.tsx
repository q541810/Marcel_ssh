import { useEffect, useMemo, useReducer, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import { subscribePluginChanges } from '@/lib/localPlugins';
import { requestTaskOrder, taskView, type TaskOrder, type TaskTab } from '@/lib/pluginTaskPolicy';
import type { AgentTask, JobInfo } from '@/lib/types';
import { getListedTasks } from '@/stores/agentStatusSelectors';

interface Decision {
  view: string;
  version: number;
  result?: TaskOrder;
  error?: string;
}

/** 桌面抽屉和手机面板共享。只调整当前页的展示顺序，不改 store、未读计数或任何操作。 */
export function useTaskCenterOrder(
  open: boolean,
  tab: TaskTab,
  tasks: Record<string, AgentTask>,
  jobs: Record<string, JobInfo>,
  mounted = true,
) {
  const agents = useMemo(() => mounted ? getListedTasks(tasks) : [], [tasks, mounted]);
  const allJobs = useMemo(
    () => mounted ? Object.values(jobs).sort((a, b) => b.startedAtMillis - a.startedAtMillis) : [],
    [jobs, mounted],
  );
  const [native, setNative] = useState(false);
  const [version, retry] = useReducer((n: number) => n + 1, 0);
  const [decision, setDecision] = useState<Decision | null>(null);
  const view = useMemo(() => open && !native ? taskView(tab, agents, allJobs) : '',
    [open, native, tab, agents, allJobs]);

  useEffect(() => {
    if (!open) {
      setNative(false);
      return;
    }
    return subscribePluginChanges(() => retry());
  }, [open]);

  useEffect(() => {
    setDecision(null);
    if (!view) return;
    const controller = new AbortController();
    const { signal } = controller;
    // 重新打开时，先让面板按入口对齐页签，避免把上次的隐藏页交给插件。
    queueMicrotask(async () => {
      if (signal.aborted) return;
      try {
        const result = await requestTaskOrder(view, signal);
        if (!signal.aborted) setDecision(result ? { view, version, result } : null);
      } catch (error) {
        if (!signal.aborted) setDecision({ view, version, error: getErrorMessage(error) });
      }
    });
    return () => controller.abort();
  }, [view, version]);

  const current = view && decision?.view === view && decision.version === version ? decision : null;
  const order = current?.result?.order;
  const canSort = (tab === 'agents' ? agents : allJobs).length >= 2;
  const orderBar = open && canSort && (native || current) ? (
    <div className="flex items-center gap-2 px-4 text-meta text-fg-secondary border-b border-edge-subtle">
      <span role="status" className="min-w-0 flex-1 py-2">
        <span className="line-clamp-2 wrap-anywhere" title={current?.error ?? current?.result?.provider}>
          {native ? '默认顺序' : current?.result
            ? <>由 <bdi>{current.result.provider}</bdi> 排序</>
            : <>已显示默认顺序。{current?.error || '任务排序插件不可用。'}</>}
        </span>
      </span>
      <button
        type="button"
        className="pressable focus-ring shrink-0 min-h-11 text-indigo-400"
        onClick={() => {
          setNative(!!current?.result);
          retry();
        }}
      >
        {native ? '使用插件排序' : current?.result ? '恢复默认顺序' : '重试'}
      </button>
    </div>
  ) : null;

  return {
    runningTasks: tab === 'agents' && order ? order.map((i) => agents[i]) : agents,
    jobList: tab === 'jobs' && order ? order.map((i) => allJobs[i]) : allJobs,
    orderBar,
  };
}
