import type { MutableRefObject, RefObject } from 'react';
import type { AgentAttachments } from '@/hooks/useAgentAttachments';
import { isTaskBusy } from '@/lib/agentStatus';
import { channelApiProtocol, effectiveModel, findChannel, modelFullLabel, newId } from '@/lib/llmRegistry';
import type { HostOperation, PluginHost } from '@/lib/pluginHost';
import { getJobSessionLabel } from '@/lib/taskCenterLabels';
import { validateUserInput } from '@/lib/userInput';
import { buildDraftPayload } from '@/stores/agentDraftPayload';
import { draftConversationIdFor, useAgentDraftStore } from '@/stores/agentDraftStore';
import { drainQueue, MAX_QUEUED_MESSAGES, useAgentQueueStore } from '@/stores/agentQueueStore';
import { useConnectionStore } from '@/stores/connectionStore';
import { conversationIsCompacting, useConversationStore } from '@/stores/conversationStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useTaskStore } from '@/stores/taskStore';
import { agentModeLabel } from './agentCommandEntries';
import type { AgentPluginTargets } from './agentPluginContext';
import { pluginModelHostActions, preparePluginModelHost } from './pluginModelHost';

interface Options extends Pick<AgentAttachments, 'draftKey' | 'conversationId' | 'pickAttachments'> {
  sessionId: string;
  connectionId: string;
  connectionEpoch?: number;
  signal: AbortSignal;
  inputRef: RefObject<HTMLTextAreaElement>;
  userJustSentRef: MutableRefObject<boolean>;
}

function selectedMessage(conversationId: string, id: string, role: 'user' | 'assistant') {
  const row = useConversationStore.getState().messages[conversationId]
    ?.find((message) => message.id === id && message.role === role);
  if (row?.userInputUnverified) {
    throw new Error('无法核对这条消息的正文，请手动复制需要的文字。');
  }
  const text = row?.role === 'user' && row.userInput
    ? validateUserInput(row.content, row.userInput, row.imagePaths?.length ?? 0)?.text
    : row?.content;
  if (!text || row?.toolResult || row?.toolCall || row?.isLoading) {
    throw new Error('这条消息没有可分享的正文，请重新选择。');
  }
  return text;
}

export function currentPluginTask(conversationId: string | null, sessionId: string) {
  return Object.values(useTaskStore.getState().tasks).find((item) =>
    item.conversationId === conversationId && item.sessionId === sessionId &&
    !item.parentTaskId && isTaskBusy(item.status),
  );
}

function progress(conversationId: string | null, sessionId: string) {
  const task = currentPluginTask(conversationId, sessionId);
  const items = task && useTaskStore.getState().plans[task.id]?.items;
  return {
    task,
    status: task?.status ?? (conversationId && conversationIsCompacting(conversationId) ? 'compacting' : 'idle'),
    stopping: task?.stopping === true,
    completed: items?.filter((item) => item.status === 'completed').length ?? 0,
    total: items?.length ?? 0,
  };
}

/** 只有 label 可用于展示。地址、协议等同 ID 下也能更改的配置仅用于复核目标。 */
export function pluginModelTarget(conversationId: string | null) {
  const registry = useSettingsStore.getState().settings.llmRegistry;
  const chosen = conversationId ? useConversationStore.getState().conversations[conversationId]?.modelId : null;
  const model = effectiveModel(registry, chosen);
  if (!model) return { label: '未选择模型', key: '' };
  const channel = findChannel(registry, model.channelId);
  const label = modelFullLabel(registry, model.id);
  return {
    label,
    key: JSON.stringify([
      model.id, model.modelName, model.channelId, channel?.baseUrl, channel?.enabled,
      channel && channelApiProtocol(channel), label,
    ]),
  };
}

