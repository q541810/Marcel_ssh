import { effectiveDefaultModelId, effectiveModelId } from '@/lib/llmRegistry';
import * as tauri from '@/lib/tauri';
import type { AgentConversation } from '@/lib/types';
import { useSettingsStore } from './settingsStore';

// 用户选完模型可以立刻点新建，此时设置还没保存完。按点选顺序记，不能按请求返回顺序记。
let latestChoice: { id: string } | null = null;
// 会话切换已生效、全局设置未能落盘时，仅在本次运行中为新对话保留这次选择。
let unsavedModelId: string | null = null;
let saving: Promise<void> | null = null;
const modelWrites = new Map<string, { modelId: string | null; written: Promise<void> }>();

export function pendingModelSelection(conversationId: string) {
  return modelWrites.get(conversationId);
}

/** 手动新建、首次发送、删除后自动补位共用创建时的模型，和后端使用同一份值。 */
export async function createMainConversation(
  sessionId: string,
  connectionId: string,
  title?: string,
): Promise<AgentConversation> {
  const registry = useSettingsStore.getState().settings.llmRegistry;
  const modelId = effectiveModelId(registry, latestChoice?.id ?? unsavedModelId) || null;
  const id = await tauri.agentCreateConversation(sessionId, title, modelId);
  const now = new Date().toISOString();
  return { id, connectionId, title: title ?? '新会话', createdAt: now, updatedAt: now, modelId };
}

async function saveLatest(choice: { id: string }, onWarning?: (message: string) => void) {
  // 快速从 A 换成 B 又换回 A，须等 B 保存完再判断 A 是否需要写回。
  if (saving) await saving;
  if (latestChoice !== choice) return;
  const settings = useSettingsStore.getState();
  const registry = settings.settings.llmRegistry;
  if (registry.lastUsedModelId === choice.id) {
    unsavedModelId = null;
    return;
  }
  // 未完成设置加载时 update 会跳过写入，和写入失败一样保留本次选择。
  let failed = !settings.loaded;
  if (settings.loaded) {
    saving = settings.update({ llmRegistry: { ...registry, lastUsedModelId: choice.id } })
      .catch((err) => {
        failed = true;
        console.error('[conversationStore] persist lastUsedModelId failed', err);
      });
    await saving;
    saving = null;
  }
  unsavedModelId = failed ? choice.id : null;
  if (failed && latestChoice === choice) {
    onWarning?.('模型已切换，新对话也会沿用。设置保存失败，重启后可能恢复旧模型。');
  }
}

export async function selectConversationModel(
  conversationId: string,
  modelId: string | null,
  apply: (effort: string | null) => void,
  onWarning?: (message: string) => void,
  scope?: 'conversationOnly',
) {
  // 组合指定的模型仅在选用时写入当前会话，写入过程中也不能被新建的会话继承。
  const choice = modelId && scope !== 'conversationOnly' ? { id: modelId } : null;
  if (choice) latestChoice = choice;
  // 只串行同一对话的写入。读档位可以并行，迟到的结果不得盖掉下一次点选。
  const previous = modelWrites.get(conversationId);
  const write = () => tauri.agentSetSessionModel(conversationId, modelId);
  const current = { modelId, written: previous ? previous.written.then(write, write) : write() };
  modelWrites.set(conversationId, current);
  try {
    await current.written;
    if (modelWrites.get(conversationId) !== current) return;
    const id = effectiveModelId(useSettingsStore.getState().settings.llmRegistry, modelId);
    const effort = id ? await tauri.agentGetSessionEffort(conversationId, id).catch(() => null) : null;
    if (modelWrites.get(conversationId) !== current) return;
    modelWrites.delete(conversationId);
    apply(effort);
    if (choice) await saveLatest(choice, onWarning);
  } finally {
    if (modelWrites.get(conversationId) === current) modelWrites.delete(conversationId);
    if (latestChoice === choice) latestChoice = null;
  }
}

/** 启动时未配置模型或原模型已被删除的对话可能还在用兜底值。全局选择更新前留住它。 */
export function keepExistingModels(
  conversations: Record<string, AgentConversation>,
  selectedId: string,
  modelId: string | null,
  markChanged: (id: string) => void,
) {
  const registry = useSettingsStore.getState().settings.llmRegistry;
  const previous = effectiveDefaultModelId(registry);
  if (!modelId || !previous || previous === modelId) return;
  const available = new Set(registry.models.map((m) => m.id));
  for (const conv of Object.values(conversations)) {
    if (conv.id === selectedId || conv.parentConversationId || (conv.modelId && available.has(conv.modelId))) continue;
    conversations[conv.id] = { ...conv, modelId: previous };
    markChanged(conv.id);
  }
}
