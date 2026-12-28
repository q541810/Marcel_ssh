import { useLayoutEffect, useRef, useState } from 'react';
import { useConnectWithPassword } from '@/components/connection/useConnectWithPassword';
import { useHostKeyMismatch } from '@/components/connection/useHostKeyMismatch';
import { useSessionLifecycle } from '@/hooks/useSessionLifecycle';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { createConnectFlow } from '@/lib/connectFlow';
import { recoverConnectionAuth } from '@/lib/connectionAuth';
import { asHostKeyMismatch, getErrorMessage, parseAppError } from '@/lib/errors';
import type { AgentConversation } from '@/lib/types';
import { useConversationHistoryStore } from '@/stores/conversationHistoryManager';
import { useConversationStore } from '@/stores/conversationStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useConnectionStore } from '@/stores/connectionStore';
import { useLinuxStore, canOpenLinux } from '@/stores/linuxStore';
import { sessionConversationBindingManager as bindings } from '@/stores/sessionConversationBindingManager';

export function historySession(conv: AgentConversation) {
  const { sessions, activeSessionId } = useSessionStore.getState();
  const owner = bindings.findOccupyingSession(conv.id);
  if (owner) return owner.session;
  const active = sessions[activeSessionId ?? ''];
  if (active?.configId === conv.connectionId && active.status === 'connected') return active;
  return Object.values(sessions).find(
    (s) => s.configId === conv.connectionId && s.status === 'connected',
  );
}

export function useHistoryContinue(onOpened: (id: string) => void, open = true) {
  const { onConnected } = useSessionLifecycle();
  const selectedId = useConversationHistoryStore((s) => s.selectedConvId);
  const auth = useConnectWithPassword();
  const mismatch = useHostKeyMismatch();
  const privacyMode = usePrivacyMode();
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const revision = useRef<symbol | null>(null);
  const running = useRef(false);
  // 授权或连接期间退出预览、换了结果时，迟到的完成回调不能把用户带回旧对话。
  useLayoutEffect(() => {
    setBusy(false);
    setError(null);
    return () => {
      revision.current = null;
      running.current = false;
    };
  }, [selectedId, open]);

  async function resume(conv: AgentConversation) {
    if (!open || running.current) return;
    const version = Symbol();
    revision.current = version;
    const current = () => version === revision.current
      && useConversationHistoryStore.getState().selectedConvId === selectedId;
    const mark = (value: boolean) => {
      if (current()) {
        running.current = value;
        setBusy(value);
      }
    };
    const fail = (err: unknown) => {
      if (current()) setError(getErrorMessage(err));
      mark(false);
    };
    setError(null);
    mark(true);
    const host = conv.connectionId;
    const store = useSessionStore.getState();
    const saved = useConnectionStore.getState().connections.find((c) => c.id === host);
    const target = historySession(conv);
    const finish = async (sessionId: string, fresh = false) => {
      try {
        if (!current()) {
          if (fresh) await onConnected(host, sessionId);
          return;
        }
        mark(true);
        const valid = (id = sessionId) => {
          if (!current()) return false;
          const session = useSessionStore.getState().sessions[id];
          if (session?.configId !== host || session.status !== 'connected') {
            throw new Error('连接不可用，请重试');
          }
          return true;
        };
        if (!valid()) return;
        if (conv.archivedAt)
          await useConversationHistoryStore.getState().unarchiveConversation(conv.id, host);
        if (!valid()) return;
        const owner = bindings.findOccupyingSession(conv.id);
        if (owner && owner.sessionId !== sessionId) throw new Error('对话所在的标签已变化，请重试');
        const state = useConversationStore.getState();
        if (fresh) {
          state.bindConversationToSession(sessionId, conv.id, host);
          await onConnected(host, sessionId);
        }
        if (!valid()) return;
        if (fresh && useSessionStore.getState().activeSessionId !== sessionId) return;
        const live = useConversationStore.getState();
        let openedSessionId = sessionId;
        if (
          !fresh ||
          live.activeConversationId !== conv.id ||
          live.activeConversationBySession[sessionId] !== conv.id
        ) {
          // 加载历史期间另一标签可能刚连上并接走这条对话，验证和关闭面板都跟随实际落点。
          const result = await bindings.selectOrJumpToConversation(conv.id, sessionId, () =>
            valid(bindings.findOccupyingSession(conv.id)?.sessionId),
          );
          if (!result) return;
          openedSessionId = result.targetSessionId ?? sessionId;
        }
        if (!valid(openedSessionId)) return;
        if (useConversationStore.getState().activeConversationBySession[openedSessionId] !== conv.id) {
          throw new Error('未能打开这条对话，请重试');
        }
        onOpened(openedSessionId);
      } catch (err) {
        fail(err);
      } finally {
        mark(false);
      }
    };
    const reconnect = async (id: string, trust = false): Promise<void> => {
      if (!current()) return;
      mark(true);
      try {
        await store.reconnect(id, trust);
        await finish(id);
      } catch (err) {
        if (!current()) return;
        const data = asHostKeyMismatch(parseAppError(err));
        if (data && !trust) mismatch.prompt({ data, onTrust: () => reconnect(id, true) });
        else if (
          !saved ||
          !recoverConnectionAuth({
            error: err,
            connection: saved,
            privacyMode,
            prompt: auth.prompt,
            retry: () => reconnect(id, trust),
            onSaveError: fail,
          })
        )
          fail(err);
      } finally {
        mark(false);
      }
    };

    try {
      if (target) {
        if (target.status === 'connected') return await finish(target.id);
        if (target.status === 'connecting') throw new Error('正在连接，请稍后重试');
        return await reconnect(target.id);
      }
      if (host.startsWith('linux:')) {
        const env = useLinuxStore
          .getState()
          .runtime?.environments?.find((e) => 'linux:' + e.id === host);
        if (!env || !canOpenLinux(env)) throw new Error('请先到本机 Linux 检查这个环境');
        return await finish(await store.connectLinux(env), true);
      }
      if (!saved) throw new Error('找不到对应的服务器，请在已删除的服务器中转移对话');
      let established = false;
      const flow = createConnectFlow({
        connect: store.connect,
        connectWithSavedPassword: store.connectWithSavedPassword,
        connectWithSavedPassphrase: store.connectWithSavedPassphrase,
        promptPassword: auth.prompt,
        promptMismatch: mismatch.prompt,
        privacyMode,
        beforeAttempt: () => mark(true),
        beforeSessionConnect: async () => {
          if (!current()) throw new Error('已取消');
        },
        afterAttempt: () => {
          if (!established) mark(false);
        },
        setLocalError: (value) => {
          if (current()) setError(value);
        },
        reportFailure: (err, site) => {
          if (site !== 'checkPassword' && site !== 'checkPassphrase') fail(err);
        },
        onDebugConnect: () => {
          established = true;
          void finish(store.connectDebugServer());
        },
        onSessionEstablished: (_, id) => {
          established = true;
          void finish(id, true);
        },
      });
      await flow.handleConnect(saved);
      if (!established) mark(false);
    } catch (err) {
      fail(err);
    }
  }

  return {
    resume,
    busy,
    error,
    copyFailed: () => setError('复制失败，请重试'),
    clearError: () => setError(null),
    prompts: (
      <>
        {auth.Prompt}
        {mismatch.Modal}
      </>
    ),
  };
}
export type HistoryContinue = ReturnType<typeof useHistoryContinue>;