/** 按钮和插件主动请求共用同一套对话操作。主动请求只得到这部分，不能触碰界面草稿和消息。 */
export function pluginConversationHost(
  options: Pick<Options, 'sessionId' | 'connectionId' | 'conversationId' | 'signal'>,
  checkTarget: () => void,
  userJustSentRef?: Options['userJustSentRef'],
) {
  const { sessionId, connectionId, conversationId, signal } = options;
  const key = newId();
  const task = () => progress(conversationId, sessionId).task;

  const modelTarget = () => pluginModelTarget(conversationId);

  function target(operation: HostOperation) {
    const settings = useSettingsStore.getState().settings;
    const label = getJobSessionLabel({
      sessions: useSessionStore.getState().sessions, connections: useConnectionStore.getState().connections,
      privacyMode: !!settings.privacyMode,
    }, sessionId);
    const title = conversationId && useConversationStore.getState().conversations[conversationId]?.title;
    const parts = [label, title || '新对话'];
    if (operation === 'model.ask' || operation === 'chat.send') {
      parts.push(modelTarget().label);
    }
    if (operation === 'chat.send' && conversationId) {
      parts.push(agentModeLabel(useTaskStore.getState().mode) + ' 模式', '排队后以实际发送时的设置为准');
    }
    if (operation === 'memory.add') parts.push('仅当前机器');
    return parts.join(' · ');
  }

  function guard(operation: HostOperation) {
    checkTarget();
    if (operation === 'chat.send' && !conversationId) {
      throw new Error('请先新建对话，再从输入区发送。');
    }
    const originalTask = operation === 'task.cancel' ? task() : undefined;
    if (operation === 'task.cancel' && !originalTask) throw new Error('当前没有可停止的任务。');
    const model = operation === 'chat.send' || operation === 'model.ask' ? modelTarget().key : undefined;
    const mode = operation === 'chat.send' ? useTaskStore.getState().mode : undefined;
    return () => {
      checkTarget();
      if (originalTask && originalTask.id !== task()?.id) {
        throw new Error('原任务已结束，不会停止新的任务。');
      }
      if ((model !== undefined && model !== modelTarget().key) || (mode && mode !== useTaskStore.getState().mode)) {
        throw new Error('模型或模式已变化，请重新确认。');
      }
    };
  }

  const actions: PluginHost['actions'] = {
    ...(conversationId ? pluginModelHostActions(conversationId) : {}),
    'chat.send'({ input }) {
      if (!input.trim()) throw new Error('请先填写要发送的内容。');
      if (!conversationId) throw new Error('请先新建对话，再从输入区发送。');
      if (conversationIsCompacting(conversationId)) throw new Error('正在压缩上下文，请稍后重试。');
      // 把用户确认的文本作为独立消息交给原队列。拒绝或断线时也只退回队首，
      // 不挪用正在编辑的文字、图片与技能，不为插件增加绕过审批的入口。
      const queue = useAgentQueueStore.getState();
      const queued = queue.enqueue({
        conversationId, sessionId, connectionId, draft: buildDraftPayload(input, [], [], false),
      });
      if (!queued) throw new Error(`队列已有 ${MAX_QUEUED_MESSAGES} 条消息，请稍后再试。`);
      if (queue.paused[conversationId]) return '已排队，需在队列中继续发送';
      if (userJustSentRef && !task()) userJustSentRef.current = true;
      void drainQueue(conversationId);
      return '已提交到发送队列';
    },
    'task.status'() {
      const { status, stopping, completed, total } = progress(conversationId, sessionId);
      return JSON.stringify({ status, stopping, completed, total });
    },
    async 'task.cancel'() {
      const current = task();
      if (!current) throw new Error('当前没有可停止的任务。');
      await useTaskStore.getState().stopTask(current.id);
      return '已请求停止任务';
    },
  };

  return {
    key, actions, signal, target, guard, scopeId: conversationId ?? undefined,
    prepare: conversationId ? preparePluginModelHost(conversationId) : undefined,
  };
}

