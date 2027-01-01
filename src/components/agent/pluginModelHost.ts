import { invoke } from '@tauri-apps/api/core';
import { channelApiProtocol, effectiveModel, findChannel, newId, pluginChannelParts } from '@/lib/llmRegistry';
import { cancelPendingPluginRequest } from '@/lib/localPlugins';
import type { HostRequest, PluginHost } from '@/lib/pluginHost';
import { useConversationStore } from '@/stores/conversationStore';
import { useSettingsStore } from '@/stores/settingsStore';

type AgentOperation = 'model.list' | 'model.ask' | 'memory.search' | 'memory.add';
interface HostSelection {
  selection: string;
  revision: string | null;
  pluginId: string | null;
  name: string | null;
}

/** 当前机器和模型由宿主选取，模板只提供用户确认的文本。后端会独立核对这两项。 */
function target(conversationId: string, operation: AgentOperation) {
  const conversation = useConversationStore.getState().conversations[conversationId];
  if (!conversation || conversation.parentConversationId || conversation.archivedAt) {
    throw new Error('请回到当前主对话后再试。');
  }
  const connectionId = conversation.connectionId;
  if (operation !== 'model.ask') return { connectionId };
  const registry = useSettingsStore.getState().settings.llmRegistry;
  const model = effectiveModel(registry, conversation.modelId);
  const channel = model && findChannel(registry, model.channelId);
  if (!model || !channel?.enabled) throw new Error('请先为这个对话选择可用的模型。');
  // 只供宿主预检。确认后执行时绝不传回地址、协议或其他渠道设置。
  return { connectionId, modelId: model.id, expectedModel: {
    modelName: model.modelName, displayName: model.displayName ?? '',
    channelId: channel.id, channelName: channel.name, baseUrl: channel.baseUrl,
    apiProtocol: channelApiProtocol(channel),
  } };
}

type Target = ReturnType<typeof target>;
function checkTarget(before: Target, now: Target) {
  if (JSON.stringify(before) !== JSON.stringify(now)) {
    throw new Error('对话目标或模型已更改，请重新确认。');
  }
}

function active(signal: AbortSignal) {
  if (signal.aborted) throw { kind: 'Cancelled', message: '已取消' };
}

function action(
  conversationId: string, operation: AgentOperation, confirmed?: { before: Target; choice: HostSelection },
) {
  return async (request: HostRequest): Promise<string> => {
    const { entry, input, signal } = request;
    active(signal);
    const before = target(conversationId, operation);
    if (operation !== 'model.list' && !confirmed) throw new Error('请重新确认操作目标。');
    if (confirmed) checkTarget(confirmed.before, before);
    // 通用入口刚复核过目标和权限；此处同步发起，后端为整个操作登记撤权票据。
    const requestId = newId();
    const pending = invoke<string>('plugin_agent_host_operation', {
      request: {
        id: entry.pluginId, revision: entry.revision, entry: entry.contribution.id, requestId,
        ...(request.permit && { permit: request.permit }),
        conversationId, connectionId: before.connectionId, modelId: before.modelId, operation,
        modelSelection: operation === 'model.ask' ? confirmed?.choice.selection : undefined,
        memory: operation === 'model.ask' ? undefined : confirmed?.choice,
        input: operation === 'model.list' ? '' : input,
      },
    });
    const cancel = () => cancelPendingPluginRequest(requestId, pending);
    signal.addEventListener('abort', cancel, { once: true });
    try {
      const result = await pending;
      active(signal);
      checkTarget(before, target(conversationId, operation));
      return result;
    } finally {
      signal.removeEventListener('abort', cancel);
    }
  };
}

/** 选择凭据保存在本次点击的闭包里，不写入表单。 */
export function preparePluginModelHost(conversationId: string): NonNullable<PluginHost['prepare']> {
  return async (operation, signal, entry, permit) => {
    if (operation !== 'memory.add' && operation !== 'memory.search' && operation !== 'model.ask') return;
    active(signal);
    const before = target(conversationId, operation);
    const choice = await invoke<HostSelection>('plugin_agent_host_target', { request: {
      id: entry.pluginId, revision: entry.revision, entry: entry.contribution.id, requestId: newId(),
      ...(permit && { permit }),
      conversationId, ...before, operation, input: '',
    } });
    active(signal);
    checkTarget(before, target(conversationId, operation));
    const model = operation === 'model.ask';
    const binding = model && choice.pluginId ? pluginChannelParts(choice.pluginId) : null;
    const id = binding?.providerId ? `${binding.pluginId} · ${binding.providerId}` : choice.pluginId;
    const name = choice.name ? choice.name + '（' + id + '）' : id;
    return {
      target: choice.pluginId ? (model ? '模型插件 · ' : '记忆插件 · ') + name : model ? '' : '内置记忆库',
      ...(model && { modelSelection: choice.selection }),
      perform: action(conversationId, operation, { before, choice }),
    };
  };
}

export function pluginModelHostActions(conversationId: string): PluginHost['actions'] {
  return {
    'model.list': action(conversationId, 'model.list'),
    'model.ask': action(conversationId, 'model.ask'),
    'memory.search': action(conversationId, 'memory.search'),
    'memory.add': action(conversationId, 'memory.add'),
  };
}
