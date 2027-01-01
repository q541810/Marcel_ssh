import { useContext, type ReactNode } from 'react';
import { PluginLayoutSlot } from '@/components/plugins/PluginSlot';
import { AgentInputPlugins } from './AgentInputPlugins';
import { AgentPluginContext } from './agentPluginContext';

interface Props {
  enabled: boolean;
  conversationId: string | null;
  mobile?: boolean;
  commandOpen: boolean;
  editor: ReactNode;
  tools: ReactNode;
  /** 原生发送、排队、停止和取消压缩。隐藏编辑器时只能控制正在运行的任务。 */
  actions: (editorVisible: boolean) => ReactNode;
}

/**
 * 只移动宿主绘制的部件。草稿、选区、附件和按钮回调都不进入插件的表单或模板。
 * 默认工具栏仍然用原来的左右两组。替换布局的任务控制留在可滚动表单之外。
 */
export function AgentComposerLayout({ enabled, conversationId, mobile, commandOpen, editor, tools, actions }: Props) {
  const targets = useContext(AgentPluginContext);
  const host = targets?.conversationId === conversationId ? targets.input : undefined;
  const toolbar = mobile
    ? 'group/toolbar flex items-center gap-y-3 px-1.5 pb-1.5 max-[440px]:has-[[data-queue-actions]]:flex-wrap'
    : 'flex items-center px-1.5 pb-1.5';
  return (
    <PluginLayoutSlot
      name="agent.composer"
      host={host}
      disabled={!enabled || !host}
      revealOriginal={commandOpen}
      revealPart="editor"
      className="shrink-0"
      bodyClassName="max-h-[max(6rem,min(45dvh,calc((100dvh-var(--ime-bottom,0px))*0.45)))] overflow-auto overscroll-contain [&_[data-agent-mode]]:static"
      parts={{
        editor: <div className="min-w-0 w-full">{editor}<AgentInputPlugins /></div>,
        tools: <div className="flex min-w-0 items-center">{tools}</div>,
      }}
      defaultLayout={(parts, wrapped) => (
        <>
          {parts.editor}
          <div data-agent-toolbar className={toolbar}>
            {parts.tools}
            {!wrapped && <div className="flex-1" />}
            {!wrapped && actions(true)}
          </div>
        </>
      )}
      afterCustom={(visible) => {
        const controls = actions(visible.has('editor'));
        return controls && <div data-agent-toolbar className={toolbar + ' justify-end pt-1.5'}>{controls}</div>;
      }}
    />
  );
}
