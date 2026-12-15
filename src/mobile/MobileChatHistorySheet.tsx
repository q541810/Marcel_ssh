import { useContext, useRef, useState } from 'react';
import { ArrowLeft, Archive, Pin, Pencil } from 'lucide-react';
import type { AgentConversation } from '@/lib/types';
import { getErrorMessage } from '@/lib/errors';
import { useConversationStore } from '@/stores/conversationStore';
import { useConversationHistoryStore as useHistory } from '@/stores/conversationHistoryManager';
import { useHistoryBrowser } from '@/components/agent/useHistoryBrowser';
import { useHistoryContinue } from '@/components/agent/useHistoryContinue';
import { HistoryList } from '@/components/agent/HistoryList';
import { HistoryDetail, HistoryError } from '@/components/agent/HistoryDetail';
import { HistoryControls } from '@/components/agent/HistorySearch';
import { activateMobileSession } from './mobileSessions';
import MobileFullscreenPage from './ui/MobileFullscreenPage';
import MobileStackPage from './ui/MobileStackPage';
import { MobileSurfaceVisible } from './ui/MobileSurfaceVisible';
import MobileSelect from './ui/MobileSelect';
import MobileSheet from './ui/MobileSheet';
import MobileDeletedServerGroups from './MobileDeletedServerGroups';

interface Props {
  open: boolean;
  onClose: () => void;
  fromAgent?: boolean;
}

export default function MobileChatHistorySheet(props: Props) {
  return (
    <MobileFullscreenPage region="mobile-chat-history" open={props.open} onBack={props.onClose}>
      <Browser {...props} />
    </MobileFullscreenPage>
  );
}

function Header({ title, back }: { title: string; back: () => void }) {
  return (
    <div className="flex gap-2 items-center px-3 py-2 shrink-0 text-fg">
      <button
        className="hit-area h-8 w-8 flex items-center justify-center rounded-lg active:bg-fill"
        aria-label="返回"
        onClick={back}
      >
        <ArrowLeft size={19} />
      </button>
      <h2 className="truncate text-read font-semibold">{title}</h2>
    </div>
  );
}

