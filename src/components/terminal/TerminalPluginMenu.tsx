import { useLayoutEffect, useState, type RefObject } from 'react';
import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { PluginEntryIcon } from '@/components/plugins/PluginEntryIcon';
import ContextMenu from '@/components/ui/ContextMenu';
import type { UiEntry } from '@/lib/pluginUi';
import { uiToken } from '@/lib/pluginUiRegistry';
import type { Session } from '@/lib/types';
import { useSessionStore } from '@/stores/sessionStore';
import { terminalInstanceManager } from './TerminalInstanceManager';
import { systemPanelKey } from './useSystemPanelSnapshot';
import { useTerminalPluginHost } from './useTerminalPluginHost';

interface MenuProps {
  surface: RefObject<HTMLDivElement | null>;
  session: Session;
}

/** 只在有授权入口时接管右键。标签切换、停用或撤权即卸下菜单和监听。 */
export default function TerminalPluginMenu(props: MenuProps) {
  const host = useTerminalPluginHost('terminal.menu');
  const entries = usePluginEntries('terminal.menu', undefined, undefined, host);
  if (!entries.length) return null;
  // 新修订不能在旧菜单的同一位置接手用户已按下的选择。
  const identity = JSON.stringify([systemPanelKey(props.session), ...entries.map(uiToken)]);
  return <ActiveMenu key={identity} {...props} entries={entries} />;
}

function ActiveMenu({ surface, session, entries }: MenuProps & { entries: readonly UiEntry[] }) {
  const [position, setPosition] = useState<{ x: number; y: number } | null>(null);

  useLayoutEffect(() => {
    const wrapper = surface.current;
    if (!wrapper) return;
    // 在实例的右键粘贴监听之前接住事件。仅展开菜单不会读剪贴板。
    const show = (event: MouseEvent) => {
      if (event.shiftKey) return;
      event.preventDefault();
      event.stopPropagation();
      setPosition({ x: event.clientX, y: event.clientY });
    };
    wrapper.addEventListener('contextmenu', show, true);
    return () => wrapper.removeEventListener('contextmenu', show, true);
  }, [surface]);

  if (!position) return null;
  const key = systemPanelKey(session);
  const isCurrent = () => {
    const active = useSessionStore.getState().getActiveSession();
    return active?.status === 'connected' && systemPanelKey(active) === key;
  };
  return (
    <ContextMenu
      {...position}
      takeFocus
      onClose={() => setPosition(null)}
      items={[
        {
          label: '粘贴',
          description: 'Shift + 右键直接粘贴',
          onClick: () => {
            if (isCurrent()) void terminalInstanceManager.pasteFromClipboard(session.id, isCurrent);
          },
        },
        { label: '', divider: true, onClick: () => {} },
        ...entries.map((entry) => ({
          label: entry.label,
          icon: entry.contribution.icon && <PluginEntryIcon entry={entry} size={14} />,
          description: `插件 · ${entry.pluginName}`,
          onClick: () => {
            if (isCurrent()) entry.open();
          },
        })),
      ]}
    />
  );
}
