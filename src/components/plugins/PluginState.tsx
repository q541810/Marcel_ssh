import { useContext, useSyncExternalStore } from 'react';
import { getActiveRunningTasks } from '@/lib/agentStatus';
import { pluginPlatform, uiPlatformName, type UiState } from '@/lib/pluginUi';
import assets from '@/lib/pluginUiAssets.json';
import type { AgentStatus } from '@/lib/types';
import { onThemeWritten, visibleUiThemeScheme } from '@/lib/uiTheme';
import { useSessionStore } from '@/stores/sessionStore';
import { useTaskStore } from '@/stores/taskStore';
import { PluginUiRuntime } from './pluginUiRuntime';

function Platform() {
  const { mobile } = useContext(PluginUiRuntime);
  return uiPlatformName(pluginPlatform(mobile));
}

function Theme() {
  const scheme = useSyncExternalStore(onThemeWritten, visibleUiThemeScheme, visibleUiThemeScheme);
  return scheme === 'light' ? '浅色' : '深色';
}

function Connections() {
  return useSessionStore((s) => Object.values(s.sessions).filter((session) => session.status === 'connected').length);
}

function Tasks() {
  return useTaskStore((s) => getActiveRunningTasks(s.tasks).length);
}

const statuses: Record<AgentStatus, string> = {
  planning: '规划中', executing: '运行中', waiting_approval: '等待审批', awaiting_parent: '等待主任务',
  completed: '已完成', failed: '失败', cancelled: '已取消',
};

function CurrentTask() {
  return useTaskStore((s) => {
    const task = s.activeTaskId ? s.tasks[s.activeTaskId] : undefined;
    if (!task?.sessionId) return '空闲';
    return task.stopping ? '正在停止' : statuses[task.status];
  });
}

const readers = { platform: Platform, theme: Theme, connections: Connections, tasks: Tasks, currentTask: CurrentTask };

/** 先判断授权，再挂载相应的订阅。只渲染固定名称和摘要，不把状态塞进表单或脚本。 */
export function PluginState({ signal, allowed }: { signal: UiState; allowed: boolean }) {
  if (!Object.prototype.hasOwnProperty.call(readers, signal)) return null;
  const Value = readers[signal];
  return (
    <span className="inline-flex min-w-0 max-w-full items-center gap-1.5 text-meta text-fg-secondary"
      title={allowed ? undefined : '可在本机插件的权限设置中允许显示这项状态'}>
      <span className="truncate">{assets.states[signal]}</span>
      <span className="shrink-0 font-medium tabular-nums text-fg">
        {allowed ? <Value /> : '未授权'}
      </span>
    </span>
  );
}
