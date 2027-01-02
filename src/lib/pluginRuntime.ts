import { invoke } from '@tauri-apps/api/core';
import { inspectPlugin, publishPluginList, type InstalledPlugin, type JobWait } from './localPlugins';

/** 只接收宿主的进度摘要。恢复用的数据不会经过 WebView。 */
export interface PluginJob {
  jobId: string;
  attempt: string;
  status: 'running' | 'pausing' | 'paused' | 'interrupted' | 'failed' | 'completed' | 'cancelled';
  progress?: number | null;
  updatedAt: number;
  waitFor?: JobWait;
  listening?: boolean;
  otherListener?: boolean;
  suspended?: boolean;
}

export type JobAction = 'start' | 'pause' | 'resume' | 'cancel' | 'clear';

export function runtimeLabel(runtime: string) {
  return runtime === 'ui' ? '纯界面' : runtime === 'javascript' ? 'JavaScript' : runtime;
}

export function runtimeFeatureLabel(key: string) {
  if (key === 'js.compat') return 'JavaScript 兼容接口（js.compat）';
  if (key === 'js.external') return 'JavaScript 外部代码（js.external）';
  return key;
}

export interface PluginDiagnostics {
  compatible: boolean;
  issue: string | null;
  catalog: {
    apiVersion: string;
    appVersion: string;
    platform: string;
    runtimes: string[];
    runtimeFeatures?: string[];
    externalCode?: { entry: string; engine: string; feature: string; requiredPermission: string; inheritsGrants: boolean };
    modules?: { step: string; scope: string; services: string; events: string };
    eventDispatch?: string[];
    around?: {
      step: string; servicePermission: string; publisherPermission: string; responderPermission: string;
      before: string; after: string; shortCircuit: boolean;
    };
    resources?: {
      network?: {
        step: string; permission: string; approvalBy: string[]; duration: string[]; useAccount: boolean;
        modelRoute: string; modelRequires: string[];
      };
      credentials?: {
        step: string; permission: string; defaultScope: string; accountScope: string; accountRequires: string[];
      };
      responseHeaders?: {
        step: string; field: string; permission: string; requiresResource: string; requires: string[];
        explicitNames: boolean; modelRequest: boolean;
      };
    };
    permissions: string[];
    providers: string[];
    hooks: string[];
    profileOnlyHooks: string[];
    automationEvents: string[];
    jobs: {
      permission: string;
      requires: string[];
      service?: { start: string[]; restore: boolean; background: boolean; route: string; routePermission: string };
    };
    uiComponents?: { slot: string; import: string; export: string };
    modelAuth: string[];
    modelStreamFormats: string[];
    uiSlots: Record<string, { label: string }>;
    uiAssets: { states: Record<string, string>; icons: Record<string, string> };
    hostOperations: Record<string, { label: string }>;
    limits: {
      maxPackageBytes: number;
      maxManifestBytes: number;
      maxBufferBytes: number;
      maxFileBytes: number;
      wasmLinearMemoryBytes: number;
      jsHeapBytes: number;
      jsStackBytes: number;
      jsImportDepth: number;
      executionSlots: number;
    };
  };
  records: {
    at: number;
    kind: string;
    elapsedMs: number;
    peakBytes: number | null;
    outcome: string;
  }[];
}

export interface PluginTarget {
  id: string;
  revision: string;
}

export function listPluginJobs({ id, revision }: PluginTarget) {
  return invoke<PluginJob[]>('plugin_jobs', { id, revision });
}

/** 传回用户看到的那次运行，防止旧窗口取消了同名的新任务。 */
export function changePluginJob(
  { id, revision }: PluginTarget, jobId: string, attempt: string | null, action: JobAction, input?: string,
) {
  return invoke<PluginJob[]>('plugin_job_change', {
    id, revision, jobId, attempt, action, ...(input !== undefined ? { input } : {}),
  });
}

export function pluginDiagnostics({ id, revision }: PluginTarget, clear = false) {
  return invoke<PluginDiagnostics>('plugin_diagnostics', { id, revision, clear });
}

export async function inspectPluginReload(plugin: InstalledPlugin, path: string, requestId: string) {
  const preview = await inspectPlugin(path, requestId);
  if (preview.manifest.id !== plugin.manifest.id) {
    throw new Error('插件标识不匹配，请选择当前插件的文件。其他插件可从「导入插件」安装。');
  }
  const current = preview.current;
  if (!current || current.manifest.id !== plugin.manifest.id || current.revision !== plugin.revision ||
      current.digest !== plugin.digest || !current.enabled || current.needsRegrant || current.problem) {
    throw { kind: 'PluginConflict', message: '插件已更改，请重新打开运行诊断。' };
  }
  return preview;
}

/** 仅供同一包重载，原授权包括已经发布的动态项。换包另走完整的替换确认流程。 */
export async function reloadPlugin(plugin: InstalledPlugin, path: string, requestId: string) {
  const result = await invoke<InstalledPlugin>('plugin_reload', {
    id: plugin.manifest.id, revision: plugin.revision, path, digest: plugin.digest, grants: plugin.grants, requestId,
  });
  publishPluginList();
  return result;
}
