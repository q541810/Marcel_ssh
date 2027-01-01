import { Suspense, useEffect, useLayoutEffect, type ReactNode } from 'react';
import { OPEN_AGENT_PANEL_EVENT } from '@/lib/agentPanelNav';
import { OPEN_BOTTOM_TAB_EVENT } from '@/lib/bottomPanelNav';
import { PluginLayoutSlot, PluginSlot } from './PluginSlot';
import { PluginWorkspaceTabs } from './PluginWorkspaceTabs';
import { bottomPanelSlot, rightPanelSlot, useHostWorkspace, usePluginWorkspace } from './pluginWorkspace';

/** 主区域切换时保留终端或助手实例。右侧固定栏和授权窗口仍由宿主管理。 */
export function DesktopPluginWorkspace({ children, exclusive = false, agentPrimary = false }: {
  children: ReactNode; exclusive?: boolean; agentPrimary?: boolean;
}) {
  const workspace = usePluginWorkspace();
  const right = usePluginWorkspace(rightPanelSlot);
  const bottom = usePluginWorkspace(bottomPanelSlot);
  const { reveal, showHost } = useHostWorkspace();
  useLayoutEffect(() => { if (exclusive) showHost(false); }, [exclusive, showHost]);
  useEffect(() => {
    const event = agentPrimary ? OPEN_AGENT_PANEL_EVENT : OPEN_BOTTOM_TAB_EVENT;
    const jump = () => showHost();
    window.addEventListener(event, jump);
    return () => window.removeEventListener(event, jump);
  }, [agentPrimary, showHost]);
  return (
    <div className="flex min-h-0 min-w-0 flex-1">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <PluginWorkspaceTabs workspace={workspace} />
        <PluginLayoutSlot name="app.workspace.body" hidden={!!workspace.selected} disabled={exclusive} revealOriginal={reveal} revealPart="main"
          className="flex-1 overflow-hidden" bodyClassName="overflow-auto overscroll-contain">
          {children}
        </PluginLayoutSlot>
        {bottom.tabs.length > 0 && (
          <aside data-plugin-panel="bottom" className="flex h-60 max-h-[45%] min-h-0 shrink-0 flex-col border-t border-edge-subtle bg-surface">
            <PluginWorkspaceTabs workspace={bottom} panelTitle="底部面板" />
          </aside>
        )}
      </div>
      {right.tabs.length > 0 && (
        <aside data-plugin-panel="right" className="flex w-80 max-w-[45%] min-w-0 shrink-0 flex-col border-l border-edge-subtle bg-surface">
          <PluginWorkspaceTabs workspace={right} panelTitle="右侧面板" />
        </aside>
      )}
    </div>
  );
}

/** 侧栏收起时也保留宿主视图。插件区独立滚动，始终给连接列表等原有面板留出空间。 */
export function DesktopPluginSidebar({ open, children }: { open: boolean; children: ReactNode }) {
  return (
    <div className="flex h-full min-h-0 flex-col">
      <PluginLayoutSlot name="app.sidebar.body" disabled={!open} className="flex-1"
        bodyClassName="overflow-auto overscroll-contain">
        <div className="min-h-0 flex-1">
          <Suspense fallback={null}>{children}</Suspense>
        </div>
      </PluginLayoutSlot>
      {open && <PluginSlot name="app.sidebar.inline"
        className="max-h-[45%] shrink-0 overflow-auto overscroll-contain border-t border-edge-subtle px-3" />}
    </div>
  );
}
