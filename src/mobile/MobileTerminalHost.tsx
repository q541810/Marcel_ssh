import { useCallback, useEffect, useRef } from 'react';
import { useSessionStore } from '@/stores/sessionStore';
import { useConnectionStore } from '@/stores/connectionStore';
import { useHostKeyMismatch } from '@/components/connection/useHostKeyMismatch';
import { useConnectWithPassword } from '@/components/connection/useConnectWithPassword';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { useAnimatedPresence } from '@/hooks/useAnimatedPresence';
import { asHostKeyMismatch, getErrorMessage, parseAppError } from '@/lib/errors';
import { isPasswordRejected } from '@/lib/privateKey';
import { recoverConnectionAuth } from '@/lib/connectionAuth';
import type { SavedConnection } from '@/lib/types';
import MobileAuxKeyBar from './MobileAuxKeyBar';
import MobileConnectionList from './MobileConnectionList';
import MobileQuickCommandBar from './MobileQuickCommandBar';
import MobileSessionHeader from './MobileSessionHeader';
import MobileSessionSheet from './MobileSessionSheet';
import MobilePasteConfirmSheet from './ui/MobilePasteConfirmSheet';
import { registerBackHandler } from '@/lib/backHandler';
import { peekBackPreview } from './backPreview';
import { prepareLinuxConnection, useLinuxReconnectIssue, useLinuxStore } from '@/stores/linuxStore';
import { canReconnectSession, resolveTerminalPanelMode } from './sessionUi';
import { TerminalZoomHint } from '@/components/terminal/TerminalZoomHint';
import { isDebugSession } from '@/lib/debugServer';
import { useConversationStore } from '@/stores/conversationStore';
import { sessionConversationBindingManager } from '@/stores/sessionConversationBindingManager';
import { useMobileTerminals } from './useMobileTerminals';
import { activateMobileSession, useMobileSessions } from './mobileSessions';

