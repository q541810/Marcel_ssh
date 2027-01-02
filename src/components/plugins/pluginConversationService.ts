import { currentPluginTask } from '@/components/agent/agentPluginHost';
import { systemPanelKey } from '@/components/terminal/useSystemPanelSnapshot';
import { requestOpenAgentPanel } from '@/lib/agentPanelNav';
import type { HostRequest } from '@/lib/pluginHost';
import { setPluginTaskContext, type ConversationService } from '@/lib/pluginServices';
import { agentGetConversation, agentListConversationsByConnection } from '@/lib/tauri';
import { useConversationStore } from '@/stores/conversationStore';
import { sessionConversationBindingManager as bindings } from '@/stores/sessionConversationBindingManager';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { createPluginConversation, isMainConversation, type PluginServiceTarget } from './pluginServiceTargets';

interface Review {
  permit: string;
  mobile: boolean;
  checkActive: () => void;
  replaceTarget: (check: () => void) => void;
}

interface Prepared {
  target: string;
  preview: string;
  perform: (request: HostRequest) => string | Promise<string>;
}

function ref(kind: 'connection' | 'conversation' | 'task', id: string) {
  return { kind, id };
}

function fields(value: unknown, allowed: string[]): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value) &&
    Object.keys(value).every((key) => allowed.includes(key));
}

function parse(input: string) {
  try {
    return JSON.parse(input) as unknown;
  } catch {
    throw new Error('插件请求的参数不是有效的 JSON。');
  }
}

function page(input: string) {
  const value = input ? parse(input) : {};
  if (!fields(value, ['offset', 'limit'])) throw new Error('请只指定对话列表的起点和条数。');
  const { offset = 0, limit = 20 } = value;
  if (typeof offset !== 'number' || !Number.isSafeInteger(offset) || offset < 0 ||
      typeof limit !== 'number' || !Number.isSafeInteger(limit) || limit < 1 || limit > 100) {
    throw new Error('起点必须是非负整数，每次可读取 1 至 100 条对话。');
  }
  return { offset, limit };
}

function conversationIdFrom(input: string) {
  const value = parse(input);
  if (!fields(value, ['conversation']) || !fields(value.conversation, ['kind', 'id']) ||
      value.conversation.kind !== 'conversation' || typeof value.conversation.id !== 'string' ||
      !value.conversation.id.trim()) throw new Error('请指定要打开的对话引用。');
  return value.conversation.id;
}

function contextPreview(input: string) {
  const value = parse(input);
  if (fields(value, ['clear']) && value.clear === true) return '清除此会话中该主对话的工作目录和附加上下文，包括其他插件先前设置的内容。';
  if (!fields(value, ['directory', 'context'])) throw new Error('设置和清除任务上下文不能同时使用。');
  const { directory, context } = value;
  if (directory !== undefined && (typeof directory !== 'string' || !directory.startsWith('/') ||
      /\p{Cc}/u.test(directory))) throw new Error('工作目录必须是不含控制字符的绝对 POSIX 路径。');
  if (context !== undefined && (typeof context !== 'string' || !context.trim() || context.includes('\0'))) {
    throw new Error('任务上下文必须是非空文本。');
  }
  if (!directory && !context) throw new Error('请指定工作目录、任务上下文或明确清除。');
  // 显示解码后的完整文本，不能用 JSON 转义隐藏内容；提交时仍须用原文匹配一次性许可。
  return `工作目录：${directory ? JSON.stringify(directory) : '未指定'}\n附加上下文：\n${context ?? '未指定'}`;
}

