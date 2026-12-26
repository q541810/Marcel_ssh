import { Fragment, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { TreeCache, FlatRow, TreeNavKey } from '@/lib/fileTreeModel';
import {
  buildVisibleRows,
  canExpandPath,
  FILE_TREE_ANIM_MS,
  navigateTreeKey,
  normalizeRemotePath,
} from '@/lib/fileTreeModel';
import { TREE_PATH_ATTR } from './fileTreeDrop';
import { useFileRowWindow, WINDOW_THRESHOLD } from './useFileRowWindow';

interface FileTreeSidebarProps {
  visible?: boolean;
  cache: TreeCache;
  expanded: Set<string>;
  selectedPath: string;
  /** 远端主目录；给出且不是 `/` 时在树顶放一条「主目录」快捷项。 */
  homePath?: string | null;
  /** 右键菜单正指向的节点（菜单开着时给一个轻量高亮）。 */
  contextPath?: string | null;
  /** 本机文件拖拽时正悬停的节点（松手即上传到它）。 */
  dropHoverPath?: string | null;
  onToggleExpand: (path: string) => void;
  onNavigate: (path: string) => void;
  onRetry: (path: string) => void;
  /** 右键 / 菜单键：x、y 为菜单锚点（视口坐标）。 */
  onContextMenu?: (path: string, x: number, y: number) => void;
  /** F2。 */
  onRename?: (path: string) => void;
  /** Delete。 */
  onDelete?: (path: string) => void;
}

const INDENT_PX = 14;
const NAV_KEYS = new Set<string>(['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight', 'Home', 'End']);

export default function FileTreeSidebar({
  visible = true,
  cache,
  expanded,
  selectedPath,
  homePath,
  contextPath,
  dropHoverPath,
  onToggleExpand,
  onNavigate,
  onRetry,
  onContextMenu,
  onRename,
  onDelete,
}: FileTreeSidebarProps) {
  const selected = normalizeRemotePath(selectedPath);
  const list = useRef<HTMLDivElement>(null);
  // 收起动画结束后大树只留等高占位。小树仍由浏览器按原节点锚定滚动位置，
  // 否则隐藏时插入子目录会让用户重新展开后看到别的行。
  const [hiddenHeight, setHiddenHeight] = useState<number | null>(visible ? null : 0);
  const hidden = !visible && hiddenHeight !== null;
  useEffect(() => {
    if (visible) {
      setHiddenHeight(null);
      return;
    }
    if (hidden) return;
    const timer = setTimeout(() => setHiddenHeight(list.current?.offsetHeight ?? 0), FILE_TREE_ANIM_MS);
    return () => clearTimeout(timer);
  }, [visible, hidden]);
  const rows = useMemo(
    () => buildVisibleRows(cache, expanded, homePath, hidden ? WINDOW_THRESHOLD : undefined),
    [hidden, cache, expanded, homePath],
  );
  const { virtual, start, end, height, revealIndex } = useFileRowWindow(list, rows.length, visible, 'tree');
  // 漫游 tabindex：整棵树只有一个 tab 停靠点。键盘移动后记在这里；
  // 没动过就停在当前目录那一行。
  const [focusKey, setFocusKey] = useState<string | null>(null);

  const isExpandable = (row: FlatRow) => row.isRoot || canExpandPath(row.path);
  const rowHasChildren = (row: FlatRow) => {
    const entry = cache[row.path];
    return entry?.status === 'loaded' ? entry.dirs.length > 0 : true;
  };

  const selectedIndex = useMemo(() => rows.findIndex((r) => !r.shortcut && r.path === selected), [rows, selected]);
  const tabStop = useMemo(() => {
    const index = focusKey ? rows.findIndex((r) => r.key === focusKey) : -1;
    return index >= 0 ? index : Math.max(selectedIndex, 0);
  }, [focusKey, rows, selectedIndex]);

  // 滚轮移出焦点行时不能卸载它，否则键盘事件会丢给页面。最多多挂一行。
  const indices: number[] = [];
  if (rows.length) {
    if (tabStop < start) indices.push(tabStop);
    for (let i = start; i < end; i++) indices.push(i);
    if (tabStop >= end) indices.push(tabStop);
  }
  const gap = (count: number) => count > 0 ? <div aria-hidden style={{ height: count * height }} /> : null;
  const pendingFocus = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (!pendingFocus.current) return;
    list.current?.querySelector<HTMLElement>('[data-row-key][tabindex="0"]')?.focus();
    pendingFocus.current = null;
  });

  // 主目录、已展开的兄弟目录都可能迟到。虚拟树没有浏览器滚动锚定，
  // 记住可见行的 key 和位置即可，不保留旧的整棵树。
  const scrolledFor = useRef<string | null>(null);
  const anchor = useRef<{ key: string; index: number } | null>(null);
  const browsing = useRef<string | null>(null);
  const inset = useRef(0);
  const rememberViewport = useCallback(() => {
    const el = list.current?.parentElement;
    if (!visible || !el) return;
    const top = el.scrollTop - inset.current;
    const selectedVisible = selectedIndex >= 0 && selectedIndex * height >= top
      && (selectedIndex + 1) * height <= top + el.clientHeight;
    // 刚主动展开别的目录，或已经滚离当前目录，优先保留正在浏览的第一行。
    const index = !browsing.current && selectedVisible ? selectedIndex : Math.max(0, Math.ceil(top / height));
    anchor.current = rows[index] ? { key: rows[index].key, index } : null;
  }, [visible, height, rows, selectedIndex]);
  const browseBranch = (path: string, action: (path: string) => void) => {
    browsing.current = path;
    rememberViewport();
    action(path);
  };
  useLayoutEffect(() => {
    const el = list.current?.parentElement;
    if (!visible || !el || !list.current) return;
    inset.current = parseFloat(getComputedStyle(list.current).paddingTop) || 0;
    const previous = anchor.current;
    if (selectedIndex >= 0 && scrolledFor.current !== selected) {
      browsing.current = null;
      if (virtual) revealIndex(selectedIndex);
      else list.current.querySelector<HTMLElement>('[aria-selected="true"]')?.scrollIntoView?.({ block: 'nearest' });
    } else if (virtual && previous && rows[previous.index]?.key !== previous.key) {
      const index = rows.findIndex((r) => r.key === previous.key);
      if (index >= 0) {
        // 已滚动时保留行内偏移。原本就在顶部则只需确保选中行没有被挤出去。
        if (el.scrollTop > 0) el.scrollTop = Math.ceil(el.scrollTop + (index - previous.index) * height);
        revealIndex(index);
      }
    }
    scrolledFor.current = selectedIndex >= 0 ? selected : null;
    if (browsing.current && cache[browsing.current]?.status !== 'loading') browsing.current = null;
    rememberViewport();
  }, [selected, selectedIndex, rows, virtual, visible, height, revealIndex, cache, rememberViewport]);

  const handleKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const rowEl = (e.target as HTMLElement).closest<HTMLElement>('[data-row-key]');
    if (!rowEl) return;
    const index = rows.findIndex((r) => r.key === rowEl.dataset.rowKey);
    if (index < 0) return;
    const row = rows[index];

    if (NAV_KEYS.has(e.key)) {
      e.preventDefault();
      const result = navigateTreeKey(
        rows,
        index,
        e.key as TreeNavKey,
        expanded,
        isExpandable,
        rowHasChildren,
      );
      if (result.toggle) browseBranch(result.toggle, onToggleExpand);
      if (result.index !== index) {
        pendingFocus.current = rows[result.index].key;
        setFocusKey(pendingFocus.current);
        revealIndex(result.index);
      }
      return;
    }
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      onNavigate(row.path);
      return;
    }
    if (e.key === 'F2' && !row.isRoot && !row.shortcut) {
      e.preventDefault();
      onRename?.(row.path);
      return;
    }
    if (e.key === 'Delete' && !row.isRoot && !row.shortcut) {
      e.preventDefault();
      onDelete?.(row.path);
      return;
    }
    if (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey)) {
      e.preventDefault();
      const rect = rowEl.getBoundingClientRect();
      onContextMenu?.(row.path, rect.left + 24, rect.bottom);
    }
  };

  return (
    <div
      role="tree"
      aria-label="目录树"
      className="h-full overflow-y-auto overflow-x-hidden bg-surface/40 select-none"
      data-file-tree="true"
      onScroll={rememberViewport}
      onKeyDown={handleKeyDown}
      onDragOver={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
      onDrop={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
    >
      <div
        ref={list}
        className="py-0.5 min-w-0"
        style={{
          overflowAnchor: virtual || !rows.length ? 'none' : undefined,
          height: rows.length ? undefined : hiddenHeight ?? 0,
        }}
      >
        {indices.map((index, i) => {
          const row = rows[index];
          const isExpanded = expanded.has(row.path);
          const entry = cache[row.path];
          const isSelected = !row.shortcut && selected === row.path;
          const expandable = !row.shortcut && (row.isRoot || canExpandPath(row.path));
          const isLoading = entry?.status === 'loading';
          const isError = entry?.status === 'error';
          // 只有「已加载且确实没有子目录」才收起箭头；没加载过先当有（点开才知道）。
          const hasChildren = rowHasChildren(row);
          const showChevron = expandable && hasChildren;
          const isContext = contextPath != null && !row.shortcut && contextPath === row.path;
          const isDropHover = dropHoverPath != null && dropHoverPath === row.path;

          return (
            <Fragment key={row.key}>
            {gap(index - (indices[i - 1] ?? -1) - 1)}
            <div
              role="treeitem"
              aria-level={row.depth + 1}
              aria-setsize={virtual ? row.siblings : undefined}
              aria-posinset={virtual ? row.position : undefined}
              aria-selected={isSelected}
              aria-expanded={showChevron ? isExpanded : undefined}
              data-row-key={row.key}
              {...{ [TREE_PATH_ATTR]: row.path }}
              tabIndex={tabStop === index ? 0 : -1}
              onFocus={() => setFocusKey(row.key)}
              className={`group flex items-center gap-0.5 pr-2 h-7 cursor-pointer transition-colors outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-indigo-500/60 ${
                isDropHover
                  ? 'bg-indigo-500/25 text-fg ring-1 ring-inset ring-indigo-400/70'
                  : isContext
                    ? 'bg-state-mid text-fg'
                    : isSelected
                      ? 'bg-indigo-500/10 text-fg'
                      : 'text-fg-secondary hover:bg-state-soft/50 hover:text-fg'
              }`}
              style={{ paddingLeft: 6 + row.depth * INDENT_PX }}
              onClick={() => {
                setFocusKey(row.key);
                onNavigate(row.path);
              }}
              onContextMenu={(e) => {
                if (!onContextMenu) return;
                e.preventDefault();
                e.stopPropagation();
                onContextMenu(row.path, e.clientX, e.clientY);
              }}
              title={row.path}
            >
              <button
                type="button"
                className={`flex-shrink-0 w-4 h-4 flex items-center justify-center ${
                  showChevron
                    ? 'text-fg-disabled hover:text-fg-secondary'
                    : 'text-transparent pointer-events-none'
                }`}
                onClick={(e) => {
                  e.stopPropagation();
                  if (!expandable) return;
                  browseBranch(row.path, onToggleExpand);
                }}
                tabIndex={-1}
                aria-label={isExpanded ? '收起' : '展开'}
              >
                {isLoading && !entry?.dirs.length ? (
                  <span className="block w-1.5 h-1.5 rounded-full bg-zinc-600 animate-pulse" />
                ) : (
                  <svg
                    className="w-2.5 h-2.5 transition-transform duration-100"
                    fill="currentColor"
                    viewBox="0 0 16 16"
                    style={{ transform: isExpanded ? 'rotate(90deg)' : 'none' }}
                  >
                    <path d="M6 3.5L11 8l-5 4.5V3.5z" />
                  </svg>
                )}
              </button>

              {/* monochrome folder — low contrast, matches list density */}
              <svg
                className={`w-3.5 h-3.5 flex-shrink-0 ${
                  row.isSymlink
                    ? 'text-fg-tertiary'
                    : isSelected
                      ? 'text-fg-secondary'
                      : 'text-fg-disabled group-hover:text-fg-tertiary'
                }`}
                fill="none"
                stroke="currentColor"
                strokeWidth={1.5}
                viewBox="0 0 24 24"
                aria-hidden
              >
                {row.shortcut ? (
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    d="M3 12l9-8 9 8M5 10v9a1 1 0 001 1h3v-6h6v6h3a1 1 0 001-1v-9"
                  />
                ) : row.isSymlink ? (
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    d="M13.828 10.172a4 4 0 00-5.656 0l-4 4a4 4 0 105.656 5.656l1.102-1.101m-.758-4.899a4 4 0 005.656 0l4-4a4 4 0 00-5.656-5.656l-1.1 1.1"
                  />
                ) : (
                  <path
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    d="M3 7a2 2 0 012-2h3.172a2 2 0 011.414.586l1.828 1.828A2 2 0 0012.828 8H19a2 2 0 012 2v7a2 2 0 01-2 2H5a2 2 0 01-2-2V7z"
                  />
                )}
              </svg>

              <span className="ml-1.5 min-w-0 flex-1 truncate text-body leading-none">
                {row.isRoot ? '/' : row.name}
              </span>

              {isError && (
                <button
                  type="button"
                  className="flex-shrink-0 text-caption text-fg-tertiary hover:text-red-400 px-1"
                  title={entry?.error ?? '加载失败'}
                  tabIndex={-1}
                  onClick={(e) => {
                    e.stopPropagation();
                    browseBranch(row.path, onRetry);
                  }}
                >
                  重试
                </button>
              )}
            </div>
            </Fragment>
          );
        })}
        {gap(rows.length - (indices[indices.length - 1] ?? -1) - 1)}
      </div>
    </div>
  );
}
