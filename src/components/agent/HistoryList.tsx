import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  Archive,
  ArchiveRestore,
  ChevronDown,
  ChevronRight,
  Ellipsis,
  Pencil,
  Pin,
  Trash2,
} from 'lucide-react';
import { groupConversationsWithPinned } from '@/lib/dateGrouping';
import { useConversationHistoryStore as useHistory } from '@/stores/conversationHistoryManager';
import { useConversationStore } from '@/stores/conversationStore';
import { useTaskStore } from '@/stores/taskStore';
import { buildConversationAgentStatusMap } from '@/stores/agentStatusSelectors';
import { getErrorMessage } from '@/lib/errors';
import type { AgentConversation } from '@/lib/types';
import { AgentStatusIndicator } from './AgentStatusIndicator';
import { ForkMark } from './ForkMark';
import type { HistoryBrowser } from './useHistoryBrowser';
import type { HistoryContinue } from './useHistoryContinue';
import { HistoryResults } from './HistorySearch';

const iconStyle = 'shrink-0 rounded-lg p-1.5 text-fg-tertiary hover:bg-fill hover:text-fg';
export function HistoryList({
  browser,
  action,
  onMenu,
  onDelete,
  children,
}: {
  browser: HistoryBrowser;
  action: HistoryContinue;
  onMenu?: (conv: AgentConversation) => void;
  onDelete?: (conv: AgentConversation) => void;
  children?: ReactNode;
}) {
  const { filter, origin, hosts, archived, searching, query } = browser;
  const list = useHistory((s) => s.conversationsByConn);
  const loading = useHistory((s) => s.loadingConvs);
  const selected = useHistory((s) => s.selectedConvId);
  const expanded = useHistory((s) => s.selectedConnId);
  const current = useConversationStore((s) => s.activeConversationId);
  const archivedList = useConversationStore((s) => s.archivedConversations);
  const archiveBusy = useConversationStore((s) => s.archivedLoading);
  const tasks = useTaskStore((s) => s.tasks);
  const unread = useTaskStore((s) => s.unreadCompletedConversations);
  const statuses = useMemo(() => buildConversationAgentStatusMap(tasks, unread), [tasks, unread]);
  const [error, setError] = useState('');
  const [editing, setEditing] = useState<AgentConversation | null>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const hold = useRef<ReturnType<typeof setTimeout>>();
  const held = useRef(false);
  const stop = () => clearTimeout(hold.current);
  useEffect(() => stop, []);
  useEffect(() => {
    if (!scroller.current) return;
    scroller.current.scrollTop = 0;
    if (!searching && !filter.connectionId)
      scroller.current
        .querySelector('[data-expanded-orphan]')
        ?.scrollIntoView?.({ block: 'start' });
  }, [query, filter, archived, searching]);
  async function run(operation: () => Promise<unknown>) {
    setError('');
    try {
      if ((await operation()) === false) setError('操作失败，请重试');
    } catch (err) {
      setError(getErrorMessage(err));
    }
  }
  const merged = !origin.canChooseHost && !origin.host;
  const row = (conv: AgentConversation) => {
    const h = useHistory.getState();
    const id = conv.id;
    const isArchived = !!conv.archivedAt;
    const quick =
      origin.quickSwitch && !isArchived && !archived && origin.host === conv.connectionId;
    const label = conv.title;
    if (editing?.id === id)
      return (
        <form
          key={id}
          className="flex gap-2 items-center p-2"
          onSubmit={(event) => {
            event.preventDefault();
            const value = new FormData(event.currentTarget).get('title')?.toString().trim();
            if (value && value !== label) void run(() => h.confirmRename(id, value));
            setEditing(null);
          }}
        >
          <input
            name="title"
            className="field p-1 rounded-md flex-1 min-w-0 text-fg"
            aria-label="会话名称"
            autoFocus
            defaultValue={label}
            onFocus={(e) => e.target.select()}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.stopPropagation();
                setEditing(null);
              }
            }}
          />
          <button className="text-meta text-indigo-500">保存</button>
          <button className="text-meta" type="button" onClick={() => setEditing(null)}>
            取消
          </button>
        </form>
      );
    return (
      <div
        key={id}
        className={
          'group flex items-center rounded-xl pr-1 transition-colors ' +
          ((selected ?? current) === id ? 'bg-state-selected' : 'hover:bg-fill-soft active:bg-fill')
        }
      >
        <button
          type="button"
          className="min-w-0 flex-1 px-3 py-2 text-left select-none"
          disabled={action.busy}
          onPointerDown={(event) => {
            held.current = false;
            stop();
            if (!isArchived && onMenu && event.isPrimary)
              hold.current = setTimeout(() => {
                held.current = true;
                onMenu(conv);
              }, 480);
          }}
          onPointerCancel={stop}
          onPointerLeave={stop}
          onPointerUp={stop}
          onContextMenu={(event) => {
            if (isArchived || !onMenu) return;
            event.preventDefault();
            stop();
            held.current = true;
            onMenu(conv);
          }}
          onClick={() => {
            if (held.current) {
              held.current = false;
              return;
            }
            action.clearError();
            if (quick) void action.resume(conv);
            else void h.selectConversation(conv);
          }}
        >
          <div className="flex gap-1 items-center text-body text-fg">
            {conv.forkedFromId && <ForkMark />}
            <span className="truncate font-medium flex-1">{label}</span>
            <AgentStatusIndicator status={statuses.get(id) ?? 'idle'} size="xs" />
          </div>
          {conv.preview && (
            <div className="text-meta text-fg-secondary truncate">{conv.preview}</div>
          )}
          <div className="truncate text-caption text-fg-tertiary mt-0.5">
            {merged && hosts.get(conv.connectionId) + ' · '}
            {isArchived && '归档于 '}
            {new Date(conv.archivedAt ?? conv.updatedAt).toLocaleString()}
          </div>
        </button>
        {isArchived ? (
          <>
            <button
              className={iconStyle}
              aria-label={'恢复 ' + label}
              title="恢复到会话列表"
              onClick={() => void run(() => h.unarchiveConversation(id, conv.connectionId))}
            >
              <ArchiveRestore size={16} />
            </button>
            <button
              className={iconStyle}
              aria-label={'永久删除 ' + label}
              title="永久删除"
              onClick={() => {
                if (onDelete) onDelete(conv);
                else if (window.confirm('永久删除「' + label + '」？此操作不可撤销。'))
                  void run(() => h.deleteArchivedConversation(id));
              }}
            >
              <Trash2 size={16} />
            </button>
          </>
        ) : onMenu ? (
          <button
            className={iconStyle + ' hit-area'}
            aria-label={'管理 ' + label}
            onClick={() => onMenu(conv)}
          >
            <Ellipsis size={17} />
          </button>
        ) : (
          <div className="flex opacity-0 group-hover:opacity-100 focus-within:opacity-100">
            <button
              className={iconStyle}
              title={conv.pinned ? '取消置顶' : '置顶会话'}
              onClick={() => void run(() => h.setConversationPinned(id, !conv.pinned))}
            >
              <Pin size={14} />
            </button>
            <button className={iconStyle} title="重命名会话" onClick={() => setEditing(conv)}>
              <Pencil size={14} />
            </button>
            <button
              className={iconStyle}
              title="归档会话（可恢复）"
              onClick={() =>
                void run(async () => {
                  await h.archiveConversation(id);
                  if (archived)
                    await useConversationStore
                      .getState()
                      .loadArchivedConversations(conv.connectionId);
                })
              }
            >
              <Archive size={14} />
            </button>
          </div>
        )}
      </div>
    );
  };
  const conversations = (ids: string[]) => {
    const convs = ids.flatMap((id) => list[id] ?? []);
    const old = archived ? ids.flatMap((id) => archivedList[id] ?? []) : [];
    if (merged)
      old.sort(
        (a, b) => Date.parse(b.archivedAt ?? b.updatedAt) - Date.parse(a.archivedAt ?? a.updatedAt),
      );
    return (
      <>
        {!loading && !convs.length && !archived && (
          <div className="p-4 text-center text-fg-tertiary">暂无历史会话</div>
        )}
        {groupConversationsWithPinned(convs).map((group) => (
          <div key={group.key}>
            <div className="px-3 pt-3 pb-1 text-caption text-fg-tertiary font-medium">
              {group.label}
            </div>
            {group.items.map(row)}
          </div>
        ))}
        {archived && (
          <div>
            <div className="px-3 py-2 text-caption text-fg-tertiary">已归档</div>
            {old.length ? (
              old.map(row)
            ) : (
              <div className="px-3 pb-2 text-meta text-fg-tertiary">
                {ids.some((id) => archiveBusy[id]) ? '加载中…' : '暂无归档会话'}
              </div>
            )}
          </div>
        )}
      </>
    );
  };
  const renderList = () => {
    if (filter.connectionId) return conversations([filter.connectionId]);
    // 没有活动标签时，Agent 仍可直接选会话，只有设置页按机器折叠。
    if (merged) return conversations([...hosts.keys()]);
    return [...hosts].map(([id, name]) => {
      const open = expanded === id;
      const count = (list[id]?.length ?? 0) + (archived ? (archivedList[id]?.length ?? 0) : 0);
      return (
        <div key={id}>
          <button
            className="flex items-center w-full text-left rounded-lg hover:bg-fill gap-1 px-2 py-2.5"
            onClick={() => useHistory.getState().setSelectedConnId(open ? null : id)}
          >
            {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
            <span className="truncate flex-1">{name}</span>
            <span className="text-meta text-fg-tertiary">{count}</span>
          </button>
          {open && <div className="pl-2">{conversations([id])}</div>}
        </div>
      );
    });
  };
  return (
    <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain" ref={scroller}>
      {searching ? (
        <HistoryResults browser={browser} />
      ) : (
        <div className="p-2 text-body text-fg-secondary">
          {error && (
            <div role="alert" className="p-2 text-red-400">
              {error}
            </div>
          )}
          {loading && <div className="text-meta p-2 text-fg-tertiary">加载中…</div>}
          {!loading && !hosts.size && (
            <div className="p-4 text-center text-fg-tertiary">暂无连接记录</div>
          )}
          {hosts.size > 0 && renderList()}
          {origin.canChooseHost && !filter.connectionId && children}
        </div>
      )}
    </div>
  );
}
