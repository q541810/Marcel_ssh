import { useCallback, useState, useEffect } from 'react';
import { taskOriginSessionId } from '@/lib/taskCenterLabels';
import { requestOpenAgentPanel } from '@/lib/agentPanelNav';
import { isLocalSessionId } from '@/lib/toolCatalog';
import { useInteractionStore } from '@/stores/interactionStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useConversationStore } from '@/stores/conversationStore';
import { sessionConversationBindingManager } from '@/stores/sessionConversationBindingManager';
import { useTaskStore } from '@/stores/taskStore';
import ApprovalDialog from '@/components/agent/ApprovalDialog';
import QuestionPanel from '@/components/agent/QuestionPanel';
import SudoPasswordDialog from '@/components/agent/SudoPasswordDialog';
import { InteractionFloatingCapsule } from './InteractionFloatingCapsule';
import { flyToInteractionCapsule } from '@/stores/capsuleFlyAnimation';
import { openRiskRule } from '@/stores/riskRuleNav';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { formatInteractionSessionLabel } from '@/lib/privacy';

export default function GlobalInteractionOverlay() {
  const current = useInteractionStore((s) => s.currentInteraction);
  const approve = useInteractionStore((s) => s.approve);
  const reject = useInteractionStore((s) => s.reject);
  const answerQuestion = useInteractionStore((s) => s.answerQuestion);
  const stopTask = useTaskStore((s) => s.stopTask);
  const privacyMode = usePrivacyMode();

  const activeSessionId = useSessionStore((s) => s.activeSessionId);
  const setActiveSession = useSessionStore((s) => s.setActiveSession);

  const activeConversationId = useConversationStore((s) => s.activeConversationId);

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

  const handleNavigate = useCallback((e?: React.MouseEvent) => {
    if (!current) return;
    requestOpenAgentPanel();
    const jumpSessionId = taskOriginSessionId(
      current.sessionId,
      current.taskId,
      useTaskStore.getState().tasks,
    );
    if (jumpSessionId && activeSessionId !== jumpSessionId) {
      setActiveSession(jumpSessionId);
    }
    if (current.conversationId && activeConversationId !== current.conversationId) {
      void sessionConversationBindingManager.openConversation(current.conversationId);
    }
    // 触发飞入动画并自动最小化弹窗
    const origin = e ? { x: e.clientX, y: e.clientY } : undefined;
    flyToInteractionCapsule(origin);
    setMinimized(true);
  }, [current, activeSessionId, activeConversationId, setActiveSession]);

  /**
   * 收起当前交互：飞到右下角浮动药丸，**不作答**。
   *
   * 它同时挂在 `onMinimize`（标题栏的收起按钮）和 `onClose`（点背景 / Esc）上。
   * `onClose` 以前接的是 `reject` —— 一次误触就替用户判了「拒绝」，而且不可逆
   * （模型收到「用户拒绝」就换方案走了）。审批是安全决定，答案只能来自显式按钮。
   */
  const minimizeInteraction = useCallback((e?: React.MouseEvent) => {
    const origin = e ? { x: e.clientX, y: e.clientY } : undefined;
    flyToInteractionCapsule(origin);
    setMinimized(true);
  }, []);

  if (!current) return null;

  // 最小化展示状态：渲染右下角半透明悬浮胶囊
  if (minimized) {
    return (
      <InteractionFloatingCapsule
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
    return <SudoPasswordDialog key={current.interactionId} interaction={current} onMinimize={minimizeInteraction} />;
  }

  if (current.kind === 'approval' && current.approval) {
    return (
      // key：审批切换必须重挂载，理由输入等内部状态不能从上一条审批漏进下一条
      <ApprovalDialog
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
          // 先收起弹窗（不作答），再去设置里定位那条规则；审批仍挂在右下角胶囊上。
          minimizeInteraction();
          openRiskRule(ruleId);
        }}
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
          // 反过来的话 stopTask 会先把待审批请求按「拒绝但无理由」清掉，
          // 理由就丢了。
          await reject(current.taskId, current.approval.toolCallId, reason);
          await stopTask(current.taskId);
        }}
        open={true}
        onClose={minimizeInteraction}
        sessionName={formatInteractionSessionLabel(current.sessionTarget, privacyMode)}
        conversationTitle={current.conversationTitle}
        isCurrentContext={isCurrentContext}
        onNavigateToContext={handleNavigate}
        queueLength={current.queueLength}
        onMinimize={minimizeInteraction}
      />
    );
  }

  if (current.kind === 'question' && current.question) {
    return (
      <div className="fixed inset-x-0 bottom-0 z-50 flex justify-center pointer-events-none animate-fadeIn">
        {/* 底部居中限宽：保持 bottom-sheet 语义，但宽度封顶不再横贯全屏
            （全宽下选项按钮被拉得无法使用）。pointer-events-auto 只让
            面板本身可交互，两侧留白不拦截点击。 */}
        <div className="pointer-events-auto w-full max-w-2xl px-3 pb-3 sm:px-4 sm:pb-5 drop-shadow-overlay">
          {/* key：交互切换必须重挂载。面板内部题号/答案按首份 questions 定格，
              不重挂的话 2 题切 1 题会越界渲染崩掉整棵树（2026-10-06 线上爆炸） */}
          <QuestionPanel
            key={current.interactionId}
            questionId={current.question.questionId}
            questions={current.question.questions}
            onSubmit={(_qid, answers) => {
              if (current.question) {
                void answerQuestion(current.taskId, current.question.questionId, answers);
              }
            }}
            onCancel={() => {
              if (current.question) {
                const empty = current.question.questions.map(() => ({ selected: [], custom: '' }));
                void answerQuestion(current.taskId, current.question.questionId, empty);
              }
            }}
            sessionName={formatInteractionSessionLabel(current.sessionTarget, privacyMode)}
            conversationTitle={current.conversationTitle}
            isCurrentContext={isCurrentContext}
            onNavigateToContext={handleNavigate}
            queueLength={current.queueLength}
            onMinimize={(e) => {
              const origin = e ? { x: e.clientX, y: e.clientY } : undefined;
              flyToInteractionCapsule(origin);
              setMinimized(true);
            }}
          />
        </div>
      </div>
    );
  }

  return null;
}

