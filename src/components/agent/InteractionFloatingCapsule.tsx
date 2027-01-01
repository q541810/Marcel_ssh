import React, { useEffect, useRef } from 'react';
import type { ActiveInteractionPayload } from '@/lib/types';
import { DISPOSITION_LABELS } from '@/lib/constants';
import Badge from '@/components/ui/Badge';
import { Maximize2, Check, X, ShieldAlert, HelpCircle, KeyRound } from 'lucide-react';
import { registerCapsuleTarget } from '@/stores/capsuleFlyAnimation';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { formatInteractionSessionLabel } from '@/lib/privacy';
import { ApprovalToolName } from './PluginApproval';
import { isWorkflowApproval, isWorkflowTool } from '@/lib/toolCatalog';

interface InteractionFloatingCapsuleProps {
  interaction: ActiveInteractionPayload;
  sessionName?: string;
  onExpand: () => void;
  onApprove?: () => void;
  onReject?: () => void;
  onNavigateToContext?: (e?: React.MouseEvent) => void;
  isCurrentContext?: boolean;
}

export const InteractionFloatingCapsule: React.FC<InteractionFloatingCapsuleProps> = ({
  interaction,
  sessionName,
  onExpand,
  onApprove,
  onReject,
  onNavigateToContext,
  isCurrentContext = true,
}) => {
  const capsuleRef = useRef<HTMLDivElement>(null);
  const privacyMode = usePrivacyMode();

  useEffect(() => {
    registerCapsuleTarget(capsuleRef.current);
    return () => registerCapsuleTarget(null);
  }, []);

  const isApproval = interaction.kind === 'approval' && interaction.approval;
  // 收起后看不见模型去向、派发指令或执行目标。必须先展开核对再同意。
  const needsDetails = isApproval && isWorkflowTool(isApproval.toolName) &&
    (!isWorkflowApproval(isApproval.toolName, isApproval.metadata) || isApproval.metadata.action !== 'resume');
  const isCredential = interaction.kind === 'credential';

  const disposition = interaction.approval?.disposition;
  const questionCount = interaction.question?.questions.length ?? 0;

  return (
    <div
      ref={capsuleRef}
      className="fixed bottom-5 right-5 z-50 pointer-events-auto max-w-[calc(100vw-2.5rem)] animate-fadeIn"
    >
      <div
        onClick={onExpand}
        className="group relative flex items-center gap-3 p-3 pl-3.5 pr-3 rounded-2xl bg-surface/95 backdrop-blur-xl border border-edge/80 hover:border-edge-strong text-fg shadow-overlay transition-colors duration-200 pressable cursor-pointer select-none"
      >
        {/* Subtle status icon container without aggressive glow */}
        <div className="relative flex items-center justify-center h-8 w-8 rounded-xl bg-surface-raised border border-edge shrink-0">
          {isApproval ? (
            <ShieldAlert className="w-4 h-4 text-amber-400" />
          ) : isCredential ? <KeyRound className="w-4 h-4 text-amber-400" /> : (
            <HelpCircle className="w-4 h-4 text-indigo-400" />
          )}
        </div>

        {/* Main Content Area */}
        <div className="min-w-0 flex-1 pr-1">
          <div className="flex items-center gap-2 mb-0.5">
            <span className="text-meta font-semibold text-fg truncate max-w-[200px]">
              {isApproval
                ? <>需要批准：<ApprovalToolName name={isApproval.toolName} metadata={isApproval.metadata} /></>
                : isCredential ? '等待输入 sudo 密码' : `回答提问 (${questionCount} 项)`}
            </span>
            {disposition && (
              <Badge variant={disposition} size="sm">
                {DISPOSITION_LABELS[disposition]}
              </Badge>
            )}
            {(interaction.queueLength ?? 1) > 1 && (
              <span className="text-caption px-1.5 py-0.5 bg-surface-raised rounded-full text-fg-secondary border border-edge font-medium shrink-0">
                1/{interaction.queueLength}
              </span>
            )}
          </div>

          {/* Context Info (Session name & conversation title) */}
          <div className="flex items-center gap-1 text-caption text-fg-secondary truncate max-w-[240px]">
            <span className="text-fg-secondary truncate">
              {sessionName ?? formatInteractionSessionLabel(interaction.sessionTarget, privacyMode)}
            </span>
            {interaction.conversationTitle && (
              <>
                <span className="text-fg-disabled">·</span>
                <span className="truncate text-fg-secondary">{interaction.conversationTitle}</span>
              </>
            )}
          </div>
        </div>

        {/* Quick Action Button Group */}
        <div
          className="flex items-center gap-1.5 shrink-0 border-l border-edge-subtle pl-2.5"
          onClick={(e) => e.stopPropagation()}
        >
          {/* 当审批不在当前会话时，提供直接切过去的跳转按钮 */}
          {!isCurrentContext && onNavigateToContext && (
            <button
              type="button"
              onClick={(e) => onNavigateToContext(e)}
              className="px-2 py-1.5 rounded-xl bg-fill hover:bg-fill-strong pressable text-indigo-300 text-meta font-medium border border-edge transition-colors flex items-center gap-1"
              title="切换到该任务所在的会话"
            >
              <span>跳转</span>
            </button>
          )}

          {isApproval && onReject && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onReject();
              }}
              className="p-2 rounded-xl bg-fill hover:bg-red-950/80 hover:text-red-200 hover:border-red-500/40 text-fg-secondary border border-edge pressable transition-colors"
              title="拒绝"
              aria-label="拒绝"
            >
              <X className="w-4 h-4" />
            </button>
          )}

          {isApproval && !needsDetails && onApprove && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onApprove();
              }}
              className="p-2 rounded-xl bg-indigo-600 hover:bg-indigo-500 text-white shadow-sm pressable transition-colors"
              title="批准"
              aria-label="批准"
            >
              <Check className="w-4 h-4" strokeWidth={2.5} />
            </button>
          )}

          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onExpand();
            }}
            className="p-2 rounded-xl bg-fill hover:bg-fill-strong text-fg-secondary hover:text-fg border border-edge pressable transition-colors"
            title="展开弹窗"
            aria-label="展开"
          >
            <Maximize2 className="w-4 h-4" />
          </button>
        </div>
      </div>
    </div>
  );
};