async function prepareOpen(id: string, sessionId: string, connectionId: string, review: Review): Promise<Prepared> {
  const changed = new Error('目标对话不可用、已变化或正被其他会话占用，请重新选择。');
  const session = useSessionStore.getState().sessions[sessionId];
  const epoch = systemPanelKey(session);
  const privacy = useSettingsStore.getState().settings.privacyMode;
  function checkOwner() {
    if (bindings.getOccupiedConversationIds(sessionId).has(id)) throw changed;
  }
  async function readTarget() {
    review.checkActive();
    const chat = await agentGetConversation(id);
    review.checkActive();
    if (chat.id !== id || !isMainConversation(chat, connectionId)) throw changed;
    checkOwner();
    return chat;
  }
  const chat = await readTarget();
  const mobile = import.meta.env.MARCEL_BUNDLED_PLATFORM !== 'desktop' && review.mobile
    ? await import('@/mobile/mobileSessions') : undefined;
  function checkDestination() {
    const now = useSessionStore.getState().sessions[sessionId];
    const state = useConversationStore.getState();
    const current = state.conversations[id];
    if (now?.status !== 'connected' || now.configId !== connectionId || systemPanelKey(now) !== epoch ||
        useSettingsStore.getState().settings.privacyMode !== privacy || state.activeConversationId !== id ||
        state.activeConversationBySession[sessionId] !== id || !current || current.id !== id ||
        !isMainConversation(current, connectionId)) throw changed;
  }
  return {
    target: `打开主对话：${JSON.stringify(chat.title || '新对话')}`,
    preview: `创建时间：${chat.createdAt}\n对话引用：${chat.id}`,
    async perform({ verify }) {
      checkOwner();
      const selected = await bindings.selectOrJumpToConversation(id, sessionId, {
        async validate() {
          const fresh = await readTarget();
          if (fresh.title !== chat.title || fresh.createdAt !== chat.createdAt) throw changed;
          await verify();
          return fresh;
        },
        beforeCommit() {
          // 不允许历史跳转把用户批准的目标重定向到另一标签。此后无异步间隙，立即换绑。
          checkOwner();
          const local = useConversationStore.getState().conversations[id];
          if (local && (local.id !== id || !isMainConversation(local, connectionId) || local.title !== chat.title)) throw changed;
          review.replaceTarget(checkDestination);
          return true;
        },
      });
      if (selected?.targetSessionId !== sessionId) throw changed;
      review.checkActive();
      if (mobile) mobile.activateMobileSession(sessionId, 'agent');
      else {
        useSessionStore.getState().setActiveSession(sessionId);
        requestOpenAgentPanel(true);
      }
      return JSON.stringify({ connection: ref('connection', connectionId), conversation: ref('conversation', id) });
    },
  };
}

/** 只通过当前业务请求的批准目标定位，插件给的引用从来不是授权或会话选择。 */
export async function prepareConversationService(
  operation: ConversationService, input: string, selected: PluginServiceTarget, review: Review,
): Promise<Prepared> {
  const { sessionId, connectionId, conversationId } = selected;
  if (!connectionId) throw new Error('请先选择已连接的主机。');
  const connection = ref('connection', connectionId);
  if (operation === 'objects.open') return prepareOpen(conversationIdFrom(input), sessionId, connectionId, review);
  if (operation === 'objects.list') {
    const { offset, limit } = page(input);
    return {
      target: '', preview: `跳过 ${offset} 条，最多分享 ${limit} 条可用主对话的标题和引用。`,
      async perform() {
        const all = await agentListConversationsByConnection(connectionId);
        review.checkActive();
        const occupied = bindings.getOccupiedConversationIds(sessionId);
        const available = all.filter((chat) => isMainConversation(chat, connectionId) && !occupied.has(chat.id));
        const items = available.slice(offset, offset + limit).map(({ id, title }) => ({ conversation: ref('conversation', id), title }));
        const nextOffset = offset + items.length < available.length ? offset + items.length : null;
        return JSON.stringify({ connection, items, nextOffset });
      },
    };
  }
  if (operation !== 'task.context' && input) throw new Error('此操作不接受额外参数。');
  if (operation === 'objects.create') {
    return {
      target: '', preview: '',
      async perform(request) {
        const { id } = await createPluginConversation(sessionId, connectionId, review.checkActive, request);
        return JSON.stringify({ connection, conversation: ref('conversation', id) });
      },
    };
  }
  if (!conversationId) throw new Error('请先打开可用的主对话。');
  if (operation === 'task.context') {
    return {
      target: '', preview: contextPreview(input),
      perform: ({ entry }) => setPluginTaskContext({
        permit: review.permit, id: entry.pluginId, revision: entry.revision, entry: entry.contribution.id,
        sessionId, connectionId, conversationId, input,
      }),
    };
  }
  return {
    target: '', preview: '',
    perform() {
      const task = currentPluginTask(conversationId, sessionId);
      return JSON.stringify({ connection, conversation: ref('conversation', conversationId), task: task ? ref('task', task.id) : null });
    },
  };
}
