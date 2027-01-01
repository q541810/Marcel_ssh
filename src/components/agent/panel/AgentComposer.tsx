import { useRef } from 'react';
import { Plus } from 'lucide-react';
import { useDebugStore, DEBUG_REASONING_EFFORTS } from "@/stores/debugStore";
import { effectiveModel, modelLabel, modelReasoningEfforts } from "@/lib/llmRegistry";
import type { AgentConversation, AgentMode, LlmRegistry, SessionStatus, Skill } from "@/lib/types";
import { AgentDraft, AgentTextarea } from "../AgentDraft";
import { AgentComposerLayout } from "../AgentComposerLayout";
import { useAgentInputMaxHeight } from "@/hooks/useViewportSize";
import { useFileDrop } from "@/hooks/useFileDrop";
import AgentCommandMenu, {
  type AgentCommandMenuHandle,
} from "../AgentCommandMenu";
import { ReasoningEffortPicker } from "../ReasoningEffortPicker";
import type { AgentAttachments } from "@/hooks/useAgentAttachments";
import DraftAttachments from "../DraftAttachments";
import DraftSkillChips from "../DraftSkillChips";
import AgentQueueTray from "../AgentQueueTray";
import { ModeSelector } from "./ModeSelector";
import { SendControlButton } from "./SendControlButton";

type AgentComposerProps = {
  /** 双端共用附件 manager 的事件适配。 */
  attachments: AgentAttachments;
  mode: AgentMode;
  setMode: (mode: AgentMode) => void;
  isRunning: boolean;
  isStopping: boolean;
  isCompacting: boolean;
  canInteract: boolean;
  /** activeSession?.status —— 占位文案按连接状态降级。 */
  activeSessionStatus: SessionStatus | undefined;
  commandMenuOpen: boolean;
  commandMenuRef: React.RefObject<AgentCommandMenuHandle>;
  /** 输入框 ref：发送失败回焦、插入技能、撤回回填都要聚焦它（父级持有）。 */
  inputRef: React.RefObject<HTMLTextAreaElement>;
  onKeyDown: (e: React.KeyboardEvent) => void;
  onPickSkill: (skill: Skill) => void;
  onCompact: () => void;
  onFork: () => void;
  setInput: (text: string | ((prev: string) => string)) => void;
  registry: LlmRegistry;
  activeConversation: AgentConversation | null;
  activeConversationId: string | null;
  setConversationModel: (
    conversationId: string,
    modelId: string | null,
    scope?: 'conversationOnly',
  ) => Promise<void>;
  setConversationEffort: (
    conversationId: string,
    reasoningEffort: string | null,
  ) => Promise<void>;
  onSend: () => void;
  onInsert?: () => void;
  onStop: () => void;
  onCancelCompaction: () => void;
};

