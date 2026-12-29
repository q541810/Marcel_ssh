import { isTaskBusy } from '@/lib/agentStatus';
import { fileBaseName } from '@/lib/fileLink';
import { deletePersistedImagePaths } from '@/lib/imageAttach';
import { agentDeleteMessageImage } from '@/lib/tauri';
import type { AgentMessage, UserInputMetadata } from '@/lib/types';
import { rewrittenUserInput } from '@/lib/userInput';
import { draftKeyFor, useAgentDraftStore } from './agentDraftStore';
import { useConversationStore } from './conversationStore';
import { useTaskStore, type StartTaskOptions } from './taskStore';

export interface PendingAgentInput extends Pick<StartTaskOptions, 'onInputAccepted' | 'onInputRejected'> {
  id: string;
  images: (Blob | string)[];
  undoMessages: () => void;
}

/** 只在后端确认写入后取标题，避免插件改写或拒绝前的原文提前写进会话列表。 */
function showSavedTitle(conversationId: string, messageId: string) {
  useConversationStore.setState((state) => {
    const conversation = state.conversations[conversationId];
    if (!conversation || conversation.title !== '新会话') return state;
    const message = state.messages[conversationId]?.find((m) => m.role === 'user');
    if (!message?.dbId || message.id !== messageId) return state;
    const metadata = message.userInput;
    const seed = (metadata?.text ?? message.content).trim()
      || metadata?.textAttachments[0]?.name.trim() || metadata?.skills?.[0]?.name.trim() || '[image]';
    // 先截 60 个 UTF-16 码元，避开长粘贴内容的整段展开，再与后端同取 30 个 Unicode 标量。
    const title = Array.from(seed.slice(0, 60)).slice(0, 30).join('');
    return { conversations: { ...state.conversations, [conversationId]: { ...conversation, title } } };
  });
}

/** 被拦下的消息只回草稿或原队首。沿用输入时持有的图片，避免把缓存路径误认成原件。 */
function returnToDraft(key: string, message: AgentMessage, images: (Blob | string)[]) {
  const userInput: UserInputMetadata = message.userInput ?? {
    version: 1, text: message.content, textAttachments: [],
  };
  useAgentDraftStore.getState().restoreDetached(key, {
    text: userInput.text,
    userInput,
    textAttachments: userInput.textAttachments,
    skills: userInput.skills ?? [],
    images: images.map((source, index) => {
      const original = userInput.imageOriginalPaths?.[index];
      return {
        id: crypto.randomUUID(),
        name: original ? fileBaseName(original) : `图片 ${index + 1}`,
        ...(typeof source === 'string' ? { dataUrl: source } : { blob: source }),
      };
    }),
  });
}

/** 每条流独占一次首条输入回执。只有声明确切消息 id 的主任务才有，不按正文或队尾猜。 */
export function createInputReceipt(
  taskId: string,
  conversationId: string,
  loadingId: string,
  pending: PendingAgentInput | undefined,
) {
  const messageId = pending?.id;
  const draftKey = draftKeyFor(conversationId, null);
  let rejected = false;

  function updatePrompt(prompt: string) {
    useTaskStore.setState((state) => {
      const task = state.tasks[taskId];
      if (!task || task.conversationId !== conversationId || !isTaskBusy(task.status)) return state;
      return { tasks: { ...state.tasks, [taskId]: { ...task, prompt } } };
    });
  }

  function receive(text: string | null, disconnected = false) {
    if (!pending) return;
    const conversation = useConversationStore.getState();
    const messages = conversation.messages[conversationId];
    const message = messages?.find((m) => m.id === messageId && m.role === 'user' && !m.dbId);
    if (!message || !messages.some((m) => m.id === loadingId && m.isLoading)) return;
    const input = pending;
    pending = undefined;
    if (text !== null) {
      const replacement = rewrittenUserInput(text, message.userInput);
      conversation.updateConversationMessages(conversationId, (rows) =>
        rows.map((row) => row === message ? { ...row, ...replacement } : row),
      );
      updatePrompt(replacement.content);
      input.onInputAccepted?.();
      return;
    }

    rejected = true;
    input.undoMessages();
    updatePrompt('');
    if (input.onInputRejected) input.onInputRejected();
    else returnToDraft(draftKey, message, input.images);
    // 断线时无法确定原生端是否已经写入，被历史引用的图片不能误删。
    if (!disconnected && message.imagePaths?.length) {
      void deletePersistedImagePaths(message.imagePaths, agentDeleteMessageImage);
    }
  }

  return {
    receive,
    memoryUnavailable() {
      if (!messageId || rejected) return;
      useConversationStore.getState().updateConversationMessages(conversationId, (rows) =>
        rows.map((row) => row.id === messageId && row.role === 'user' && !row.pluginMemoryUnavailable
          ? { ...row, pluginMemoryUnavailable: true } : row),
      );
    },
    saved() {
      const accepted = pending?.onInputAccepted;
      pending = undefined;
      accepted?.();
      if (messageId) showSavedTitle(conversationId, messageId);
    },
    finishRejection(detail: string) {
      if (!rejected) return false;
      useAgentDraftStore.getState().setNotice(draftKey, detail);
      return true;
    },
    disconnect() {
      // 服务启动后立刻断连时事件通道会被拆除，不能留下未经确认的下一轮历史。
      receive(null, true);
      if (rejected) useAgentDraftStore.getState().setNotice(draftKey, '连接已断开，未确认送达的输入已保留');
      return rejected;
    },
  };
}
