import { useEffect, useRef, useState, type ComponentType } from 'react';
import { ArrowRight, ChevronRight, Search, SlidersHorizontal, X } from 'lucide-react';
import {
  useConversationHistoryStore as useHistory,
  formatMatchCountLabel,
} from '@/stores/conversationHistoryManager';
import Select from '@/components/ui/Select';
import { highlightPlainText } from './historyHighlight';
import type { HistoryBrowser } from './useHistoryBrowser';
import { useHistorySearchHeight } from './useHistoryMotion';

type ScopePicker = ComponentType<{
  value: string;
  options: { value: string; label: string }[];
  onChange: (value: string) => void;
  className: string;
  ariaLabel: string;
}>;

export function HistoryControls({
  browser,
  picker: Picker = Select,
  compact,
  onClose,
}: {
  browser: HistoryBrowser;
  picker?: ScopePicker;
  compact?: boolean;
  onClose?: () => void;
}) {
  const { origin, filter, hosts, archived, query } = browser;
  const setFilter = useHistory((s) => s.setFilter);
  const setInput = useHistory((s) => s.setSearchInput);
  const [expanded, setExpanded] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  const listError = useHistory((s) => s.listError);
  const filtered = !!(filter.from || filter.through || archived);
  const inConversation = !!filter.conversationId || compact;
  const switching = !compact && !origin.canChooseHost;
  const [focused, setFocused] = useState(false);
  const height = useHistorySearchHeight(field, switching && focused);
  const prompt = inConversation ? '搜索当前对话' : '搜索标题或聊天内容';
  return (
    <div
      className={
        'shrink-0 border-b border-edge-subtle px-3 space-y-2 ' +
        (switching ? 'py-1 pointer-coarse:py-1.5' : 'py-2')
      }
    >
      <div className={'flex items-center gap-2 ' + (origin.canChooseHost ? 'flex-wrap' : '')}>
        <div className={'relative min-w-0 flex-[2_1_20rem] ' + (switching ? 'self-start' : '')}>
          <Search
            size={15}
            className="absolute z-10 left-2.5 top-1/2 -translate-y-1/2 text-fg-tertiary pointer-events-none"
          />
          {/* 触屏点击区向外补足，搜索栏高度只由输入框和上下留白决定。 */}
          <label className={switching ? 'block cursor-text pointer-coarse:hit-area' : 'block'}>
            <input
              ref={field}
              autoFocus={compact || (origin.canChooseHost && Picker === Select)}
              type="text"
              enterKeyHint="search"
              value={query}
              style={switching ? { height } : undefined}
              onFocus={switching ? () => setFocused(true) : undefined}
              onBlur={switching ? () => setFocused(false) : undefined}
              className={
                'field w-full rounded-lg text-body pl-8 pr-8 text-fg ' +
                (switching
                  ? 'relative block [--history-field-height:1.75rem] pointer-coarse:[--history-field-height:2rem] outline-none! ' +
                    'motion-safe:transition-[border-color,box-shadow]! motion-safe:duration-200! motion-safe:ease-(--spring-smooth)! motion-reduce:transition-none!'
                  : 'py-2')
              }
              aria-label={prompt}
              placeholder={prompt + '…'}
              onChange={(e) => setInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.nativeEvent.isComposing || e.key !== 'Enter') return;
                e.preventDefault();
                const h = useHistory.getState();
                if (inConversation && h.activeMatchIds.length) {
                  const count = h.activeMatchIds.length;
                  void h.setMatchIndex((h.matchIndex + (e.shiftKey ? -1 : 1) + count) % count);
                } else if (query.trim()) void h.performSearch(query);
              }}
            />
          </label>
          {query && (
            <button
              aria-label="清除搜索"
              className="absolute right-1 top-1/2 -translate-y-1/2 p-1 text-fg-secondary"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                setInput('');
                field.current?.focus();
              }}
            >
              <X size={15} />
            </button>
          )}
        </div>
        {onClose && (
          <button
            aria-label="关闭查找"
            className="text-fg-secondary p-1 hover:text-fg"
            onClick={onClose}
          >
            <X size={17} />
          </button>
        )}
        {!compact && (
          <div
            className={
              'flex items-center gap-2 text-meta text-fg-secondary ' +
              (origin.canChooseHost ? 'min-w-0 flex-[1_1_19rem]' : 'shrink-0')
            }
          >
            {origin.canChooseHost && (
              <div className="min-w-0 flex-1">
                <Picker
                  value={filter.connectionId ?? ''}
                  options={[
                    { value: '', label: '全部服务器' },
                    ...[...hosts].map(([value, label]) => ({ value, label })),
                  ]}
                  className={
                    Picker === Select
                      ? 'w-full'
                      : 'w-full rounded-lg bg-fill-soft px-2.5 py-1.5 text-meta text-fg hover:bg-fill'
                  }
                  ariaLabel="服务器范围"
                  onChange={(value) => setFilter({ connectionId: value || undefined })}
                />
              </div>
            )}
            <button
              className={
                'hit-area flex items-center gap-1 rounded-lg px-2 py-1.5 hover:bg-fill ' +
                (expanded || filtered ? 'bg-indigo-500/10 text-indigo-500' : '')
              }
              aria-expanded={expanded}
              onClick={() => setExpanded((v) => !v)}
            >
              <SlidersHorizontal size={14} />
              筛选{filtered && ' ·'}
            </button>
          </div>
        )}
      </div>
      {!compact && (
        <>
          {listError && !browser.searching && (
            <div role="alert" className="text-meta text-red-400">
              部分记录读取失败，{listError}{' '}
              <button className="text-indigo-500" onClick={browser.reload}>
                重试
              </button>
            </div>
          )}
          {expanded && (
            <div className="space-y-2 rounded-lg bg-fill-soft p-2 text-meta text-fg-secondary">
              <div className="flex gap-2 items-center">
                <label className="min-w-0 flex-1">
                  开始日期
                  <input
                    className="mt-1 w-full min-w-0 field rounded-md p-1 text-fg"
                    type="date"
                    value={filter.from ?? ''}
                    onChange={(e) => setFilter({ from: e.target.value })}
                  />
                </label>
                <label className="min-w-0 flex-1">
                  结束日期
                  <input
                    className="mt-1 w-full min-w-0 field rounded-md p-1 text-fg"
                    type="date"
                    value={filter.through ?? ''}
                    onChange={(e) => setFilter({ through: e.target.value })}
                  />
                </label>
              </div>
              <div className="flex items-center justify-between">
                <button
                  role="switch"
                  aria-checked={archived}
                  className="hit-area flex items-center gap-2 py-1"
                  onClick={() => useHistory.getState().setShowArchived(!archived)}
                >
                  <span
                    className={
                      'rounded-full w-7 p-0.5 transition-colors ' +
                      (archived ? 'bg-indigo-500' : 'bg-fill-strong')
                    }
                  >
                    <span
                      className={
                        'block rounded-full w-3 h-3 bg-white transition-transform ' +
                        (archived ? 'translate-x-3' : '')
                      }
                    />
                  </span>
                  显示已归档
                </button>
                <button
                  className="hit-area text-indigo-500"
                  onClick={() => {
                    useHistory.getState().setShowArchived(false);
                    setFilter({ from: undefined, through: undefined });
                  }}
                >
                  重置筛选
                </button>
              </div>
            </div>
          )}
          {!expanded && filtered && (
            <button className="text-caption text-indigo-500" onClick={() => setExpanded(true)}>
              {[
                filter.from || filter.through
                  ? (filter.from || '不限') + ' 至 ' + (filter.through || '今天')
                  : '',
                archived ? '含归档' : '',
              ]
                .filter(Boolean)
                .join(' · ')}
            </button>
          )}
        </>
      )}
    </div>
  );
}

