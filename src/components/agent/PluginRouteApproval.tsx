import type { ToolCallInfo } from '@/lib/types';
import { routeApproval } from './pluginApprovalLabels';

export function PluginRouteApproval({ toolCall }: { toolCall: ToolCallInfo }) {
  const route = routeApproval(toolCall);
  if (!route) {
    return <p className="text-meta text-amber-300">无法核实切换目标，请拒绝并重新发起任务。</p>;
  }

  return (
    <>
      {route.status && (
        <p className="text-meta text-fg-secondary">
          当前模型{route.status === 429 ? '已限流' : '暂不可用'}（{route.status}），插件建议换模型重试。
        </p>
      )}
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-2 text-meta">
        <dt className="text-fg-secondary">当前</dt>
        <dd className="text-fg-secondary">
          <bdi>{route.from.channel}</bdi> · <bdi>{route.from.model}</bdi>
          <div><bdi>{route.from.service}</bdi></div>
        </dd>
        <dt className="text-fg-secondary">切换到</dt>
        <dd className="text-fg">
          <strong className="font-medium"><bdi>{route.to.channel}</bdi> · <bdi>{route.to.model}</bdi></strong>
          <div><bdi>{route.to.service}</bdi></div>
        </dd>
      </dl>
      <p className="text-meta leading-relaxed text-amber-300">
        同意后，会把本次主对话所需的历史消息、工具结果和图片发给新模型，可能产生费用。
      </p>
      <p className="text-meta leading-relaxed text-fg-secondary">
        仅本次任务的主对话使用新模型。子任务、审批、摘要和下次发送仍按原设置。拒绝将停止本轮。
      </p>
    </>
  );
}
