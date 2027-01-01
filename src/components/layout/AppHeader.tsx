import { MonoSwitch } from './MonoWorkspace';
import { useEffect } from 'react';
import { PanelLeft, SquareTerminal, Sparkles } from 'lucide-react';
import { APP_LOGO, APP_NAME } from '@/lib/constants';
import { getCurrentWindow } from '@tauri-apps/api/window';
import WindowControls from '@/components/layout/WindowControls';
import UpdatePill from '@/components/layout/UpdatePill';
import SyncStatusButton from '@/components/layout/SyncStatusButton';
import { PluginLayoutSlot, PluginSlot } from '@/components/plugins/PluginSlot';
import { useUpdateStore } from '@/stores/updateStore';

interface Props {
  onToggleSidebar: () => void;
  /** 收起/展开右侧固定栏的按钮。栏里停谁由 dockPanel 决定。 */
  onToggleDock: () => void;
  /** 右侧固定栏当前停的面板：决定按钮图标与提示文案（换布局后别指错东西）。 */
  dockPanel: 'agent' | 'terminal';
  className?: string;
}

export default function AppHeader({ onToggleSidebar, onToggleDock, dockPanel, className }: Props) {
  // 无感更新（桌面 Windows）：挂载时订阅 update://state + 拉取当前状态
  useEffect(() => {
    useUpdateStore.getState().init().catch(() => {});
  }, []);

  return (
    <header className={`flex items-center justify-between bg-surface-sunken select-none h-8 ${className ?? ''}`}>
      <div
        className="flex min-w-0 items-center gap-3 px-2 flex-1"
        data-tauri-drag-region
        onWheel={(event) => {
          // 鼠标也能翻阅一排状态入口。长表单保留纵向滚动，触控板横滑交给原生滚动。
          if (event.ctrlKey || event.shiftKey || event.deltaX || !event.deltaY) return;
          const status = (event.target as HTMLElement).closest<HTMLElement>('.plugin-top-status');
          if (status && status.scrollHeight <= status.clientHeight && status.scrollWidth > status.clientWidth) {
            status.scrollLeft += event.deltaY;
          }
        }}
        onMouseDown={async (e) => {
          if (e.button !== 0) return;
          const target = e.target as HTMLElement;
          if (target.closest('button, .plugin-top-status')) return;
          if (!target.closest('[data-tauri-drag-region]')) return;
          const appWindow = getCurrentWindow();
          if (await appWindow.isMaximized()) {
            await appWindow.unmaximize();
          }
        }}
      >
        <button
          onClick={onToggleSidebar}
          className="pressable focus-ring flex h-6 w-6 items-center justify-center rounded-md text-fg-secondary hover:bg-state-soft hover:text-fg"
          title="切换侧边栏"
        >
          <PanelLeft size={16} strokeWidth={1.5} />
        </button>
        <img alt="" className="mono-logo" src={APP_LOGO} />
        <PluginLayoutSlot name="app.header" className="max-w-[45vw]"
          bodyClassName="plugin-top-status max-h-8 overflow-auto overscroll-contain [scrollbar-width:none]">
          <h1 className="shrink-0 text-meta font-medium text-fg-secondary" data-tauri-drag-region>
            {APP_NAME}
          </h1>
          <MonoSwitch />
        </PluginLayoutSlot>
        <UpdatePill />
        <div className="flex-1" data-tauri-drag-region />
        <PluginSlot
          name="app.status"
          className="plugin-top-status flex max-h-8 min-w-0 max-w-[30vw] items-start gap-2 overflow-auto overscroll-contain text-meta [scrollbar-width:none] [&>*]:shrink-0"
        />
        <SyncStatusButton />
        <button
          onClick={onToggleDock}
          className="pressable focus-ring flex h-6 w-6 items-center justify-center rounded-md text-fg-secondary hover:bg-state-soft hover:text-fg"
          title={dockPanel === 'terminal' ? '切换终端面板' : '切换智能助手面板'}
        >
          {dockPanel === 'terminal' ? (
            <SquareTerminal size={16} strokeWidth={1.5} />
          ) : (
            <Sparkles size={16} strokeWidth={1.5} />
          )}
        </button>
      </div>

      <WindowControls />
    </header>
  );
}
