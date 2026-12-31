import { Puzzle } from 'lucide-react';
import type { ReactNode } from 'react';
import type { UiPresentation } from '@/lib/pluginUi';

export interface PluginShellProps {
  title: string;
  pluginName: string;
  presentation: UiPresentation;
  /** 桌面面板与浮窗可以同时存在，重新激活不重建插件页。 */
  front?: boolean;
  onActivate?: () => void;
  /** 用户确认退出时立即取消操作，保留外壳直到动画播放结束。 */
  onClosing?: () => void;
  onClose: () => void;
  children: ReactNode;
}

/** 来源和标题始终由宿主绘制，独立于可滚动的插件内容。 */
export function PluginShellTitle({ title, pluginName }: Pick<PluginShellProps, 'title' | 'pluginName'>) {
  return (
    <div className="min-w-0 flex-1">
      <h2 className="truncate text-title text-fg" title={title}>{title}</h2>
      <div className="mt-0.5 flex items-center gap-1 text-meta font-normal text-fg-secondary">
        <Puzzle aria-hidden size={13} strokeWidth={1.5} className="shrink-0" />
        <span className="shrink-0">本机插件</span>
        <bdi className="truncate" title={pluginName}>{pluginName}</bdi>
      </div>
    </div>
  );
}
