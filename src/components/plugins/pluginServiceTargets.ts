import { useContext, useLayoutEffect, useState } from 'react';
import { pluginConversationHost, pluginModelTarget } from '@/components/agent/agentPluginHost';
import { fileServiceTargets, watchFileServiceTargets } from '@/components/sftp/pluginFileTargets';
import { systemPanelKey } from '@/components/terminal/useSystemPanelSnapshot';
import { terminalServiceActions } from '@/components/terminal/useTerminalPluginHost';
import { isDebugSession } from '@/lib/debugServer';
import { newId } from '@/lib/llmRegistry';
import type { HostRequest, PluginHost } from '@/lib/pluginHost';
import operations from '@/lib/pluginServiceOperations.json';
import { isConversationService, needsBoundConversation, type ServiceOperation } from '@/lib/pluginServices';
import { formatSessionAddress } from '@/lib/privacy';
import { getJobSessionLabel } from '@/lib/taskCenterLabels';
import type { AgentConversation, Session } from '@/lib/types';
import { useConnectionStore } from '@/stores/connectionStore';
import { createMainConversation } from '@/stores/conversationModels';
import { useConversationStore } from '@/stores/conversationStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { HostPrompts, type PromptApi } from './pluginUiRuntime';

/** 只有 Marcel 的确认框能访问这些对象。id 是候选本次在场的标识，不用作授权。 */
export interface PluginServiceTarget {
  id: string;
  label: string;
  host: PluginHost;
  sessionId: string;
  connectionId?: string;
  conversationId?: string;
}

interface Live {
  target: PluginServiceTarget;
  cancel: () => void;
}

// 两种创建回执不同，选模、建库和只刷新列表的行为必须一致。
export async function createPluginConversation(
  sessionId: string, connectionId: string, current: () => void, { input, signal, verify }: HostRequest,
) {
  if (input) throw new Error('创建空白对话不接受额外参数。');
  await verify();
  const { id } = await createMainConversation(sessionId, connectionId, undefined, { signal, current, verify });
  if (signal.aborted) throw new DOMException('已取消', 'AbortError');
  current();
  try {
    await useConversationStore.getState().loadConnectionConversations(connectionId, () => false);
  } catch {
    return { id, refreshed: false };
  }
  return { id, refreshed: true };
}

function createChat(sessionId: string, connectionId: string, current: () => void): PluginHost['actions'] {
  return {
    async 'chat.create'(request) {
      const { refreshed } = await createPluginConversation(sessionId, connectionId, current, request);
      return refreshed ? '已创建空白对话' : '已创建空白对话，请刷新对话列表查看';
    },
  };
}

export function isMainConversation(chat: AgentConversation, connectionId: string) {
  return !!chat.id && chat.connectionId === connectionId && !chat.parentConversationId && !chat.archivedAt;
}

function boundConversation(session: Session) {
  const { activeConversationBySession, conversations } = useConversationStore.getState();
  const id = activeConversationBySession[session.id];
  const chat = id && conversations[id];
  if (!chat || chat.id !== id || !session.configId || !isMainConversation(chat, session.configId)) return;
  return chat;
}

// 重名的主机、相同标题的对话和开启隐私模式的终端都可能重名。
// 只在出现歧义时按会话列表顺序标注，不展示本机内部标识。
function distinguish(targets: PluginServiceTarget[], sessions: Record<string, Session>) {
  const counts = new Map<string, number>();
  for (const { label } of targets) counts.set(label, (counts.get(label) ?? 0) + 1);
  const order = Object.keys(sessions);
  return targets.map((item) => (counts.get(item.label) ?? 0) < 2 ? item : {
    ...item, label: item.label + ' · 会话 ' + (order.indexOf(item.sessionId) + 1),
  });
}

/**
 * 按请求收集已连接的会话及它们已绑定的主对话。只有可信选择层能指定目标；
 * 插件从对话内发起请求时，再按该对话缩小范围，不得借用同一机器的另一个标签。
 * 脱离请求后无订阅。重连、换绑、切文件或关闭面板会同步结束原候选的寿命。
 */
