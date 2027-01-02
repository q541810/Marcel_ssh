import { getErrorMessage } from '@/lib/errors';
import {
  effectiveDefaultModelId, effectiveModelId, findChannel, findModel, isPluginChannel,
  normalizeRoutingModelIds, retainRoutingModelIds,
} from '@/lib/llmRegistry';
import { listPlugins } from '@/lib/localPlugins';
import { hasModuleHost, requestModelCandidate } from '@/lib/pluginModules';
import * as tauri from '@/lib/tauri';
import type { AgentConversation, LlmRegistry } from '@/lib/types';
import { pluginChannelStatus } from '@/lib/useModelPlugins';
import { useSessionStore } from './sessionStore';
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

interface CreationGuard {
  signal: AbortSignal;
  current: () => void;
  verify?: () => Promise<void>;
  supersede?: () => void;
  automatic?: boolean;
}

const creating = new Map<string, { automatic: boolean; supersede?: () => void }>();

/** 只取消该标签正在等待绑定的新对话，不影响其他标签及插件独立创建的历史。 */
export function supersedePendingBinding(sessionId: string | null) {
  if (!sessionId) return;
  const pending = creating.get(sessionId);
  if (!pending?.supersede) return;
  creating.delete(sessionId);
  pending.supersede();
}

function initialModel(registry: LlmRegistry) {
  return effectiveModelId(registry, latestChoice?.id ?? unsavedModelId) || null;
}

function approvedModels(state: ReturnType<typeof useSettingsStore.getState>) {
  const registry = state.settings.llmRegistry;
  const primary = initialModel(registry);
  if (!primary) return [];
  const extras = normalizeRoutingModelIds(registry.routingModelIds, registry.models);
  const available = [primary, ...extras.filter((id) => id !== primary)].flatMap((id) => {
    const model = findModel(registry, id)!;
    const channel = findChannel(registry, model.channelId);
    if (!channel?.enabled || state.channelRecovery[channel.id]) return [];
    // 普通渠道换密钥时 ID、地址与有无密钥均可能不变；插件渠道则按供应商版本复核。
    const credentialVersion = isPluginChannel(channel) ? undefined : state.channelCredentialVersions[channel.id] ?? 0;
    return [{ model, channel, credentialVersion }];
  });
  // 暂不可用的首选不能让额外候选递补成 0 号。没有可选项时保留原来的创建方式。
  return available[0]?.model.id === primary ? available : [];
}

/** 序号与真实目标的对应关系仅保存在本机，直到提交建库前都不能用新列表解释旧序号。 */
function watchModels(
  state: ReturnType<typeof useSettingsStore.getState>, approved: ReturnType<typeof approvedModels>, controller: AbortController,
) {
  const registry = state.settings.llmRegistry;
  const ids = approved.map(({ model }) => model.id);
  // 首选也要按同样的目标规则复核，不能仅凭 ID 接受已改址的渠道。
  const targets = { ...registry, routingModelIds: ids };
  const checkModels = () => {
    const current = useSettingsStore.getState();
    const next = approvedModels(current);
    if (next.length !== ids.length || next.some(({ model, credentialVersion }, i) =>
      model.id !== ids[i] || !!model.vision !== !!approved[i].model.vision
      || credentialVersion !== approved[i].credentialVersion)
      || retainRoutingModelIds(targets, current.settings.llmRegistry).length !== ids.length) {
      controller.abort(new Error('可选模型已变化，请重试'));
    }
  };
  return { checkModels, stop: useSettingsStore.subscribe(checkModels) };
}

async function chooseModel(approved: ReturnType<typeof approvedModels>, signal: AbortSignal) {
  try {
    // 普通渠道无须读取插件目录；插件渠道沿用设置页的供应商、权限和凭据检查。
    const plugins = approved.some(({ channel }) => isPluginChannel(channel)) ? await listPlugins() : [];
    const candidates = approved.filter(({ channel }) => !isPluginChannel(channel)
      || !pluginChannelStatus(channel, { plugins, error: null }).issue);
    if (signal.aborted) throw signal.reason;
    if (candidates[0] !== approved[0]) return approved[0].model.id;
    const index = await requestModelCandidate(candidates.map(({ model }) => model), signal);
    const { model, channel } = candidates[index];
    if (isPluginChannel(channel)) {
      const before = pluginChannelStatus(channel, { plugins, error: null });
      const after = pluginChannelStatus(channel, { plugins: await listPlugins(), error: null });
      if (after.issue || after.plugin?.revision !== before.plugin?.revision) {
        throw new Error('模型供应商已变化，请重试');
      }
    }
    return model.id;
  } catch (err) {
    if (signal.aborted) throw signal.reason;
    throw new Error(`新建对话选模失败：${getErrorMessage(err)}`);
  }
}

/** 手动新建、首次发送、删除后自动补位共用创建时的模型，和后端使用同一份值。 */
export async function createMainConversation(
  sessionId: string,
  connectionId: string,
  title?: string,
  guard?: CreationGuard,
): Promise<AgentConversation> {
  const state = useSettingsStore.getState();
  const initial = initialModel(state.settings.llmRegistry);
  const selecting = !!initial && hasModuleHost();
  // 手动新建和首发优先于自动分配；重复点击或两次首发仍不能共用同一个选模结果。
  if (guard?.supersede && !guard.automatic && creating.get(sessionId)?.automatic) supersedePendingBinding(sessionId);
  if (creating.has(sessionId)) throw new Error('正在新建对话，请稍候');
  const controller = new AbortController();
  // 删除后补位由绑定管理器直接创建；插件独立创建的历史没有绑定，不受切换影响。
  const request = {
    automatic: !guard || !!guard.automatic,
    supersede: guard ? guard.supersede : () => controller.abort(new Error('对话已切换')),
  };
  if (selecting || guard?.supersede) creating.set(sessionId, request);
  const cancel = () => controller.abort(guard?.signal.reason);
  guard?.signal.addEventListener('abort', cancel, { once: true });
  const session = useSessionStore.getState().sessions[sessionId];
  const stopSession = session && useSessionStore.subscribe(({ sessions }) => {
    const current = sessions[sessionId];
    if (!current || current.connectionEpoch !== session.connectionEpoch || current.status !== session.status
      || current.configId !== session.configId) controller.abort(new Error('连接已变化，请重试'));
  });
  const check = () => {
    guard?.current();
    if (guard?.signal.aborted) throw guard.signal.reason;
    if (controller.signal.aborted) throw controller.signal.reason;
  };
  try {
    check();
    let modelId = initial;
    const approved = selecting ? approvedModels(state) : [];
    if (approved.length) {
      const watch = watchModels(state, approved, controller);
      try {
        modelId = await chooseModel(approved, controller.signal);
        // 选模期间服务授权可能已被撤销；复核本身也是异步的，期间仍须观察候选。
        if (guard?.verify) {
          check();
          await guard.verify();
        }
        // 最近一次手选可能还在等待落盘，不一定触发过设置订阅。
        watch.checkModels();
      } finally {
        watch.stop();
      }
    }
    check();
    const id = await tauri.agentCreateConversation(sessionId, title, modelId);
    // 建库一旦提交不能撤回，但过期回执不能重新绑定已关闭、重连或切走的对话。
    check();
    const now = new Date().toISOString();
    return { id, connectionId, title: title ?? '新会话', createdAt: now, updatedAt: now, modelId };
  } finally {
    guard?.signal.removeEventListener('abort', cancel);
    stopSession?.();
    if (creating.get(sessionId) === request) creating.delete(sessionId);
  }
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
