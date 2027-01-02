import { useLinuxStore, prepareLinuxConnection } from '@/stores/linuxStore';
import type { LinuxEnvironment } from '@/lib/tauri';
import { selectMobileSession, useMobileSessions } from './mobileSessions';
import { canReconnectSession } from './sessionUi';
import { useState } from 'react';
import { useConnectionStore } from '@/stores/connectionStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useSessionLifecycle } from '@/hooks/useSessionLifecycle';
import { onInitialConversationFailure } from '@/stores/sessionConversationBindingManager';
import { useConnectWithPassword } from '@/components/connection/useConnectWithPassword';
import { useHostKeyMismatch } from '@/components/connection/useHostKeyMismatch';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { currentMobileTab, requestMobileTab } from '@/lib/mobileTabs';
import { getErrorMessage } from '@/lib/errors';
import { createConnectFlow } from '@/lib/connectFlow';
import { agentEmptyStateReason } from './agentUi';

/** 从已保存的连接或「再开一个」进入，同一套密码、主机密钥确认和首次落页。 */
export function useMobileConnect(onOpened?: () => void) {
  const connect = useSessionStore((s) => s.connect);
  const connectWithSavedPassword = useSessionStore((s) => s.connectWithSavedPassword);
  const connectWithSavedPassphrase = useSessionStore((s) => s.connectWithSavedPassphrase);
  const { onConnected } = useSessionLifecycle();
  const { prompt: promptPassword, Prompt: PasswordPromptEl } = useConnectWithPassword();
  const mismatch = useHostKeyMismatch();
  const privacyMode = usePrivacyMode();
  // 卡片入场：冷启动时「转圈 → 卡片」依次浮现；判定细则见 hooks/useCardReveal
  const [connectingId, setConnectingId] = useState<string | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);
  function established(connId: string | undefined, sessionId: string) {
    if (!connId) return;
    const openedFromSheet = !!useMobileSessions.getState().panel;
    if (useSessionStore.getState().getActiveSession()?.id === sessionId) {
      useMobileSessions.setState({ listing: false, panel: null });
      window.dispatchEvent(new Event('mobile:leave-connections'));
      onOpened?.();
    }
    void onConnected(connId, sessionId).catch(onInitialConversationFailure(sessionId));
    const current = currentMobileTab();
    if (!openedFromSheet && current !== 'terminal') return;
    const active = useSessionStore.getState().getActiveSession();
    if (active?.id !== sessionId || agentEmptyStateReason(active) !== 'ready') return;
    // 在会话菜单里点「再开一个」时，等待认证成功再跳转，取消不改变原来的页。
    const tab =
      useSettingsStore.getState().settings.mobileTabAfterConnect === 'agent' ? 'agent' : 'terminal';
    if (current !== tab) requestMobileTab(tab);
  }
  async function openLinux(env: LinuxEnvironment, duplicate = false) {
    if (connectingId) return;
    const store = useSessionStore.getState();
    const key = `linux:${env.id}`;
    const existing = Object.values(store.sessions).filter((s) => s.linuxId === env.id);
    if (!duplicate && existing.length) {
      useLinuxStore.getState().show(false);
      if (existing.length === 1 && canReconnectSession(existing[0])) selectMobileSession(existing[0].id);
      else useMobileSessions.getState().show({ connection: key });
      return;
    }
    try {
      setConnectingId(key);
      setLocalError(null);
      const available = await prepareLinuxConnection(env.id);
      if (!available) {
        useLinuxStore.getState().show(true, env.id);
        return;
      }
      useMobileSessions.setState({ panel: null, listing: false });
      useLinuxStore.getState().show(false);
      requestMobileTab('terminal');
      const id = await store.connectLinux(available);
      established(key, id);
    } catch (err) {
      setLocalError(getErrorMessage(err));
      void useLinuxStore.getState().refresh();
    } finally {
      setConnectingId(null);
    }
  }
  const { handleConnect } = createConnectFlow({
    connect,
    connectWithSavedPassword,
    connectWithSavedPassphrase,
    promptPassword,
    promptMismatch: mismatch.prompt,
    onSessionEstablished: established,
    setLocalError,
    privacyMode,
    beforeAttempt: (connId, { clearLocalError }) => {
      setConnectingId(connId);
      if (clearLocalError) setLocalError(null);
    },
    afterAttempt: () => setConnectingId(null),
    reportFailure: (err, site) => {
      if (site === 'checkPassword' || site === 'checkPassphrase') return;
      setLocalError(getErrorMessage(err));
    },
    onDebugConnect: (conn) => {
      useSessionStore.getState().connectDebugServer();
      useConnectionStore.getState().setActiveConnection(conn.id);
      window.dispatchEvent(new Event('mobile:leave-connections'));
      onOpened?.();
    },
  });

  return {
    openLinux,
    connectingId,
    localError,
    setLocalError,
    handleConnect,
    passwordPrompt: PasswordPromptEl,
    mismatch: mismatch.Modal,
  };
}
