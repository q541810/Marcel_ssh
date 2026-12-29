import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { withForegroundKeepAlive } from './mobileBridge';
import { isPluginTool } from './toolCatalog';
import type { AgentMessage } from './types';

export interface PluginArtifact {
  id: string;
  name: string;
  mime: string;
  size: number;
  kind: 'image' | 'audio' | 'video' | 'file';
}

interface PluginArtifactInfo {
  file: PluginArtifact;
  previewPath: string | null;
}

/** 列表只有轻量描述，查看单个文件时才向宿主请求校验和预览。 */
export const listPluginArtifacts = () => invoke<PluginArtifact[]>('plugin_artifact_list');

// 历史可以来自另一台设备。只取宿主交付的文件 ID，绝不从消息中读路径、URL 或预览类型。
const artifactId = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const noArtifacts: readonly string[] = [];

export function pluginArtifactIds(message: AgentMessage): readonly string[] {
  const result = message.toolResult;
  if (
    message.role !== 'tool' || message.isExecuting || !result?.success || result.blocked
    || result.wasAborted || result.wasTimeout || result.metadata?.kind !== 'pluginArtifacts'
    || !isPluginTool(result.toolName) || !Array.isArray(result.metadata.files)
  ) return noArtifacts;

  const ids = new Set<string>();
  for (const file of result.metadata.files) {
    if (typeof file?.id === 'string' && artifactId.test(file.id)) ids.add(file.id);
  }
  return [...ids];
}

async function resolveInfo(id: string) {
  const { file, previewPath } = await invoke<PluginArtifactInfo>('plugin_artifact_info', { id });
  if (file.id !== id) throw new Error('附件信息与请求不符，请重试');
  // 普通文件只允许另存或分享。预览范围、文件头和实际类型统一由宿主核验。
  const previewSrc = previewPath && file.kind !== 'file'
    ? convertFileSrc(previewPath)
    : null;
  return { file, previewSrc };
}

// 宿主读取时会校验整个文件。同一时间出现的多个视图共用一次校验，离屏后不缓存路径。
const pending = new Map<string, ReturnType<typeof resolveInfo>>();

export function pluginArtifactInfo(id: string) {
  const current = pending.get(id);
  if (current) return current;
  const request: ReturnType<typeof resolveInfo> = resolveInfo(id).finally(() => {
    if (pending.get(id) === request) pending.delete(id);
  });
  pending.set(id, request);
  return request;
}

export const savePluginArtifact = (id: string, keepAlive: boolean) =>
  withForegroundKeepAlive(keepAlive, () => invoke<void>('plugin_artifact_save', { id }));

export const sharePluginArtifact = (id: string) => invoke<void>('plugin_artifact_share', { id });

// 同一附件可能同时显示在当前会话和历史详情，删除后一起撤下预览。
const removedListeners = new Set<(id: string) => void>();

export function onPluginArtifactRemoved(listener: (id: string) => void) {
  removedListeners.add(listener);
  return () => { removedListeners.delete(listener); };
}

export async function removePluginArtifact(id: string) {
  await invoke<void>('plugin_artifact_remove', { id });
  pending.delete(id);
  for (const listener of removedListeners) listener(id);
}
