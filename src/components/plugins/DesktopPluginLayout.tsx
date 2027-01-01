import { Suspense, type ReactNode } from 'react';
import { PluginSlot } from './PluginSlot';
import { PluginWorkspaceTabs } from './PluginWorkspaceTabs';
import { usePluginWorkspace } from './pluginWorkspace';

/** 主区域切换时保留终端或助手实例。右侧固定栏和授权窗口仍由宿主管理。 */
export function DesktopPluginWorkspace({ children }: { children: ReactNode }) {
  const workspace = usePluginWorkspace();
  return (
    <>
      <PluginWorkspaceTabs workspace={workspace} />
      <div hidden={!!workspace.selected} className={workspace.selected ? undefined : 'contents'}>
        {children}
      </div>
    </>
  );
}

/** 侧栏收起时也保留宿主视图。插件区独立滚动，始终给连接列表等原有面板留出空间。 */
export function DesktopPluginSidebar({ open, children }: { open: boolean; children: ReactNode }) {
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="min-h-0 flex-1">
        <Suspense fallback={null}>{children}</Suspense>
      </div>
      {open && <PluginSlot name="app.sidebar.inline"
        className="max-h-[45%] shrink-0 overflow-auto overscroll-contain border-t border-edge-subtle px-3" />}
    </div>
  );
}