export function HistoryResults({ browser }: { browser: HistoryBrowser }) {
  const { results, more, busy, error } = browser;
  const selected = useHistory((s) => s.selectedConvId);
  const loadMore = useHistory((s) => s.loadMoreResults);
  const sentinel = useRef<HTMLButtonElement>(null);
  const { query, names, filter, origin } = browser;
  useEffect(() => {
    const el = sentinel.current;
    if (!el || !more || error || busy || typeof IntersectionObserver === 'undefined') return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries[0].isIntersecting) void loadMore();
      },
      { root: el.closest('.overflow-y-auto'), rootMargin: '120px' },
    );
    observer.observe(el);
    return () => observer.disconnect();
  }, [more, error, busy, loadMore]);
  return (
    <div className="p-2 text-body text-fg-secondary space-y-1">
      {results.map((r) => (
        <button
          key={r.conversationId}
          onClick={() => void useHistory.getState().openSearchResult(r)}
          className={
            'w-full text-left p-3 space-y-1 rounded-xl transition-colors ' +
            (selected === r.conversationId
              ? 'bg-state-selected'
              : 'hover:bg-fill-soft active:bg-fill')
          }
        >
          <div className="flex gap-2 items-center">
            <span className="truncate text-fg font-medium flex-1">
              {highlightPlainText(r.title, query)}
            </span>
            <span className="text-caption text-fg-tertiary">
              {new Date(r.matchedAt ?? r.updatedAt).toLocaleDateString()}
            </span>
          </div>
          {(!origin.host || r.archivedAt) && (
            <div className="truncate text-caption text-fg-tertiary">
              {!origin.host && (names.get(r.connectionId) ?? '其他服务器')}
              {r.archivedAt && (origin.host ? '已归档' : ' · 已归档')}
            </div>
          )}
          {r.matchedSnippet && (
            <div className="line-clamp-3 break-words text-meta">
              {highlightPlainText(r.matchedSnippet, query)}
            </div>
          )}
          <div className="flex items-center text-caption text-indigo-500 gap-1">
            {r.titleMatched && '标题匹配'}
            {r.titleMatched && r.matchCount > 0 && ' · '}
            {r.matchCount > 0 && formatMatchCountLabel(r.matchCount)}
            <ChevronRight size={13} className="ml-auto" />
          </div>
        </button>
      ))}
      <div role="status" className="py-4 text-center text-meta text-fg-tertiary">
        {error ? (
          <div>
            {error}{' '}
            <button
              className="text-indigo-500"
              onClick={() =>
                void (results.length ? loadMore() : useHistory.getState().performSearch(query))
              }
            >
              重试
            </button>
          </div>
        ) : busy ? (
          '搜索中…'
        ) : more ? (
          <button ref={sentinel} className="text-indigo-500" onClick={() => void loadMore()}>
            加载更多
          </button>
        ) : (
          !results.length && (
            <>
              没有找到匹配的聊天记录
              {origin.canChooseHost && filter.connectionId && (
                <button
                  className="flex mx-auto items-center gap-1 mt-2 py-2 text-indigo-500"
                  onClick={() => useHistory.getState().setFilter({ connectionId: undefined })}
                >
                  在全部服务器中搜索
                  <ArrowRight size={14} />
                </button>
              )}
            </>
          )
        )}
      </div>
    </div>
  );
}