function Browser({ open, onClose, fromAgent = false }: Props) {
  const browser = useHistoryBrowser(fromAgent);
  const visible = useContext(MobileSurfaceVisible);
  const underlay = useRef<HTMLDivElement>(null);
  const selected = useHistory((s) => s.selectedConv);
  const [orphan, setOrphan] = useState<string | null>(null);
  const [menu, setMenu] = useState<AgentConversation | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<AgentConversation | null>(null);
  const [archiveError, setArchiveError] = useState<string | null>(null);
  const renameTarget = useHistory((s) => s.renameTarget);
  const renameInput = useHistory((s) => s.renameInput);
  const { cancelRename, setRenameInput } = useHistory.getState();
  const action = useHistoryContinue((id) => {
    onClose();
    activateMobileSession(id, 'agent');
  }, open);
  const [outer, setOuter] = useState<{ browser: typeof browser; restore: () => void } | null>(null);
  const [closing, setClosing] = useState(false);
  const currentOnly = !!outer;
  const detail = currentOnly || !!selected;
  const back = () => {
    action.clearError();
    setClosing(true);
  };
  const finishBack = () => {
    if (outer) {
      outer.restore();
      setOuter(null);
    } else useHistory.getState().clearSelectedConversation();
    setClosing(false);
  };
  async function manage(task: () => Promise<unknown>) {
    setArchiveError(null);
    try {
      if ((await task()) === false) setArchiveError('操作失败，请重试');
    } catch (err) {
      setArchiveError(getErrorMessage(err));
    }
  }
  const handleConfirmRename = () => {
    if (renameInput.trim() === renameTarget?.title) {
      cancelRename();
      return;
    }
    return manage(() => useHistory.getState().confirmRename());
  };
  const handleDeleteArchived = () =>
    manage(async () => {
      if (!deleteTarget) return;
      await useHistory.getState().deleteArchivedConversation(deleteTarget.id);
      setDeleteTarget(null);
    });
  const menuItem =
    'flex w-full items-center gap-3 px-3 py-3 rounded-lg text-left text-body text-fg active:bg-fill';
  return (
    <>
      <div
        className="relative flex-1 min-h-0"
        style={{ marginTop: 'env(safe-area-inset-top, 0px)' }}
      >
        <div className="absolute inset-0 flex flex-col bg-surface-sunken" ref={underlay}>
          <Header title="聊天历史记录" back={onClose} />
          <HistoryControls
            browser={outer?.browser ?? browser}
            picker={MobileSelect}
            onCurrent={() => {
              if (browser.origin.conversation)
                setOuter({
                  browser,
                  restore: useHistory.getState().enterCurrentSearch(browser.origin.conversation),
                });
            }}
          />
          {!detail && <HistoryError action={action} />}
          {archiveError && !deleteTarget && (
            <div role="alert" className="px-3 py-2 text-meta text-red-400">
              {archiveError}
            </div>
          )}
          <HistoryList
            browser={outer?.browser ?? browser}
            action={action}
            onMenu={setMenu}
            onDelete={(c) => {
              setArchiveError(null);
              setDeleteTarget(c);
            }}
          >
            <MobileDeletedServerGroups expandedId={orphan} onExpandedChange={setOrphan} />
          </HistoryList>
        </div>
        <MobileStackPage
          open={detail && !closing}
          onExited={finishBack}
          onBack={back}
          backEnabled={visible && open}
          underlay={() => underlay.current}
          className="bg-surface"
        >
          <Header
            title={currentOnly ? '搜索当前对话' : (selected?.title ?? '对话详情')}
            back={back}
          />
          {currentOnly && <HistoryControls browser={browser} compact />}
          <HistoryError action={action} />
          <HistoryDetail
            mobile
            browser={browser}
            currentOnly={currentOnly}
            action={currentOnly ? undefined : action}
            onTransfer={(id) => {
              const h = useHistory.getState();
              h.resetSearch();
              h.setSelectedConnId(id);
              setOrphan(id);
            }}
          />
        </MobileStackPage>
      </div>
      {action.prompts}
      <MobileSheet open={!!menu} title={menu?.title} onClose={() => setMenu(null)}>
        {menu && (
          <div className="px-3 pb-3">
            <button
              className={menuItem}
              onClick={() => {
                setMenu(null);
                void manage(() =>
                  useHistory.getState().setConversationPinned(menu.id, !menu.pinned),
                );
              }}
            >
              <Pin size={16} />
              {menu.pinned ? '取消置顶' : '置顶会话'}
            </button>
            <button
              className={menuItem}
              onClick={() => {
                setMenu(null);
                useHistory.getState().startRename(menu);
              }}
            >
              <Pencil size={16} />
              重命名会话
            </button>
            <button
              className={menuItem}
              onClick={() => {
                setMenu(null);
                void manage(async () => {
                  await useHistory.getState().archiveConversation(menu.id);
                  if (browser.archived)
                    await useConversationStore
                      .getState()
                      .loadArchivedConversations(menu.connectionId);
                });
              }}
            >
              <Archive size={16} />
              归档会话
            </button>
          </div>
        )}
      </MobileSheet>
      <MobileSheet open={renameTarget != null} onClose={cancelRename} title="重命名会话">
        <div className="flex flex-col gap-3 px-4 pb-4">
          <input
            type="text"
            value={renameInput}
            onChange={(e) => setRenameInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                void handleConfirmRename();
              }
            }}
            placeholder="请输入会话名称"
            className="w-full rounded-xl field px-3.5 py-2.5 text-body text-fg"
            autoFocus
          />
          <div className="flex gap-2">
            <button
              type="button"
              onClick={cancelRename}
              className="flex-1 rounded-xl bg-fill px-4 py-2.5 text-body font-medium text-fg-secondary active:bg-state-mid"
            >
              取消
            </button>
            <button
              type="button"
              onClick={() => void handleConfirmRename()}
              disabled={!renameInput.trim()}
              className="flex-1 rounded-xl bg-indigo-600 px-4 py-2.5 text-body font-medium text-white disabled:opacity-50 active:bg-indigo-500"
            >
              保存
            </button>
          </div>
        </div>
      </MobileSheet>

      <MobileSheet
        open={deleteTarget != null}
        onClose={() => setDeleteTarget(null)}
        title="永久删除会话"
      >
        <div className="flex flex-col gap-3 px-4 pb-4">
          <p className="text-body leading-relaxed text-fg-secondary">
            永久删除「{deleteTarget?.title ?? '该会话'}」？消息会一起删除，此操作不可撤销。
            若只是想让它从列表里消失，请改用归档。
          </p>
          {archiveError && (
            <div
              role="alert"
              className="rounded-lg border border-red-900/50 bg-red-950/40 px-3 py-2 text-meta text-red-300"
            >
              {archiveError}
            </div>
          )}
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => void handleDeleteArchived()}
              className="flex-1 rounded-xl bg-red-600 px-4 py-2.5 text-body font-medium text-white active:bg-red-500"
            >
              永久删除
            </button>
            <button
              type="button"
              onClick={() => setDeleteTarget(null)}
              className="flex-1 rounded-xl bg-fill px-4 py-2.5 text-body font-medium text-fg-secondary active:bg-state-mid"
            >
              取消
            </button>
          </div>
        </div>
      </MobileSheet>
    </>
  );
}
