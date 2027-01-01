import { useEffect, useState } from 'react';
import { MessageSquare, Moon, Sun, ChevronDown } from 'lucide-react';
import { create } from 'zustand';
import { useConnectionStore } from '@/stores/connectionStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { usePluginTheme } from '@/stores/pluginTheme';
import { useConversationStore } from '@/stores/conversationStore';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { formatSessionAddress, sessionHost } from '@/lib/privacy';
import { requestOpenAgentPanel } from '@/lib/agentPanelNav';
import { getErrorMessage } from '@/lib/errors';
import { getUiThemePreset, MONO_THEME_PRESETS } from '@/lib/uiTheme';
import { Ridge } from './MonoTheme';
import type { Session } from '@/lib/types';

export function MonoSwitch() {
  // 所有在册预设都能一键切换黑白。自定义配色只在设置页手动切换，避免误覆盖。
  const current = useSettingsStore((s) =>
    getUiThemePreset((s.preview?.uiTheme ?? s.settings.uiTheme).presetId),
  );
  const update = useSettingsStore((s) => s.update);
  const [error, setError] = useState('');
  const next = current && MONO_THEME_PRESETS.find((preset) => preset.scheme !== current.scheme);
  const pluginTheme = usePluginTheme();
  if (!next || pluginTheme) return null;
  return (
    <>
      {error && <span role="alert">{error}</span>}
      <button
        type="button"
        title={'切换到' + next.name}
        className="mono-switch pressable focus-ring"
        onClick={() => {
          setError('');
          void update({
            uiTheme: { presetId: next.id, zones: next.zones },
            terminalColors: next.terminal,
          }).catch((e) => setError(getErrorMessage(e)));
        }}
      >
        {next.scheme === 'dark' ? <Moon size={16} /> : <Sun size={16} />}
      </button>
    </>
  );
}

export function MonoHistory() {
  const session = useSessionStore((s) =>
    s.activeSessionId ? s.sessions[s.activeSessionId] : null,
  );
  const all = useConversationStore((s) => s.conversations);
  const select = useConversationStore((s) => s.switchConversation);
  const [error, setError] = useState('');
  if (!session?.configId || session.status !== 'connected') return null;
  const rows = Object.values(all)
    .filter((c) => c.connectionId === session.configId && !c.parentConversationId && !c.archivedAt)
    .sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))
    .slice(0, 5);
  if (!rows.length) return null;
  return (
    <section className="mono-history">
      <h3>最近对话</h3>
      {rows.map((c) => (
        <button
          key={c.id}
          className="pressable focus-ring"
          title={c.title}
          onClick={() => {
            setError('');
            requestOpenAgentPanel();
            void select(c.id, session.id).catch((e) => setError(getErrorMessage(e)));
          }}
        >
          <MessageSquare size={16} />
          <span>{c.title || '新对话'}</span>
        </button>
      ))}
      {error && <p role="alert">{error}</p>}
    </section>
  );
}

const useHostView = create<{ expanded: boolean }>(() => ({ expanded: true }));

function useHostInfo() {
  const enabled = useSettingsStore((s) => s.settings.workspaceLayout?.showHostInfo);
  const expanded = useHostView((s) => s.expanded);
  return { enabled, expanded };
}

export function MonoHostToggle() {
  const { enabled, expanded } = useHostInfo();
  // 标签栏只临时收起；离开终端或关闭设置后，再次启用时应按设置展开。
  useEffect(() => {
    if (enabled) return () => useHostView.setState({ expanded: true });
  }, [enabled]);
  if (!enabled) return null;
  return (
    <button
      type="button"
      className="mono-host-trigger pressable focus-ring"
      aria-expanded={expanded}
      title={expanded ? '收起主机信息' : '展开主机信息'}
      onClick={() => useHostView.setState({ expanded: !expanded })}
    >
      主机信息 <ChevronDown size={14} />
    </button>
  );
}

export function MonoBanner({ session }: { session: Session }) {
  const privacy = usePrivacyMode();
  const conn = useConnectionStore((s) => sessionHost(session, s.connections));
  const { enabled, expanded } = useHostInfo();
  if (!enabled || !expanded || !conn || !session.sshTarget) return null;
  return (
    <div className="mono-banner">
      <div>
        <strong>{conn.name || 'SSH 会话'}</strong>
        <span>{formatSessionAddress(session, privacy)}</span>
      </div>
      <Ridge />
    </div>
  );
}
