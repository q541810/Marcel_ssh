import { useState } from 'react';
import { Ellipsis } from 'lucide-react';
import { usePluginEntries } from '@/components/plugins/pluginUiRuntime';
import { PluginWorkbench } from '@/components/plugins/PluginWorkbench';
import { useTerminalPluginHost } from '@/components/terminal/useTerminalPluginHost';
import type { UiEntry } from '@/lib/pluginUi';
import { uiToken } from '@/lib/pluginUiRegistry';
import MobileSheet from './ui/MobileSheet';

/** 手机长按保留给终端选词。标签栏入口和右键菜单都能从会话头部点开。 */
export default function MobileTerminalPluginMenu({ connected }: { connected: boolean }) {
  const host = useTerminalPluginHost('terminal.tab', 'terminal.menu');
  const tabs = usePluginEntries('terminal.tab', undefined, undefined, connected ? host : undefined);
  const menu = usePluginEntries('terminal.menu', undefined, undefined, connected ? host : undefined);
  const groups = [
    { title: '终端标签', entries: tabs },
    { title: '终端操作', entries: connected ? menu : [] },
  ].filter(({ entries }) => entries.length > 0);
  if (!groups.length) return null;
  const identity = JSON.stringify(groups.flatMap(({ entries }) => entries.map(uiToken)));
  return <Menu key={identity} groups={groups} />;
}

function Menu({ groups }: { groups: { title: string; entries: readonly UiEntry[] }[] }) {
  const [open, setOpen] = useState(false);
  const close = () => setOpen(false);
  return (
    <>
      <button
        type="button"
        aria-label="更多终端操作"
        aria-haspopup="dialog"
        aria-expanded={open}
        className="hit-area pressable flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-fg-secondary active:bg-state-mid"
        onClick={() => setOpen(true)}
      >
        <Ellipsis size={17} />
      </button>
      <MobileSheet open={open} onClose={close} title="终端插件">
        <PluginWorkbench mobile groups={groups} onClose={close} />
      </MobileSheet>
    </>
  );
}
