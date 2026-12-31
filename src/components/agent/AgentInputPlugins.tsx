import { memo } from 'react';
import { PluginSlot } from '@/components/plugins/PluginSlot';

// 每个入口单独按可视宽度折行，长结果不能把一整排工具撑到屏幕外。
const group = 'contents [&>*]:shrink-0';

/** 扩展独占一条可横滑的行，窄屏上也不挤占切模型、停止和排队的位置。
 * 两端都不把草稿交给入口，输入时也不用重渲染整排插件。 */
export const AgentInputPlugins = memo(function AgentInputPlugins() {
  return (
    <div
      role="group"
      aria-label="输入区插件"
      className="flex max-h-24 items-center-safe gap-2 overflow-auto overscroll-x-contain p-2 empty:hidden"
    >
      <PluginSlot name="agent.input.left" className={group} />
      <PluginSlot name="agent.input.right" className={`${group} [&>:first-child]:ml-auto`} />
    </div>
  );
});
