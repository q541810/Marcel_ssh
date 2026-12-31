import { invoke } from '@tauri-apps/api/core';

export interface ExchangeDeclaration {
  id: string;
  name: string;
  /** 提供端填完整版本，使用端填接口版本范围。两者都与包版本无关。 */
  version: string;
}

interface ExchangeOutput extends ExchangeDeclaration {
  parameters?: Record<string, unknown>;
}

export interface ExchangeServices {
  provides?: (ExchangeOutput & { op: number; returns?: Record<string, unknown> })[];
  requires?: ExchangeDeclaration[];
  publishes?: ExchangeOutput[];
  subscribes?: (ExchangeDeclaration & { op: number })[];
}

export type ExchangeKind = 'capability' | 'event';

export interface ExchangeCandidate {
  pluginId: string;
  revision: string;
  name: string;
  version: string;
  /** 由宿主统一判断平台、接口版本和授权。不在前端实现第二套版本比较。 */
  problem: string | null;
}

interface ExchangeChange {
  consumerId: string;
  consumerRevision: string;
  kind: ExchangeKind;
  id: string;
  selection: string;
  pluginId: string | null;
  revision: string | null;
}

export interface ExchangeBinding extends ExchangeChange {
  consumerName: string;
  name: string;
  version: string;
  required: boolean;
  granted: boolean;
  providerName: string | null;
  problem: string | null;
  /** 原选择有效，但依赖的插件尚未完成它自己的选择。无需重新绑定。 */
  waitingForDependencies: boolean;
  candidates: ExchangeCandidate[];
}

export function needsExchange(services?: ExchangeServices | null) {
  return !!(services?.requires?.length || services?.subscribes?.length);
}

export function hasExchange(services?: ExchangeServices | null) {
  return needsExchange(services) || !!(services?.provides?.length || services?.publishes?.length);
}

export function canShareFiles(services: ExchangeServices) {
  return !!(services.requires?.length || services.publishes?.length);
}

export const listPluginExchange = () => invoke<ExchangeBinding[]>('plugin_exchange_list');

/** 只提交用户核对过的双方修订和原选择令牌。失效或冲突后必须重新选择。 */
export function selectPluginExchange(binding: ExchangeBinding, target: ExchangeCandidate | null) {
  const { consumerId, consumerRevision, kind, id, selection } = binding;
  const change: ExchangeChange = {
    consumerId, consumerRevision, kind, id, selection,
    pluginId: target?.pluginId ?? null, revision: target?.revision ?? null,
  };
  return invoke<ExchangeBinding[]>('plugin_exchange_select', { change });
}
