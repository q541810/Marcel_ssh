import { useLayoutEffect, useState, type MutableRefObject, type ReactNode, type RefObject } from 'react';
import type { AgentAttachments } from '@/hooks/useAgentAttachments';
import type { Session } from '@/lib/types';
import { AgentPluginContext, type AgentPluginTargets } from './agentPluginContext';
import { agentPluginTargets } from './agentPluginHost';

interface Props {
  session: Session | null;
  enabled: boolean;
  attachments: AgentAttachments;
  inputRef: RefObject<HTMLTextAreaElement>;
  userJustSentRef: MutableRefObject<boolean>;
  children: ReactNode;
}

/** 一处管理手机、桌面输入区和消息操作的寿命，不订阅每一帧回复或每一次草稿更新。 */
export function AgentPluginScope({ session, enabled, attachments, inputRef, userJustSentRef, children }: Props) {
  const [value, setValue] = useState<AgentPluginTargets>();
  const { draftKey, conversationId, sendUnavailableReason, pickAttachments } = attachments;
  const sessionId = session?.id;
  const connectionId = session?.configId;
  const connectionEpoch = session?.connectionEpoch;
  useLayoutEffect(() => {
    if (!enabled || !sessionId || !connectionId || sendUnavailableReason) {
      setValue(undefined);
      return;
    }
    const owner = new AbortController();
    setValue(agentPluginTargets({
      sessionId, connectionId, connectionEpoch, conversationId, draftKey, inputRef, userJustSentRef,
      pickAttachments, signal: owner.signal,
    }));
    return () => owner.abort();
  }, [sessionId, connectionId, connectionEpoch, enabled, conversationId, draftKey, inputRef,
    userJustSentRef, pickAttachments, sendUnavailableReason]);
  return <AgentPluginContext.Provider value={value}>{children}</AgentPluginContext.Provider>;
}
