import { memo, useContext } from 'react';
import { PluginSlot } from '@/components/plugins/PluginSlot';
import { AgentPluginContext } from './agentPluginContext';

// 每个入口单独按可视宽度折行，长结果不能把一整排工具撑到屏幕外。
const group = 'contents [&>*]:shrink-0';

/** 扩展独占一条可横滑的行，窄屏上也不挤占切模型、停止和排队的位置。
 * 输入时不订阅或分发草稿，宿主只在用户授权并点按时读取。 */
export const AgentInputPlugins = memo(function AgentInputPlugins() {
  const host = useContext(AgentPluginContext)?.input;
  return (
    <div
      role="group"
      aria-label="输入区插件"
      className="flex max-h-24 items-center-safe gap-2 overflow-auto overscroll-x-contain p-2 empty:hidden"
    >
      <PluginSlot name="agent.input.left" host={host} className={group} />
      <PluginSlot name="agent.input.right" host={host} className={`${group} [&>:first-child]:ml-auto`} />
    </div>
  );
});