/** 主对话输入区：拖拽/粘贴、`/` 命令面板、模式与模型选择、三态发送键。 */
export function AgentComposer({
  attachments,
  mode,
  setMode,
  isRunning,
  isStopping,
  isCompacting,
  canInteract,
  activeSessionStatus,
  commandMenuOpen,
  commandMenuRef,
  inputRef,
  onKeyDown,
  onPickSkill,
  onCompact,
  onFork,
  setInput,
  registry,
  activeConversation,
  activeConversationId,
  setConversationModel,
  setConversationEffort,
  onSend,
  onInsert,
  onStop,
  onCancelCompaction,
}: AgentComposerProps) {
  const {
    dragOver,
    handleDragOver,
    handleDragLeave,
    handleDrop,
    handleAttach,
    handlePaste,
  } = attachments;
  const selectedSkillIds = attachments.skills.map((skill) => skill.skillId);
  const composerRef = useRef<HTMLDivElement>(null);
  const { isDragging } = useFileDrop(
    attachments.handleAttachmentPaths, canInteract, undefined, composerRef,
  );
  const inputMaxHeight = useAgentInputMaxHeight(composerRef);
  const forceReasoningEffortPicker = useDebugStore(
    (s) => s.forceReasoningEffortPicker,
  );

  return (
    <AgentDraft draftKey={attachments.draftKey}>{(input) => {
    const hasContent =
      !!input.trim() || attachments.items.length > 0 || attachments.skills.length > 0;
    return (
    <div
      ref={composerRef}
      className="mono-composer flex-shrink-0 p-3 border-t border-edge-subtle [container-type:inline-size]"
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      <div className="agent-content-column">
      {/* 压缩中常驻的原因说明：发送键这时是「取消压缩」，回车也发不出去，
          没有这一行用户只会觉得输入框坏了。配色跟随会话里那张进行中卡。 */}
      {isCompacting && (
        <div className="mb-2 flex items-center gap-2 px-2 py-1.5 rounded-md bg-violet-950/50 border border-violet-800/50 text-meta text-violet-200">
          <span className="h-2 w-2 shrink-0 rounded-full bg-violet-400/90" />
          正在压缩上下文，完成后即可发送（可点右下角取消）
        </div>
      )}
      <AgentQueueTray
        conversationId={attachments.conversationId}
        onPulledBack={() => requestAnimationFrame(() => inputRef.current?.focus())}
      />
      <DraftSkillChips attachments={attachments} />
      <DraftAttachments attachments={attachments} />
      <div
        className={`agent-input relative rounded-xl bg-surface-raised border transition-colors focus-within:border-indigo-500 ${
          dragOver || isDragging
            ? "border-indigo-400 ring-1 ring-indigo-500/40"
            : "border-edge"
        }`}
      >
        {/* `/` 命令面板：锚定输入框上方，键盘事件由面板消费 */}
        <AgentCommandMenu
          ref={commandMenuRef}
          open={commandMenuOpen}
          query={commandMenuOpen ? input.slice(1) : ""}
          currentMode={mode}
          onSelectMode={setMode}
          onPickSkill={onPickSkill}
          selectedSkillIds={selectedSkillIds}
          onCompact={onCompact}
          onFork={onFork}
          onClose={() => setInput("")}
        />
        <AgentComposerLayout
          enabled={canInteract}
          conversationId={attachments.conversationId}
          commandOpen={commandMenuOpen}
          editor={
            <AgentTextarea
              draftKey={attachments.draftKey}
              ref={inputRef}
              rows={1}
              maxHeight={inputMaxHeight}
              onKeyDown={onKeyDown}
              onPaste={handlePaste}
              placeholder={
                activeSessionStatus === "connecting"
                  ? "正在连接服务器..."
                  : canInteract
                    ? isRunning
                      ? "补充消息，回车加入队列…"
                      : "描述您想要做的事情，输入 / 可查看命令..."
                    : "请先连接到服务器..."
              }
              disabled={!canInteract}
              className="w-full px-4 pt-3 pb-1.5 text-read text-fg placeholder:text-fg-tertiary bg-transparent outline-none disabled:opacity-50 resize-none overflow-y-auto leading-relaxed"
            />
          }
          tools={<>
            {/* + 附件按钮 — 图片/文本文件导入 */}
            <button
              type="button"
              onClick={() => void handleAttach()}
              disabled={!canInteract}
              className="flex-shrink-0 p-1.5 -ml-0.5 rounded-full text-fg-secondary hover:text-fg hover:bg-state-mid/50 disabled:opacity-30 disabled:cursor-not-allowed transition-colors duration-120 pressable"
              title="添加图片或文本文件"
              aria-label="添加图片或文本文件"
            >
              <Plus className="w-[18px] h-[18px]" strokeWidth={1.5} />
            </button>
            {/* Mode selector — 空间不足时可收缩，文案窄时优先让位 */}
            <ModeSelector mode={mode} setMode={setMode}
              profileSession={{ conversationId: activeConversationId, registry, setConversationModel }} />

            {/* 模型设置：模型切换与思考强度合并为一个入口。 */}
            {(() => {
              // 生效模型语义：会话记忆 → 全局最近使用 → 首个
              const effModel = effectiveModel(registry, activeConversation?.modelId);
              const declaredEfforts = modelReasoningEfforts(effModel);
              const efforts = declaredEfforts.length > 0
                ? declaredEfforts
                : forceReasoningEffortPicker
                  ? DEBUG_REASONING_EFFORTS
                  : [];
              return (
                <ReasoningEffortPicker
                  key={`${activeConversationId}:${effModel?.id}`}
                  value={activeConversation?.reasoningEffort}
                  efforts={efforts}
                  modelName={modelLabel(effModel)}
                  registry={registry}
                  modelId={activeConversation?.modelId}
                  onModelChange={(modelId) => {
                    if (!activeConversationId) return;
                    void setConversationModel(activeConversationId, modelId);
                  }}
                  onChange={(effort) => {
                    if (!activeConversationId) return;
                    return setConversationEffort(activeConversationId, effort);
                  }}
                  disabled={!canInteract || !activeConversationId}
                />
              );
            })()}
          </>}
          actions={(editorVisible) => (editorVisible || isRunning || isCompacting) && (
            <SendControlButton
              isRunning={isRunning}
              isStopping={isStopping}
              isCompacting={isCompacting}
              canQueue={
                editorVisible && hasContent && !attachments.sendBlockedReason && canInteract
              }
              disabled={
                !isRunning &&
                !isCompacting &&
                (!hasContent || !!attachments.sendBlockedReason || !canInteract)
              }
              onSend={onSend}
              onInsert={onInsert}
              conversationId={attachments.conversationId}
              onStop={onStop}
              onCancelCompaction={onCancelCompaction}
            />
          )}
        />
      </div>
      </div>
    </div>
    );
    }}</AgentDraft>
  );
}
