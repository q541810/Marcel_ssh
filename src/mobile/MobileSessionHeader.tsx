import { Ridge } from '@/components/layout/MonoTheme';
import { useState } from 'react';
import { ArrowLeftRight, RefreshCw, Settings2, X } from 'lucide-react';
import PortForwardView from '@/components/terminal/PortForwardView';
import MobileSheet from './ui/MobileSheet';
import type { Session } from '@/lib/types';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { formatSessionAddress } from '@/lib/privacy';
import { useConnectionStore } from '@/stores/connectionStore';
import { useTaskStore } from '@/stores/taskStore';
import { getSessionAgentStatus } from '@/stores/agentStatusSelectors';
import { AgentStatusIndicator } from '@/components/agent/AgentStatusIndicator';
import {
  canReconnectSession,
  sessionTitle,
  sessionStatusLabel,
} from './sessionUi';

import MobileSessionSwitcher from './MobileSessionSwitcher';
import MobileTerminalPluginMenu from './MobileTerminalPluginMenu';
import { isDebugSession } from '@/lib/debugServer';
import { useLinuxReconnectIssue, useLinuxStore } from '@/stores/linuxStore';
import { useMobileSessions } from './mobileSessions';

interface MobileSessionHeaderProps {
  session: Session | null;
  visible?: boolean;
  onDisconnect: (sessionId: string) => void;
  onReconnect: (sessionId: string) => void;
}

export default function MobileSessionHeader({
  session,
  visible = true,
  onDisconnect,
  onReconnect,
}: MobileSessionHeaderProps) {
  const [forwardOpen, setForwardOpen] = useState(false);
  const privacy = usePrivacyMode();
  const connections = useConnectionStore((s) => s.connections);
  const tasks = useTaskStore((s) => s.tasks);
  const unreadCompletedConversations = useTaskStore(
    (s) => s.unreadCompletedConversations,
  );
  const tab = useMobileSessions(s => session ? s.deck.tabs[session.id] : undefined);
  const services = useLinuxStore(s=>session?.linuxId ? s.services[session.linuxId] : undefined);
  const linuxIssue = useLinuxReconnectIssue(session);
  if (!session) return null;

  const displayName = sessionTitle(session, connections, tab, privacy);

  const statusColor =
    session.status === 'connected'
      ? 'text-emerald-400'
      : session.status === 'connecting'
        ? 'text-amber-400'
        : session.status === 'error'
          ? 'text-red-400'
          : 'text-fg-secondary';

  return (
    <header
      className="mono-phone-head relative flex flex-shrink-0 items-center gap-2 border-b border-edge-subtle bg-surface-sunken px-3 py-2"
      style={{ paddingTop: 'max(0.5rem, var(--safe-top))' }}
    >
      <MobileSessionSwitcher
        title={displayName}
        statusIndicator={
          <AgentStatusIndicator
            status={getSessionAgentStatus(
              session.id,
              tasks,
              unreadCompletedConversations,
            )}
            size="xs"
          />
        }
      >
        <span className={`block truncate text-meta ${statusColor}`}>
          {sessionStatusLabel(session.status)}
          <span className="text-fg-disabled">
            {' '}
            · {session.linuxId ? '本机 Linux' : formatSessionAddress(session, privacy)}
          </span>
        </span>
      </MobileSessionSwitcher>
      <span className="mono-phone-art"><Ridge /></span>

      {visible && (
        <MobileTerminalPluginMenu
          key={session.id}
          connected={session.status === 'connected' && !isDebugSession(session.id)}
        />
      )}

      {session.linuxId && (
        <button
          type="button"
          className="hit-area pressable flex h-8 shrink-0 items-center justify-center gap-1 rounded-lg px-2 text-fg-secondary active:bg-state-mid"
          aria-label="管理本机 Linux"
          onClick={() => useLinuxStore.getState().show(true)}
        >
          <Settings2 size={16} />
          {!!services?.length && (
            <span className="text-caption text-emerald-400">{services.length} 个地址</span>
          )}
        </button>
      )}
      {!session.linuxId && session.status === 'connected' && (
        <button
          type="button"
          onClick={() => setForwardOpen(true)}
          className="hit-area flex h-8 w-8 items-center justify-center rounded-lg bg-surface-raised text-fg-secondary pressable active:bg-state-mid"
          aria-label="端口转发"
        >
          <ArrowLeftRight size={16} strokeWidth={1.5} />
        </button>
      )}

      {!linuxIssue && canReconnectSession(session) && (
        <button
          type="button"
          onClick={() => onReconnect(session.id)}
          className="hit-area flex h-8 w-8 items-center justify-center rounded-lg bg-surface-raised text-fg-secondary pressable active:bg-state-mid"
          aria-label="重连"
        >
          <RefreshCw size={16} strokeWidth={1.5} />
        </button>
      )}

      <button
        type="button"
        onClick={() => onDisconnect(session.id)}
        className="hit-area flex h-8 w-8 items-center justify-center rounded-lg bg-surface-raised text-fg-secondary pressable active:bg-state-mid"
        aria-label="关闭会话"
      >
        <X size={16} strokeWidth={1.5} />
      </button>
      <MobileSheet
        open={forwardOpen && !session.linuxId}
        onClose={() => setForwardOpen(false)}
        title="端口转发"
        maxHeightClassName="max-h-[min(80dvh,calc(100dvh-var(--ime-bottom,0px)))]"
      >
        <div className="h-[60dvh]">
          <PortForwardView sessionId={session.id} touch />
        </div>
      </MobileSheet>
    </header>
  );
}
