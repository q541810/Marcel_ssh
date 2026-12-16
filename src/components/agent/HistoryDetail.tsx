import { ChevronUp, ChevronDown, MessagesSquare, X } from 'lucide-react';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { useConversationHistoryStore as useHistory } from '@/stores/conversationHistoryManager';
import { useSessionStore } from '@/stores/sessionStore';
import { MOBILE_MAX_RETAINED_VIEWS } from '@/lib/retainedViews';
import { historySession, type HistoryContinue } from './useHistoryContinue';
import type { HistoryBrowser } from './useHistoryBrowser';
import AgentMessageList from './AgentMessageList';

export function HistoryError({ action }: { action: HistoryContinue }) {
  return (
    action.error && (
      <div
        className="flex items-center justify-between text-meta text-red-400 px-3 py-2 bg-red-500/10"
        role="alert"
      >
        {action.error}
        <button aria-label="关闭提示" onClick={action.clearError}>
          <X size={15} />
        </button>
      </div>
    )
  );
}

export function HistoryDetail({
  browser,
  action,
  mobile,
  onTransfer,
  currentOnly,
}: {
  browser: HistoryBrowser;
  action?: HistoryContinue;
  mobile?: boolean;
  onTransfer?: (host: string) => void;
  currentOnly?: boolean;
}) {
  const selected = useHistory((s) => s.selectedConv);
  const messages = useHistory((s) => s.messages);
  const matches = useHistory((s) => s.activeMatchIds);
  const index = useHistory((s) => s.matchIndex);
  const focus = useHistory((s) => s.highlightMessageId);
  const busy = useHistory((s) => s.loadingMsgs);
  const searchBusy = useHistory((s) => s.loadingSearch);
  const searchError = useHistory((s) => s.searchError);
  const messageError = useHistory((s) => s.messageError);
  const go = useHistory((s) => s.goMatch);
  const online = useSessionStore(
    () => selected && historySession(selected)?.status === 'connected',
  );
  const orphan = useHistory((s) =>
    s.orphanGroups.some((g) => g.connectionId === selected?.connectionId),
  );
  const { query, names } = browser;
  if (!selected)
    return (
      <div
        role="status"
        className="flex flex-col items-center justify-center gap-2 flex-1 text-fg-tertiary text-body px-3"
      >
        <MessagesSquare size={24} strokeWidth={1.5} />
        {currentOnly ? (
          searchError ? (
            <>
              {searchError}
              <button
                className="text-indigo-500"
                onClick={() => void useHistory.getState().performSearch(query)}
              >
                重试
              </button>
            </>
          ) : searchBusy ? (
            '搜索中…'
          ) : query.trim() ? (
            '当前对话没有匹配的消息'
          ) : (
            '输入关键词查找当前对话'
          )
        ) : browser.searching ? (
          '选择结果查看上下文'
        ) : (
          '选择一条对话查看消息'
        )}
      </div>
    );
  const resume =
    action &&
    (orphan && !browser.origin.canChooseHost ? (
      <span className="text-meta text-fg-secondary">请到设置的「聊天历史记录」中转移会话</span>
    ) : orphan ? (
      <button
        className="text-meta text-indigo-500 shrink-0 py-2"
        onClick={() => onTransfer?.(selected.connectionId)}
      >
        转移到其他服务器
      </button>
    ) : (
      <button
        className="shrink-0 rounded-lg bg-indigo-600 px-3 py-1.5 text-meta font-medium text-white pressable hover:bg-indigo-500 disabled:opacity-50"
        disabled={action.busy}
        onClick={() => void action.resume(selected)}
      >
        {action.busy
          ? '正在打开…'
          : selected.archivedAt
            ? online
              ? '恢复并继续'
              : '连接、恢复并继续'
            : online
              ? '继续对话'
              : '连接并继续'}
      </button>
    ));
  return (
    <>
      {!currentOnly && (
        <div className="flex items-center gap-2 border-b border-edge-subtle px-4 py-2">
          <div className="min-w-0 flex-1">
            {!mobile && (
              <h3 className="font-medium text-body truncate text-fg">{selected.title}</h3>
            )}
            <div className="truncate text-caption text-fg-tertiary">
              {!browser.origin.host && (names.get(selected.connectionId) ?? '其他服务器') + ' · '}
              {new Date(selected.updatedAt).toLocaleString()}
              {selected.archivedAt && ' · 已归档'}
            </div>
          </div>
          {!mobile && resume}
        </div>
      )}
      {matches.length > 0 && (
        <div className="flex shrink-0 items-center gap-3 px-4 py-1.5 border-b border-edge-subtle text-meta text-fg-secondary">
          <span aria-live="polite" className="tabular-nums flex-1">
            匹配 {index + 1} / {matches.length}
          </span>
          <button
            title="上一条"
            aria-label="上一条匹配"
            className="hit-area p-1 rounded-lg hover:bg-fill disabled:opacity-30"
            disabled={index <= 0}
            onClick={() => void go(-1)}
          >
            <ChevronUp size={17} />
          </button>
          <button
            title="下一条"
            aria-label="下一条匹配"
            className="hit-area p-1 rounded-lg hover:bg-fill disabled:opacity-30"
            disabled={index >= matches.length - 1}
            onClick={() => void go(1)}
          >
            <ChevronDown size={17} />
          </button>
        </div>
      )}
      <div className="relative min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 py-2 text-body text-fg-secondary">
        {busy ? (
          '加载消息…'
        ) : messageError ? (
          <div role="alert">
            {messageError}{' '}
            <button
              className="text-indigo-500"
              onClick={() => {
                const h = useHistory.getState();
                if (matches.length) void h.setMatchIndex(index);
                else void h.selectConversation(selected);
              }}
            >
              重试
            </button>
          </div>
        ) : messages.length === 0 ? (
          '该会话暂无消息'
        ) : (
          <AgentMessageList
            conversationId={selected.id}
            messages={messages}
            rollbackDisabled
            foldTurns={false}
            alwaysShowActions={mobile}
            onCopy={(m) => void writeText(m.content).catch(() => action?.copyFailed())}
            onCopyText={writeText}
            highlightMessageId={focus}
            matchedMessageIds={matches}
            searchKeyword={query.trim()}
            maxRetainedViews={mobile ? MOBILE_MAX_RETAINED_VIEWS : undefined}
          />
        )}
      </div>
      {mobile && resume && (
        <div className="flex justify-end px-4 py-2 border-t border-edge-subtle">{resume}</div>
      )}
    </>
  );
}
