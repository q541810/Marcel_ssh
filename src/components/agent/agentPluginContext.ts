import { createContext, useContext, useMemo } from 'react';
import type { PluginHost } from '@/lib/pluginHost';
import type { AgentMessage } from '@/lib/types';
import { MessageJumpContext } from './messageJumpContext';

/** 只有可交互的主对话提供动作。子对话、历史预览和手机保留的隐藏消息列表不共享。 */
export interface AgentPluginTargets {
  conversationId: string | null;
  input: PluginHost;
  message: (id: string, role: 'user' | 'assistant') => PluginHost;
}

export const AgentPluginContext = createContext<AgentPluginTargets | undefined>(undefined);

export function useMessageActions({ id, role }: Pick<AgentMessage, 'id' | 'role'>) {
  const targets = useContext(AgentPluginContext);
  const live = useContext(MessageJumpContext);
  return useMemo(() => {
    if (!targets || !live || targets.conversationId !== live.conversationId) return;
    if (role === 'user' || role === 'assistant') return targets.message(id, role);
  }, [targets, live, id, role]);
}
