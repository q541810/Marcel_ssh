import { PluginSlot } from '@/components/plugins/PluginSlot';
import { useTerminalPluginHost } from './useTerminalPluginHost';

/** 工具栏随宿主横滚。较高的表单和运行结果在各自区域内滚动，给终端和软键盘留空间。 */
export default function TerminalPluginToolbar() {
  const host = useTerminalPluginHost('terminal.toolbar');
  return (
    <PluginSlot
      name="terminal.toolbar"
      host={host}
      className="flex shrink-0 items-center gap-1.5 [&>*]:max-w-[85vw] [&>span]:max-h-[25dvh] [&>span]:overflow-auto"
    />
  );
}
