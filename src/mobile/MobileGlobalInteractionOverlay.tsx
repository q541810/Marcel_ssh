import { useMobileSessions } from './mobileSessions';
import { requestMobileTab } from '@/lib/mobileTabs';
import { useCallback, useState, useEffect } from 'react';
import { taskOriginSessionId } from '@/lib/taskCenterLabels';
import { isLocalSessionId } from '@/lib/toolCatalog';
import { useTaskStore } from '@/stores/taskStore';
import { useInteractionStore } from '@/stores/interactionStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useConversationStore } from '@/stores/conversationStore';
import { sessionConversationBindingManager } from '@/stores/sessionConversationBindingManager';
import MobileApprovalSheet from '@/mobile/MobileApprovalSheet';
import MobileQuestionPanel from '@/mobile/MobileQuestionPanel';
import SudoPasswordDialog from '@/components/agent/SudoPasswordDialog';
import { InteractionFloatingCapsule } from '@/components/agent/InteractionFloatingCapsule';
import { openRiskRule } from '@/stores/riskRuleNav';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { formatInteractionSessionLabel } from '@/lib/privacy';

export default function MobileGlobalInteractionOverlay() {
  const current = useInteractionStore((s) => s.currentInteraction);
  const approve = useInteractionStore((s) => s.approve);
  const reject = useInteractionStore((s) => s.reject);
  const answerQuestion = useInteractionStore((s) => s.answerQuestion);
  const stopTask = useTaskStore((s) => s.stopTask);
  const privacyMode = usePrivacyMode();

  const activeSessionId = useSessionStore((s) => s.activeSessionId);
  const sessions = useSessionStore((s) => s.sessions);
  const setActiveSession = useSessionStore((s) => s.setActiveSession);

  const activeConversationId = useConversationStore((s) => s.activeConversationId);

  const originId = useTaskStore((s) =>
    current ? taskOriginSessionId(current.sessionId, current.taskId, s.tasks, sessions) : null,
  );
  const originTab = useMobileSessions((s) => (originId ? s.deck.tabs[originId] : undefined));
  const multipleTabs = useMobileSessions((s) => s.deck.order.length > 1);
  const fromChild = useTaskStore((s) => !!current && !!s.tasks[current.taskId]?.parentTaskId);
  const address = formatInteractionSessionLabel(current?.sessionTarget, privacyMode);
  const tabName =
    originTab?.label || (originTab && (multipleTabs || originTab.ordinal > 1) ? `标签 ${originTab.ordinal}` : '');
  const sessionName = tabName ? `${tabName} · ${address}` : address;

  // 用户是否主动最小化了当前交互
  const [minimized, setMinimized] = useState(false);

  // 当交互变化（新请求到达）时，默认展开弹窗
  useEffect(() => {
    setMinimized(false);
  }, [current?.interactionId]);

  // 「当前就在这条上下文里」：远端交互比会话 + 对话两项；本机交互没有会话可比
  // （哨兵永远不等于 activeSessionId），只比对话 —— 否则用户明明正看着那条子
  // 对话，胶囊还在催他「跳转」到一个跳不过去的地方。
  const isCurrentContext =
    current != null &&
    activeConversationId === current.conversationId &&
    (isLocalSessionId(current.sessionId) || activeSessionId === current.sessionId);

  const handleNavigate = useCallback(() => {
    if (!current) return;
    const jumpSessionId = taskOriginSessionId(
      current.sessionId,
      current.taskId,
      useTaskStore.getState().tasks,
      sessions,
    );
    if (jumpSessionId && activeSessionId !== jumpSessionId) {
      setActiveSession(jumpSessionId);
    }
    if (current.conversationId && activeConversationId !== current.conversationId) {
      void sessionConversationBindingManager.openConversation(current.conversationId);
    }
    useMobileSessions.setState({ listing: false, panel: null });
    requestMobileTab('agent');
    // 点击跳转后自动最小化弹窗，避免遮挡聊天内容
    setMinimized(true);
  }, [current, activeSessionId, activeConversationId, setActiveSession, sessions]);

  if (!current) return null;

  // 最小化展示状态：渲染右下角半透明悬浮胶囊
  if (minimized) {
    return (
      <InteractionFloatingCapsule
        sessionName={sessionName}
        interaction={current}
        onExpand={() => setMinimized(false)}
        onApprove={
          current.kind === 'approval' && current.approval
            ? () => {
                if (current.approval) {
                  void approve(current.taskId, current.approval.toolCallId);
                }
              }
            : undefined
        }
        onReject={
          current.kind === 'approval' && current.approval
            ? () => {
                if (current.approval) {
                  void reject(current.taskId, current.approval.toolCallId);
                }
              }
            : undefined
        }
        onNavigateToContext={handleNavigate}
        isCurrentContext={isCurrentContext}
      />
    );
  }

  if (current.kind === 'credential' && current.credential) {
    return (
      <SudoPasswordDialog
        sessionName={sessionName}
        key={current.interactionId}
        interaction={current}
        onMinimize={() => setMinimized(true)}
      />
    );
  }

  if (current.kind === 'approval' && current.approval) {
    return (
      // key：审批切换必须重挂载，理由输入等内部状态不能从上一条审批漏进下一条
      <MobileApprovalSheet
        key={current.interactionId}
        toolCall={{
          id: current.approval.toolCallId,
          name: current.approval.toolName,
          arguments: current.approval.arguments,
          disposition: current.approval.disposition,
          reasons: current.approval.reasons,
          metadata: current.approval.metadata,
          ruleIds: current.approval.ruleIds,
        }}
        onOpenRiskRule={(ruleId) => {
          // 先收起面板（不作答），再去设置里定位那条规则；审批仍挂在悬浮胶囊上。
          setMinimized(true);
          openRiskRule(ruleId);
        }}
        open={true}
        onApprove={() => {
          if (current.approval) {
            void approve(current.taskId, current.approval.toolCallId);
          }
        }}
        onReject={(reason?: string) => {
          if (current.approval) {
            void reject(current.taskId, current.approval.toolCallId, reason);
          }
        }}
        onRejectAndStop={async (reason?: string) => {
          if (!current.approval) return;
          // 顺序要紧：先拒绝（理由要走交互队列送出去），再停任务。
          // 反过来的话 stopTask 会先把待审批请求按「拒绝但无理由」清掉，理由就丢了。
          await reject(current.taskId, current.approval.toolCallId, reason);
          await stopTask(current.taskId);
        }}
        sessionName={sessionName}
        conversationTitle={current.conversationTitle}
        isCurrentContext={isCurrentContext}
        otherContextLabel={
          originId && activeSessionId === originId
            ? fromChild ? '来自本标签的子 Agent' : '来自本标签的其他对话'
            : undefined
        }
        onNavigateToContext={handleNavigate}
        queueLength={current.queueLength}
        onMinimize={() => setMinimized(true)}
      />
    );
  }

  // 任务进行中的提问：agent 在等答案，像审批一样从底部升起（无论用户在哪一页）。
  if (current.kind === 'question' && current.question) {
    return (
      <div className="pointer-events-auto fixed inset-x-0 bottom-0 z-50 shadow-overlay animate-fadeIn">
        {/* key：交互切换必须重挂载。面板内部题号/答案按首份 questions 定格，
            不重挂的话 2 题切 1 题会越界渲染崩掉整棵树（2026-10-06 线上爆炸） */}
        <MobileQuestionPanel
          key={current.interactionId}
          questionId={current.question.questionId}
          questions={current.question.questions}
          onSubmit={(_qid, answers) => {
            if (current.question) {
              void answerQuestion(current.taskId, current.question.questionId, answers);
            }
          }}
          sessionName={sessionName}
          conversationTitle={current.conversationTitle}
          onNavigateToContext={handleNavigate}
          queueLength={current.queueLength}
          onMinimize={() => setMinimized(true)}
        />
      </div>
    );
  }

  return null;
}