/** 一次打开只绑定一个连接代次和一份草稿。表单和插件页面不直接拿到这些标识。 */
export function agentPluginTargets(options: Options): AgentPluginTargets {
  const { sessionId, connectionId, connectionEpoch, conversationId, signal, draftKey, inputRef } = options;
  const text = () => useAgentDraftStore.getState().getDraft(draftKey).text;

  function checkTarget() {
    const { activeSessionId, sessions } = useSessionStore.getState();
    const session = sessions[sessionId];
    const { activeConversationId, conversations, activeConversationBySession } = useConversationStore.getState();
    const current = conversationId && conversations[conversationId];
    if (signal.aborted || activeSessionId !== sessionId || session?.status !== 'connected' ||
        session.configId !== connectionId || session.connectionEpoch !== connectionEpoch ||
        activeConversationId !== conversationId || (current && (current.parentConversationId || current.archivedAt)) ||
        (!conversationId && !!activeConversationBySession[sessionId]) ||
        draftConversationIdFor({
          activeConversationId, conversations, activeConversationBySession, activeSessionId, activeConfigId: connectionId,
        }) !== conversationId) {
      throw new Error('对话已切换或连接已断开，请从当前对话重新打开。');
    }
  }

  function cursor() {
    const el = inputRef.current;
    const value = text();
    // 插入只用选区末端，不能借插入权限删掉选中部分。
    return el?.value === value ? el.selectionEnd : value.length;
  }

  const base = pluginConversationHost(options, checkTarget, options.userJustSentRef);
  const { key } = base;
  function guard(operation: HostOperation) {
    const check = base.guard(operation);
    const draft = ['draft.insert', 'draft.replace', 'draft.read'].includes(operation) ? text() : undefined;
    const position = operation === 'draft.insert' ? cursor() : undefined;
    return () => {
      check();
      if ((draft !== undefined && draft !== text()) || (position !== undefined && position !== cursor())) {
        throw new Error('草稿或插入位置已变化，请确认后重试。');
      }
    };
  }

  const actions: PluginHost['actions'] = {
    ...base.actions,
    'draft.read': text,
    'draft.insert'({ input }) {
      if (!input) throw new Error('请先填写要插入的文字。');
      const at = cursor();
      const draft = text();
      const next = draft.slice(0, at) + input + draft.slice(at);
      useAgentDraftStore.getState().setText(draftKey, next);
      const source = inputRef.current;
      // 不重新聚焦输入框，避免在手机上弹出软键盘。
      if (source) requestAnimationFrame(() => {
        if (!signal.aborted && source === inputRef.current && source.value === next) {
          source.setSelectionRange(at + input.length, at + input.length);
        }
      });
      return '已插入草稿';
    },
    'draft.replace'({ input }) {
      useAgentDraftStore.getState().setText(draftKey, input);
      return '已替换草稿文字';
    },
    async 'draft.attach'({ verify }) {
      const selected = await options.pickAttachments(verify);
      return selected ? '请在草稿中查看附件' : '未添加附件';
    },
  };

  const input: PluginHost = {
    ...base, actions, guard,
    choiceScope: JSON.stringify([sessionId, connectionId, connectionEpoch, conversationId, draftKey]),
    preview: (op) => op === 'draft.read' ? text() : undefined,
  };

  return {
    conversationId,
    input,
    message(id, role) {
      const read = () => {
        if (!conversationId) throw new Error('请从当前对话中选择一条消息。');
        return selectedMessage(conversationId, id, role);
      };
      return {
        ...input,
        key: JSON.stringify([key, id, role]),
        guard(operation) {
          const current = guard(operation);
          const original = operation === 'chat.read' || operation === 'chat.quote' ? read() : undefined;
          return () => {
            current();
            if (original !== undefined && read() !== original) {
              throw new Error('消息内容已更新，请重新确认。');
            }
          };
        },
        preview: (op) => op === 'chat.read' || op === 'chat.quote' ? read() : input.preview?.(op),
        actions: {
          ...actions,
          'chat.read': read,
          'chat.quote'() {
            const quote = read().replace(/\r\n?/g, '\n').replace(/^/gm, '> ');
            useAgentDraftStore.getState().setText(draftKey,
              (before) => (before ? before + '\n\n' : '') + quote + '\n\n');
            return '已引用到草稿';
          },
        },
      };
    },
  };
}
