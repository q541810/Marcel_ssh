import { useCallback, useEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import { useAnimatedPresence, type AnimatedPresence } from '@/hooks/useAnimatedPresence';
import { useEscapeLayer } from '@/hooks/useEscapeLayer';
import { useConversationStore } from '@/stores/conversationStore';
import { useConversationHistoryStore as useHistory } from '@/stores/conversationHistoryManager';
import { useSessionStore } from '@/stores/sessionStore';
import { useTaskStore } from '@/stores/taskStore';
import { requestOpenAgentPanel } from '@/lib/agentPanelNav';
import { AgentHistoryDrawer } from '@/components/agent/panel/AgentHistoryDrawer';
import { useHistoryBrowser } from '@/components/agent/useHistoryBrowser';
import { useHistoryContinue } from '@/components/agent/useHistoryContinue';
import { HistoryControls } from '@/components/agent/HistorySearch';
import { HistoryList } from '@/components/agent/HistoryList';
import { HistoryDetail, HistoryError } from '@/components/agent/HistoryDetail';
import DeletedServerGroups from './DeletedServerGroups';

interface Props {
  open: boolean;
  onClose: () => void;
  fromAgent?: boolean;
}

export function ConversationFind({ onClose }: Pick<Props, 'onClose'>) {
  const browser = useHistoryBrowser(true, true);
  useEscapeLayer(true, onClose);
  return (
    <div
      data-chat-find
      className={
        'absolute inset-x-0 top-0 z-20 bg-surface shadow-overlay flex flex-col ' +
        (browser.searching ? 'bottom-0' : '')
      }
    >
      <HistoryControls browser={browser} compact onClose={onClose} />
      {browser.searching && <HistoryDetail browser={browser} currentOnly />}
    </div>
  );
}

export default function ChatHistoryModal(props: Props) {
  const presence = useAnimatedPresence(props.open);
  useEscapeLayer(props.open, props.onClose);
  return presence.mounted
    ? createPortal(<DesktopBrowser {...props} presence={presence} />, document.body)
    : null;
}

function DesktopBrowser({
  fromAgent = false,
  onClose,
  presence,
  open,
}: Props & { presence: AnimatedPresence }) {
  const browser = useHistoryBrowser(fromAgent);
  const dialog = useRef<HTMLDivElement>(null);
  // 切会话时把键盘焦点移进抽屉，避免打开就进入搜索状态。
  useEffect(() => {
    if (!open || !fromAgent || !browser.ready) return;
    const trigger = document.activeElement;
    const panel = dialog.current;
    panel?.focus({ preventScroll: true });
    return () => {
      if (trigger instanceof HTMLElement && panel?.contains(document.activeElement))
        trigger.focus({ preventScroll: true });
    };
  }, [open, fromAgent, browser.ready]);
  const host = browser.origin.host;
  const selected = useHistory((s) => s.selectedConv);
  const byHost = useHistory((s) => s.conversationsByConn);
  const loading = useHistory((s) => s.loadingConvs);
  const tasks = useTaskStore((s) => s.tasks);
  const unread = useTaskStore((s) => s.unreadCompletedConversations);
  const active = useConversationStore((s) => s.activeConversationId);
  const archived = useConversationStore((s) => s.archivedConversations);
  const archiveBusy = useConversationStore((s) => s.archivedLoading);
  const loadArchived = useCallback(async () => {
    if (host) await useConversationStore.getState().loadArchivedConversations(host);
  }, [host]);
  const action = useHistoryContinue((id) => {
    useSessionStore.getState().setActiveSession(id);
    onClose();
    if (!fromAgent) requestOpenAgentPanel(true);
  }, open);
  const wide = !browser.origin.quickSwitch || browser.searching || browser.archived || !!selected;
  const quick = host ? (byHost[host] ?? []) : [];
  const h = useHistory.getState();
  if (!browser.ready) return null;
  return (
    <div
      ref={dialog}
      tabIndex={-1}
      className={`fixed inset-x-0 top-8 bottom-0 z-40 overflow-clip outline-none ${open ? '' : 'pointer-events-none'}`}
      role="dialog"
      aria-modal="true"
      aria-label="聊天历史记录"
    >
      <AgentHistoryDrawer
        presence={presence}
        onClose={onClose}
        sessionConversations={quick}
        activeConversationId={active}
        tasks={tasks}
        unreadCompletedConversations={unread}
        archivedConversations={host ? (archived[host] ?? []) : []}
        archivedLoading={!!host && !!archiveBusy[host]}
        onSelect={async (id) => {
          const conv = quick.find((c) => c.id === id);
          if (conv) await action.resume(conv);
        }}
        onArchive={async (id) => {
          await h.archiveConversation(id);
          await loadArchived();
        }}
        onPin={async (id, pinned) => {
          if (!(await h.setConversationPinned(id, pinned))) throw new Error('置顶操作失败，请重试');
        }}
        onRename={async (id, title) => {
          if (!(await h.confirmRename(id, title))) throw new Error('重命名失败，请重试');
        }}
        onLoadArchived={loadArchived}
        onUnarchive={async (id) => {
          if (host) await h.unarchiveConversation(id, host);
        }}
        onDeletePermanently={h.deleteArchivedConversation}
        onPreview={(conv) => {
          h.setShowArchived(true);
          void h.selectConversation(conv);
        }}
        expanded={wide}
        loading={loading}
        controls={
          <>
            <HistoryControls browser={browser} />
            <HistoryError action={action} />
          </>
        }
      >
        {wide ? (
          <div className="flex flex-1 min-h-0">
            <div className="flex flex-col w-[36%] min-w-0 max-w-[22rem] border-r border-edge-subtle">
              <HistoryList browser={browser} action={action}>
                <DeletedServerGroups />
              </HistoryList>
            </div>
            <div className="min-w-0 flex flex-1 flex-col bg-surface">
              <HistoryDetail
                browser={browser}
                action={action}
                onTransfer={(id) => {
                  h.resetSearch();
                  h.setSelectedConnId(id);
                }}
              />
            </div>
          </div>
        ) : null}
      </AgentHistoryDrawer>
      {action.prompts}
    </div>
  );
}