export default function MobileTerminalHost({ visible = true }: { visible?: boolean }) {
  const sessions = useSessionStore((s) => s.sessions);
  const activeSessionId = useSessionStore((s) => s.activeSessionId);
  const reconnect = useSessionStore((s) => s.reconnect);
  const { prompt: promptMismatch, Modal: mismatchModal } = useHostKeyMismatch();
  const connections = useConnectionStore((s) => s.connections);
  const privacyMode = usePrivacyMode();
  const { prompt: promptPassword, Prompt: PasswordPromptEl } = useConnectWithPassword();
  const forceList = useMobileSessions((s) => s.listing);
  const setForceList = (listing: boolean) => useMobileSessions.setState({ listing });
  const leaveList = useCallback(() => {
    const id = useSessionStore.getState().activeSessionId;
    if (id) activateMobileSession(id);
    else setForceList(false);
  }, []);
  const activeSession = activeSessionId ? sessions[activeSessionId] : null;
  const linuxIssue = useLinuxReconnectIssue(activeSession);
  const hasAnySession = !!activeSession;
  const panelMode = forceList ? 'list' : resolveTerminalPanelMode(sessions, activeSessionId);
  const showList = panelMode === 'list';
  const listPresence = useAnimatedPresence(showList);
  const isLive = activeSession?.status === 'connected';
  const isDebug = isDebugSession(activeSessionId);
  const {
    containerRef,
    ctrlActive,
    handleAuxKey,
    hasSelection,
    copied,
    copyHint,
    ioError,
    setIoError,
    pendingPaste,
    cancelPaste,
    confirmPaste,
  } = useMobileTerminals(visible && !showList);
  const close = (id: string) => useMobileSessions.getState().show({ close: id });

  useEffect(() => {
    const show = () => setForceList(true);
    const leave = () => setForceList(false);
    window.addEventListener('mobile:show-connections', show);
    window.addEventListener('mobile:leave-connections', leave);
    return () => {
      window.removeEventListener('mobile:show-connections', show);
      window.removeEventListener('mobile:leave-connections', leave);
    };
  }, []);
  useEffect(() => {
    if (!forceList || !visible || !hasAnySession) return;
    return registerBackHandler(leaveList, peekBackPreview());
  }, [forceList, visible, hasAnySession, leaveList]);

  const runReconnect = useCallback(
    (sessionId: string, trust = false): Promise<void> => {
      setIoError(null, sessionId);
      const savedConnectionOf = (): SavedConnection | undefined => {
        const configId =
          useSessionStore.getState().sessions[sessionId]?.configId;
        return configId ? connections.find((c) => c.id === configId) : undefined;
      };
      return reconnect(sessionId, trust).then(() => {
        const session = useSessionStore.getState().sessions[sessionId];
        if (!session?.configId || session.status !== 'connected' || isDebugSession(sessionId)) return;
        // 初次连接失败的标签尚未绑定对话。正常断线重连保留原来的对话、草稿和队列。
        if (!useConversationStore.getState().activeConversationBySession[sessionId]) {
          void sessionConversationBindingManager.onSessionConnected(session.configId, sessionId)
            .catch(e => setIoError(getErrorMessage(e), sessionId));
        }
      }).catch((err) => {
        if (useSessionStore.getState().sessions[sessionId]?.linuxId) void useLinuxStore.getState().refresh();
        const mismatch = asHostKeyMismatch(parseAppError(err));
        if (mismatch) {
          promptMismatch({
            data: mismatch,
            onTrust: () => runReconnect(sessionId, true),
          });
          return;
        }
        const saved = savedConnectionOf();
        if (saved && recoverConnectionAuth({
          error: err, connection: saved, privacyMode, prompt: promptPassword,
          retry: () => runReconnect(sessionId, trust),
          onSaveError: (saveErr) => setIoError(
            `新密码没能保存到本设备（${getErrorMessage(saveErr)}），请到连接列表里重新设置后重连。`,sessionId,
          ),
        })) return;
        if (isPasswordRejected(err)) {
          // 凭据被拒，但拿不到这条连接的记录（已被删除 / 列表还没载入）→ 就地补不了，
          // 只能把去处说清楚。
          setIoError(
            `重连失败：${getErrorMessage(err)}。到连接列表里重新设置密码或检查私钥，然后重试。`,sessionId,
          );
          return;
        }
        setIoError(getErrorMessage(err), sessionId);
      });
    },
    [connections, privacyMode, promptPassword, reconnect, promptMismatch, setIoError],
  );

  const reconnecting = useRef(new Set<string>());
  const handleReconnect = useCallback(async (sessionId: string) => {
    const pending = reconnecting.current;
    const session = useSessionStore.getState().sessions[sessionId];
    if (!session || !canReconnectSession(session) || pending.has(sessionId)) return;
    pending.add(sessionId);
    try {
      if (session.linuxId) {
        // Show progress while Android establishes the companion connection as well as the shell.
        useSessionStore.getState().updateSessionStatus(sessionId, 'connecting');
        const available = await prepareLinuxConnection(session.linuxId);
        if (!useSessionStore.getState().sessions[sessionId]) return;
        if (!available) {
          useSessionStore.getState().updateSessionStatus(sessionId, 'disconnected');
          useLinuxStore.getState().show(true, session.linuxId);
          return;
        }
      }
      if (useSessionStore.getState().sessions[sessionId]) await runReconnect(sessionId);
    } finally {
      pending.delete(sessionId);
    }
  }, [runReconnect]);

  // Keep password recovery and host key confirmation identical on every page.
  const reconnectId = useMobileSessions((s) => s.reconnectId);
  useEffect(() => {
    if (!reconnectId || useMobileSessions.getState().reconnectId !== reconnectId) return;
    useMobileSessions.setState({ reconnectId: undefined });
    if (canReconnectSession(useSessionStore.getState().sessions[reconnectId]))
      handleReconnect(reconnectId);
  }, [reconnectId, handleReconnect]);

  return (
    <div className="mono-phone-term relative flex h-full min-h-0 flex-col bg-surface-sunken">
      {(listPresence.mounted || !hasAnySession || activeSession?.status === 'connecting') && (
        <div
          onAnimationEnd={listPresence.onAnimationEnd}
          className={`absolute inset-0 z-10 ${!listPresence.mounted ? 'hidden' : ''} ${
            listPresence.phase === 'exit'
              ? 'mobile-overlay-exit'
              : 'mobile-overlay-enter'
          }`}
        >
          <MobileConnectionList
            onBack={
              forceList && hasAnySession ? leaveList : undefined
            }
          />
        </div>
      )}

      {!showList && (
        <MobileSessionHeader
          session={activeSession}
          onDisconnect={close}
          onReconnect={handleReconnect}
        />
      )}
      <MobileSessionSheet onReconnect={handleReconnect} />
      {mismatchModal}
      {PasswordPromptEl}

      {!showList && panelMode === 'connecting' && (
        <div className="flex-shrink-0 border-b border-amber-900/40 bg-amber-950/30 px-3 py-1.5 text-meta text-amber-200">
          正在连接…
        </div>
      )}
      {!showList && !linuxIssue && panelMode === 'error' && activeSession?.errorMessage && (
        <div className="flex-shrink-0 border-b border-red-900/40 bg-red-950/30 px-3 py-1.5 text-meta text-red-300">
          {activeSession.errorMessage}
        </div>
      )}
      {!showList && (linuxIssue || panelMode === 'disconnected') && (
        <div className="flex flex-shrink-0 items-center justify-between gap-2 border-b border-edge-subtle bg-surface/60 px-3 py-1.5 text-meta text-fg-secondary">
          <span>
            {linuxIssue ?? (activeSession?.configId ? '会话已断开，可点击重连' : '会话已断开')}
            {!linuxIssue && activeSession?.errorMessage && activeSession.errorMessage !== '连接已关闭'
              ? ` · ${activeSession.errorMessage}`
              : ''}
          </span>
          <button
            type="button"
            onClick={() => linuxIssue ? useLinuxStore.getState().show(true) : setForceList(true)}
            className="flex-shrink-0 text-indigo-400 active:text-indigo-300"
          >
            {linuxIssue ? '本机 Linux' : '连接列表'}
          </button>
        </div>
      )}
      {ioError && !linuxIssue && ioError !== activeSession?.errorMessage && !showList && (
        <div className="flex-shrink-0 border-b border-red-900/40 bg-red-950/30 px-3 py-1.5 text-meta text-red-300">
          {ioError}
        </div>
      )}

      {/* Always in layout so xterm has real size; list overlay covers it when needed */}
      <div ref={containerRef} className="mono-phone-screen relative min-h-0 flex-1 overflow-hidden" />
      {!showList && <TerminalZoomHint />}

      {!showList && (
        <>
          {!isDebug && (
            <MobileQuickCommandBar
              linux={!!activeSession?.linuxId}
              sessionKey={activeSession?.configId ?? null}
              sessionId={isLive ? activeSessionId : null}
              visible={visible}
              onError={setIoError}
            />
          )}
          {copyHint && hasSelection && !copied && (
            <div className="pointer-events-none flex-shrink-0 border-t border-indigo-500/30 bg-indigo-500/15 px-3 py-1.5 text-center text-caption text-indigo-200">
              已选中 · 点下方复制键复制
            </div>
          )}
          <MobileAuxKeyBar
            ctrlActive={ctrlActive}
            copyEnabled={hasSelection}
            copied={copied}
            onKey={handleAuxKey}
          />
          {!isLive && (
            <div className="pointer-events-none px-2 pb-1 text-center text-caption text-fg-disabled">
              未连接时输入不会发送
            </div>
          )}
        </>
      )}

      {/* Multi-line paste guard (desktop parity: PasteConfirmDialog) */}
      <MobilePasteConfirmSheet
        text={pendingPaste}
        onConfirm={confirmPaste}
        onCancel={cancelPaste}
      />
    </div>
  );
}