function watchTargets(
  operation: ServiceOperation, conversationId: string | null | undefined, prompts: PromptApi,
  publish: (targets: PluginServiceTarget[]) => void,
) {
  const kind = operations[operation]?.target;
  const isFile = kind === 'file';
  const needsChat = needsBoundConversation(operation, conversationId);
  // 未绑定时也能列出、打开和创建对话，但核对期间发生的换绑仍须撤回原候选。
  const trackChat = needsChat || isConversationService(operation);
  let live = new Map<string, Live>();

  function update() {
    const privacyMode = !!useSettingsStore.getState().settings.privacyMode;
    const { sessions } = useSessionStore.getState();
    const { connections } = useConnectionStore.getState();
    const next = new Map<string, Live>();
    const files = operation.startsWith('files.')
      ? fileServiceTargets(operation as Extract<ServiceOperation, `files.${string}`>) : [];
    function add(session: Session, file?: typeof files[number]) {
      const sessionId = session.id;
      const connectionId = session.configId;
      if (session.status !== 'connected' || isDebugSession(sessionId)) return;
      if (operation === 'task.context' && session.linuxId) return;
      const chat = trackChat ? boundConversation(session) : undefined;
      const binding = trackChat ? useConversationStore.getState().activeConversationBySession[sessionId] : undefined;
      if (needsChat && (!chat || (conversationId != null && chat.id !== conversationId))) return;
      if (kind === 'conversation' && !connectionId) return;
      const model = operation === 'model.ask' && chat ? pluginModelTarget(chat.id) : undefined;
      const sessionKey = systemPanelKey(session);
      const key = JSON.stringify([
        sessionKey, connectionId, session.linuxId, session.sshTarget, binding, chat?.id, privacyMode, file?.host.key, model?.key,
        isConversationService(operation) && chat?.title,
      ]);
      const existing = live.get(key);
      if (existing && !existing.target.host.signal?.aborted) {
        next.set(key, existing);
        return;
      }
      const controller = new AbortController();
      const signal = controller.signal;
      const address = formatSessionAddress(session, privacyMode);
      const name = getJobSessionLabel({ sessions, connections, privacyMode }, sessionId);
      const label = [name, name !== address && address, file?.label,
        kind === 'conversation' && operation !== 'chat.create' && chat && (chat.title || '新对话'),
        model?.label,
      ].filter(Boolean).join(' · ');
      const current = () => {
        const now = useSessionStore.getState().sessions[sessionId];
        if (signal.aborted || now?.status !== 'connected' || now.configId !== connectionId ||
            systemPanelKey(now) !== sessionKey || (chat && boundConversation(now)?.id !== chat.id)) {
          throw new Error('操作目标已更改，请重新选择。');
        }
      };
      const guard = () => { current(); return current; };
      const id = newId();
      let host: PluginHost;
      if (file) {
        host = { ...file.host, signal };
      } else if (kind === 'terminal') {
        host = {
          key: id, scopeId: sessionId, signal, target: label, guard,
          actions: terminalServiceActions(prompts, sessionId, privacyMode),
        };
      } else if ((operation === 'chat.create' || isConversationService(operation)) && connectionId) {
        host = {
          key: id, scopeId: chat?.id ?? sessionId, signal, target: label, guard,
          actions: operation === 'chat.create' ? createChat(sessionId, connectionId, current) : {},
        };
      } else if (kind === 'conversation' && connectionId && chat) {
        host = pluginConversationHost({ sessionId, connectionId, conversationId: chat.id, signal }, current);
      } else return;
      next.set(key, {
        target: { id, label, host, sessionId, conversationId: chat?.id, connectionId },
        cancel: () => controller.abort(),
      });
    }
    if (isFile) {
      for (const file of files) {
        const session = sessions[file.sessionId];
        if (session) add(session, file);
      }
    } else {
      for (const session of Object.values(sessions)) add(session);
    }
    const before = live;
    live = next;
    for (const [key, old] of before) if (next.get(key) !== old) old.cancel();
    if (before.size !== next.size || [...next].some(([key, item]) => item !== before.get(key))) {
      publish(distinguish([...next.values()].map((item) => item.target), sessions));
    }
  }
  const off = [
    useSessionStore.subscribe((now, before) => { if (now.sessions !== before.sessions) update(); }),
    useSettingsStore.subscribe((now, before) => {
      if (now.settings.privacyMode !== before.settings.privacyMode ||
          (operation === 'model.ask' && now.settings.llmRegistry !== before.settings.llmRegistry)) update();
    }),
  ];
  if (trackChat) off.push(useConversationStore.subscribe((now, before) => {
    if (now.activeConversationBySession !== before.activeConversationBySession ||
        now.conversations !== before.conversations) update();
  }));
  if (isFile) off.push(watchFileServiceTargets(update));
  update();
  return () => {
    off.forEach((unsubscribe) => unsubscribe());
    live.forEach(({ cancel }) => cancel());
  };
}

const empty: PluginServiceTarget[] = [];

export function usePluginServiceTargets(operation?: ServiceOperation, conversationId?: string | null) {
  const prompts = useContext(HostPrompts);
  const [targets, setTargets] = useState(empty);
  useLayoutEffect(() => {
    setTargets(empty);
    if (!operation || !prompts) return;
    return watchTargets(operation, conversationId, prompts, setTargets);
  }, [operation, conversationId, prompts]);
  return targets;
}
