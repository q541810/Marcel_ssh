import { useEffect, useState, type KeyboardEvent } from 'react';
import { usePluginEntries } from './pluginUiRuntime';
import { bottomPanelSlot, rightPanelSlot, workspaceTabSlot } from './pluginWorkspace';

/** 回车用于打开所选入口，不能让底层的审批或输入框同时响应。Escape 仍由浮层处理。 */
export function stopPluginNavigationKey(event: KeyboardEvent) {
  if (event.key !== 'Escape') event.stopPropagation();
}

/** 仅收录不依赖会话、文件或消息的应用入口。两端共用同一份分组与顺序。 */
export function usePluginWorkbench(mobile = false) {
  const workspace = usePluginEntries('app.workspace');
  const tabs = usePluginEntries(workspaceTabSlot);
  const right = usePluginEntries(rightPanelSlot);
  const bottom = usePluginEntries(bottomPanelSlot);
  const commands = usePluginEntries('app.command');
  const sidebar = usePluginEntries('app.sidebar');
  const inline = usePluginEntries('app.sidebar.inline');
  const body = usePluginEntries('app.sidebar.body');
  const groups = [
    { title: '工作区标签页', entries: tabs },
    { title: mobile ? '全屏面板' : '右侧面板', entries: right },
    { title: '底部面板', entries: bottom },
    { title: '工作台', entries: workspace },
    { title: '命令', entries: commands },
    { title: '侧边栏', entries: sidebar },
  ];
  const searchable = groups.some((group) => group.entries.length > 0);
  const available = searchable || (mobile && (inline.length > 0 || body.length > 0));
  const [open, setOpen] = useState(false);

  // 若最后一个入口消失，之后授权的同名或其它插件不能自动弹出工作台。
  useEffect(() => {
    if (!available) setOpen(false);
  }, [available]);

  return {
    groups,
    searchable,
    sidebar,
    available,
    open: available && open,
    show: () => setOpen(true),
    close: () => setOpen(false),
  };
}
