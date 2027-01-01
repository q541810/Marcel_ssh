import { invoke } from '@tauri-apps/api/core';
import type { ExchangeBinding, ExchangeCandidate } from './pluginExchange';
import type { InstalledPlugin } from './localPlugins';

export interface DependencyStep {
  binding: ExchangeBinding;
  status: 'ready' | 'connect' | 'optional' | 'unauthorized' | 'ambiguous' | 'missing'
    | 'incompatible' | 'stale' | 'cycle' | 'blocked';
  target: ExchangeCandidate | null;
  detail: string;
}

export interface DependencyPlan {
  fingerprint: string;
  /** 按此方案应用后，根插件的必需项能否全部就绪。 */
  ready: boolean;
  steps: DependencyStep[];
}

export function inspectPluginDependencies(plugin: InstalledPlugin) {
  return invoke<DependencyPlan>('plugin_dependency_plan', {
    id: plugin.manifest.id, revision: plugin.revision,
  });
}

/** 不回传候选和选择项。宿主在一次写入中重新核对整个依赖关系。 */
export function applyPluginDependencies(plugin: InstalledPlugin, fingerprint: string) {
  return invoke<ExchangeBinding[]>('plugin_dependency_apply', {
    id: plugin.manifest.id, revision: plugin.revision, fingerprint,
  });
}
