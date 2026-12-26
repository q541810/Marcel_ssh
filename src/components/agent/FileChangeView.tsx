import { memo, useRef, useEffect, useMemo, useCallback } from 'react';
import { useMessageViewState } from '@/hooks/messageViewState';
import { diffLines, lineDiff } from 'diff';
import { Virtualizer, type VirtualizerHandle } from 'virtua';
import { editBlocks, parseHunks, type EditBlock } from './editPreview';

interface Props {
  /**
   * 走本视图的工具名。**刻意写死成字面量 union，不从 `toolCatalog` 的
   * `FileChangeToolName` import**：往 catalog 的 `payload: 'file-change'` 清单里
   * 加名字时，`ToolCallCard` 的传参处会编译不过，逼着人回来扩这里、并想清楚
   * 新工具该走哪一支（见 `toolCatalog.ts` 中 `FILE_CHANGE_TOOL_NAMES` 的说明）。
   */
  toolName: 'write_file' | 'edit_file' | 'local_write_file' | 'local_edit_file';
  arguments: Record<string, unknown>;
  metadata?: Record<string, unknown>;
}

/** 渲染分支：整文件内容（write 形状）/ 前后对照 diff（edit 形状）。 */
type FileChangeBranch = 'content' | 'diff';

/**
 * 工具名 → 分支。
 *
 * 写工具**平时**走内容分支（工具执行结果只有 path/bytes 元数据），但审批前预演
 * 会带来 `before` / `after` / `hunks` —— 那时必须切到 diff 分支，才能让「覆盖这个
 * 文件」与「编辑这个文件」看到同一种前后对照。判据是 metadata 里有没有预演数据，
 * 不是工具名本身。
 *
 * `never` 兜底是刻意的：props 的 union 一扩而这里没登记，`tsc` 立刻报错 —— 否则
 * 新名字会掉进 diff 分支，拿需要 `old_content` / `new_content` 的分支去渲染只给
 * `content` 的参数，得到一个空 diff，比显示原始输出更误导。
 */
function branchOf(
  toolName: Props['toolName'],
  metadata?: Record<string, unknown>,
): FileChangeBranch {
  switch (toolName) {
    case 'write_file':
    case 'local_write_file':
      return hasPreviewMetadata(metadata) ? 'diff' : 'content';
    // 本机编辑与远端编辑参数键、metadata 形状完全一致（后端同一份
    // `build_edit_display_metadata`），共用 diff 这一支。
    case 'edit_file':
    case 'local_edit_file':
      return 'diff';
    default: {
      const exhaustive: never = toolName;
      return exhaustive;
    }
  }
}

/** 写工具是否带着审批预演的数据（只有审批弹窗那一次会带）。 */
function hasPreviewMetadata(metadata?: Record<string, unknown>): boolean {
  if (!metadata) return false;
  if (metadata.before != null || metadata.after != null) return true;
  return Array.isArray(metadata.hunks) && metadata.hunks.length > 0;
}

type DiffRow = {
  left: string | null;
  right: string | null;
  type: 'unchanged' | 'removed' | 'added';
};

const DISJOINT_CHECK_MIN_LINES = 256;

function hasManyLines(text: string) {
  if (text.length < DISJOINT_CHECK_MIN_LINES) return false;
  let offset = 0;
  for (let i = 1; i < DISJOINT_CHECK_MIN_LINES; i++) {
    const end = text.indexOf('\n', offset);
    if (end < 0) return false;
    offset = end + 1;
  }
  return offset < text.length;
}

/** 整段覆盖可能有几千行完全不同的短文本，逐步尝试所有编辑距离会卡住审批。
 * 只在两边都很长且首行不同的时候探测。用 diff 自己的默认分词（含行尾），
 * 确认没有任何公共行时，结果必为一整段删除接一整段新增，仍走原来的配对。 */
function lineChanges(oldText: string, newText: string) {
  if (
    hasManyLines(oldText) && hasManyLines(newText) &&
    !newText.startsWith(oldText.slice(0, oldText.indexOf('\n') + 1))
  ) {
    const oldLines = new Set(lineDiff.tokenize(oldText, {}));
    if (!lineDiff.tokenize(newText, {}).some((line) => oldLines.has(line))) {
      return [
        { value: oldText, removed: true, added: false },
        { value: newText, removed: false, added: true },
      ];
    }
  }
  return diffLines(oldText, newText);
}

function buildDiffRows(oldText: string, newText: string): DiffRow[] {
  const changes = lineChanges(oldText, newText);
  const rows: DiffRow[] = [];

  let i = 0;
  while (i < changes.length) {
    const change = changes[i];
    const lines = splitContent(change.value);

    if (!change.added && !change.removed) {
      for (const line of lines) {
        rows.push({ left: line, right: line, type: 'unchanged' });
      }
      i++;
    } else if (change.removed) {
      const nextChange = changes[i + 1];

      if (nextChange?.added) {
        const addedLines = splitContent(nextChange.value);
        const maxLen = Math.max(lines.length, addedLines.length);

        for (let j = 0; j < maxLen; j++) {
          const leftLine = lines[j] ?? null;
          const rightLine = addedLines[j] ?? null;
          rows.push({ left: leftLine, right: rightLine, type: leftLine ? 'removed' : 'added' });
        }
        i += 2;
      } else {
        for (const line of lines) {
          rows.push({ left: line, right: null, type: 'removed' });
        }
        i++;
      }
    } else {
      for (const line of lines) {
        rows.push({ left: null, right: line, type: 'added' });
      }
      i++;
    }
  }

  return rows;
}

function splitContent(text: string): string[] {
  const lines = text.split('\n');
  if (lines[lines.length - 1] === '') lines.pop();
  return lines;
}

function findLineIdx(content: string, target: string): number {
  if (!target) return 0;
  const idx = content.indexOf(target);
  if (idx === -1) return 0;
  return content.substring(0, idx).split('\n').length - 1;
}


/** Indices of first row of each changed region in a full-file diff. */
function changedRegionStarts(rows: DiffRow[]): number[] {
  const starts: number[] = [];
  let inChange = false;
  for (let i = 0; i < rows.length; i++) {
    const changed = rows[i].type !== 'unchanged';
    if (changed && !inChange) {
      starts.push(i);
      inChange = true;
    } else if (!changed) {
      inChange = false;
    }
  }
  return starts;
}

function TruncatedNote() {
  return (
    <div className="px-3 py-1 text-caption text-amber-400 font-mono border-b border-edge/50 bg-amber-950/20">
      内容较大，仅显示开头部分
    </div>
  );
}

function DiffRowView({
  row,
  dataLine,
  afterLine,
  dataMatch,
}: {
  row: DiffRow;
  dataLine?: number;
  afterLine?: number;
  dataMatch?: number;
}) {
  const isChanged = row.type !== 'unchanged';
  const leftHasContent = row.left !== null;
  const rightHasContent = row.right !== null;

  const leftBg = isChanged && leftHasContent ? 'bg-red-950/30' : '';
  const rightBg = isChanged && rightHasContent ? 'bg-emerald-950/40' : '';
  const leftText = isChanged && leftHasContent ? 'text-red-300' : 'text-fg-secondary';
  const rightText = isChanged && rightHasContent ? 'text-emerald-200' : 'text-fg-secondary';

  let marker: string;
  if (row.left !== null && row.right !== null) marker = '~';
  else if (row.left !== null) marker = '-';
  else marker = '+';

  return (
    <div className="flex min-w-max" data-line={dataLine} data-after-line={afterLine} data-match={dataMatch}>
      <span className="flex-shrink-0 w-10 text-right pr-2 select-none border-r border-edge/50 font-mono text-meta">
        {row.left !== null ? (
          <span className="text-red-400">{marker}</span>
        ) : (
          <span className="text-green-400">{marker}</span>
        )}
      </span>
      <div className={`flex-1 border-r border-edge/50 ${leftBg}`}>
        {row.left !== null ? (
          <span className={`whitespace-pre block px-2 font-mono text-meta ${leftText}`}>{row.left}</span>
        ) : (
          <span className="block px-2">&nbsp;</span>
        )}
      </div>
      <div className={`flex-1 ${rightBg}`}>
        {row.right !== null ? (
          <span className={`whitespace-pre block px-2 font-mono text-meta ${rightText}`}>{row.right}</span>
        ) : (
          <span className="block px-2">&nbsp;</span>
        )}
      </div>
    </div>
  );
}

/** 切换上一处 / 下一处时只更新导航，保留原文、选区与全部定位锚点。 */
const FullDiffRows = memo(function FullDiffRows({
  rows,
  regionStarts,
}: {
  rows: DiffRow[];
  regionStarts: number[];
}) {
  let leftLine = 1;
  let rightLine = 1;
  let nextRegion = 0;
  return rows.map((row, i) => (
    <DiffRowView
      key={i}
      row={row}
      dataLine={row.left !== null ? leftLine++ : undefined}
      afterLine={row.right !== null ? rightLine++ : undefined}
      dataMatch={regionStarts[nextRegion] === i ? nextRegion++ : undefined}
    />
  ));
});

/** 行坐标分别推进，插入行不占用原文行号，删除行不占用新行号。 */
function blockRows(block: EditBlock) {
  let left = block.startLine;
  let right = block.afterStartLine;
  return buildDiffRows(block.before, block.after).map((row) => ({
    row,
    line: row.left === null ? undefined : left++,
    afterLine: row.right === null ? undefined : right++,
  }));
}

const HunkRows = memo(function HunkRows({ block, count }: { block: EditBlock; count: number }) {
  const { hunk, header } = block;
  const range = hunk.end > hunk.first + 1 ? `${hunk.first + 1}–${hunk.end}` : hunk.end;
  return (
    <div
      data-hunk={hunk.first}
      data-match={header ? hunk.first : undefined}
      className={header && hunk.first ? 'border-t border-edge-strong/40 mt-1 pt-1' : ''}
    >
      {header && (
        <div className="px-2 py-0.5 text-caption font-mono text-fg-tertiary">
          第 {range}/{count} 处 · L{hunk.startLine}
        </div>
      )}
      {blockRows(block).map(({ row, line, afterLine }, ri) => (
        <DiffRowView key={ri} row={row} dataLine={line} afterLine={afterLine} />
      ))}
    </div>
  );
});

function MatchNavBar({
  count,
  activeIndex,
  label,
  onGo,
}: {
  count: number;
  activeIndex: number;
  label?: string;
  onGo: (index: number) => void;
}) {
  if (count <= 1) return null;
  const showPills = count <= 8;

  return (
    <div className="flex items-center gap-2 px-3 py-1 border-b border-edge/50 bg-surface/80">
      <button
        type="button"
        disabled={activeIndex <= 0}
        onClick={() => onGo(activeIndex - 1)}
        className="px-1.5 py-0.5 rounded text-caption text-fg-secondary bg-fill hover:bg-fill-strong disabled:opacity-30 disabled:cursor-not-allowed"
        aria-label="上一处"
      >
        ‹
      </button>
      <span className="text-caption font-mono text-fg-secondary tabular-nums min-w-[4.5rem] text-center">
        {activeIndex + 1} / {count}
        {label ? ` · ${label}` : ''}
      </span>
      <button
        type="button"
        disabled={activeIndex >= count - 1}
        onClick={() => onGo(activeIndex + 1)}
        className="px-1.5 py-0.5 rounded text-caption text-fg-secondary bg-fill hover:bg-fill-strong disabled:opacity-30 disabled:cursor-not-allowed"
        aria-label="下一处"
      >
        ›
      </button>
      {showPills && (
        <div className="flex items-center gap-1 ml-1 flex-wrap">
          {Array.from({ length: count }, (_, i) => (
            <button
              key={i}
              type="button"
              onClick={() => onGo(i)}
              className={`min-w-[1.25rem] h-5 px-1 rounded text-caption font-mono transition-colors ${
                i === activeIndex
                  ? 'bg-indigo-600 text-white'
                  : 'bg-fill text-fg-secondary hover:bg-fill-strong hover:text-fg'
              }`}
            >
              {i + 1}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function FileChangeView({ toolName, arguments: args, metadata }: Props) {
  if (branchOf(toolName, metadata) === 'content') {
    const content = String(args.content ?? '');
    if (!content) return null;

    const lines = splitContent(content);
    const lineNumWidth = String(lines.length).length;

    return (
      <div className="border-t border-edge/50">
        <div className="overflow-auto max-h-64 font-mono text-meta leading-relaxed">
          {lines.map((line, i) => (
            <div key={i} className="flex hover:bg-state-soft/50">
              <span
                className="flex-shrink-0 text-right text-fg-disabled select-none px-2 border-r border-edge/50"
                style={{ minWidth: `${lineNumWidth + 1.5}ch` }}
              >
                {i + 1}
              </span>
              <span className="text-fg-secondary whitespace-pre px-2">{line}</span>
            </div>
          ))}
        </div>
      </div>
    );
  }

  return <FileDiffView arguments={args} metadata={metadata} />;
}

function FileDiffView({ arguments: args, metadata }: Pick<Props, 'arguments' | 'metadata'>) {
  // ── diff 分支：edit_file / local_edit_file，以及带审批预演 metadata 的写工具 ──
  // metadata（before/after/hunks/match_line_positions/occurrences…）在编辑与写入
  // 两族同形（后端 `build_edit_display_metadata` / `build_write_display_metadata`），
  // 所以这一段完全共用。
  const oldContent = String(args.old_content ?? '');
  const newContent = String(args.new_content ?? '');
  const replaceAll = args.replace_all === true;
  const occurrences = metadata?.occurrences != null ? Number(metadata.occurrences) : 0;
  const hunks = useMemo(() => parseHunks(metadata), [metadata]);
  const hunkMatches = hunks?.[hunks.length - 1].end;
  const delta = typeof metadata?.match_line_delta === 'number' && Number.isSafeInteger(metadata.match_line_delta)
    ? metadata.match_line_delta : undefined;
  const matchLines = useMemo(() => {
    const lines = metadata?.match_line_positions;
    return Array.isArray(lines) && lines.every((l) => Number.isSafeInteger(l) && l > 0)
      ? lines as number[] : [];
  }, [metadata?.match_line_positions]);
  const preview = useMemo(() => hunks && editBlocks(hunks, matchLines, delta), [hunks, matchLines, delta]);
  const virtualizer = useRef<VirtualizerHandle>(null);
  const hasMatchTargets = delta !== undefined && matchLines.length > 1;
  const before = metadata?.before != null ? String(metadata.before) : '';
  const after = metadata?.after != null ? String(metadata.after) : '';
  const fileContent = metadata?.file_content ? String(metadata.file_content) : '';
  const linePosition = metadata?.line_position ? Number(metadata.line_position) : 0;
  const truncated = metadata?.truncated === true;

  const containerRef = useRef<HTMLDivElement>(null);
  const [activeMatch, setActiveMatch] = useMessageViewState('diff-active-match', 0);
  const activeMatchRef = useRef(activeMatch);
  activeMatchRef.current = activeMatch;
  const [savedDiff, saveDiff] = useMessageViewState('diff-source', [before, after, hunkMatches, fileContent, linePosition]);
  const previousDiff = useRef(savedDiff);

  const fullDiffRows = useMemo(() => {
    if (!hunks && (before || after)) return buildDiffRows(before, after);
    return null;
  }, [before, after, hunks]);

  const regionStarts = useMemo(
    () => (fullDiffRows ? changedRegionStarts(fullDiffRows) : []),
    [fullDiffRows],
  );

  const matchCount = useMemo(() => {
    if (hunkMatches) return hunkMatches;
    if (hasMatchTargets) return matchLines.length;
    if (regionStarts.length > 0) return regionStarts.length;
    if (matchLines.length > 1) return matchLines.length;
    if (occurrences > 1) return occurrences;
    return 1;
  }, [hunkMatches, regionStarts.length, matchLines.length, occurrences, hasMatchTargets]);

  const activeLine = matchLines[activeMatch] ?? hunks?.find((h) => activeMatch < h.end)?.startLine;
  const scrollToMatch = useCallback(
    (index: number) => {
      const maxIdx = Math.max(0, matchCount - 1);
      const clamped = Math.max(0, Math.min(index, maxIdx));
      setActiveMatch(clamped);
      const root = containerRef.current;
      if (!root) return;
      const original = matchLines[clamped];
      const grows = delta !== undefined && delta > 0;
      const target = grows && original ? original + clamped * delta : original;
      const attr = grows ? 'data-after-line' : 'data-line';
      let el: Element | null = null;
      if (preview) {
        const { blocks } = preview;
        const first = blocks.findIndex((b) => clamped < b.hunk.end);
        if (first < 0) return;
        const hunk = blocks[first].hunk;
        let index = first;
        while (target && blocks[index + 1]?.hunk === hunk &&
          (grows ? blocks[index + 1].afterStartLine : blocks[index + 1].startLine) <= target) {
          index++;
        }
        if (preview.virtual && virtualizer.current) {
          const block = blocks[index];
          const row = blockRows(block).findIndex((r) => (grows ? r.afterLine : r.line) === target);
          // 目标行可能尚未挂载。先定位虚拟块，再把块内实际的差异行对到视口中央。
          const lineHeight = parseFloat(getComputedStyle(root).lineHeight) || 0;
          const offset = (Math.max(0, row) + (block.header ? 1 : 0) + 0.5) * lineHeight;
          virtualizer.current.scrollToIndex(index, { offset: offset - root.clientHeight / 2 });
          return;
        }
        const group = root.querySelector(`[data-hunk="${hunk.first}"]`);
        el = (target && group?.querySelector(`[${attr}="${target}"]`)) || group;
      } else {
        if (target && hasMatchTargets) {
          el = root.querySelector(`[${attr}="${target}"]`);
        }
        el ??= root.querySelector(`[data-match="${clamped}"]`) ??
          (clamped === 0 ? root.querySelector('[data-match]') : null);
      }
      // Legacy / single-edit: jump by line_position when no match anchors.
      if (!el && linePosition > 0) {
        el = root.querySelector(`[data-line="${linePosition}"]`);
      }
      if (!el) return;
      // Scroll inside overflow container (scrollIntoView can scroll the page).
      const parentRect = root.getBoundingClientRect();
      const elRect = el.getBoundingClientRect();
      const scrollDelta =
        elRect.top - parentRect.top - root.clientHeight / 2 + elRect.height / 2;
      root.scrollTo({ top: Math.max(0, root.scrollTop + scrollDelta), behavior: 'smooth' });
    },
    [matchCount, linePosition, setActiveMatch, preview, matchLines, delta, hasMatchTargets],
  );

  // Restore the selected change after virtual remount; new diff content starts at the first change.
  useEffect(() => {
    const identity = [before, after, hunkMatches, fileContent, linePosition];
    const changed = identity.some((value, i) => value !== previousDiff.current[i]);
    previousDiff.current = identity;
    saveDiff(identity);
    if (!before && !after && !hunkMatches && !fileContent) return;
    let cancelled = false;
    const run = () => {
      if (cancelled) return;
      scrollToMatch(changed ? 0 : activeMatchRef.current);
    };
    // Double rAF: wait until DiffRowView with data-match is painted.
    const id = requestAnimationFrame(() => {
      requestAnimationFrame(run);
    });
    return () => {
      cancelled = true;
      cancelAnimationFrame(id);
    };
  }, [before, after, hunkMatches, fileContent, linePosition, scrollToMatch, saveDiff]);

  const bannerText =
    replaceAll || occurrences > 1
      ? `替换全部 · ${occurrences > 0 ? occurrences : matchCount} 处`
      : null;

  // ── Full before/after diff ──
  if (fullDiffRows && fullDiffRows.length > 0) {
    return (
      <div className="border-t border-edge/50">
        {truncated && <TruncatedNote />}
        {bannerText && (
          <div className="px-3 py-1 text-caption text-amber-400 font-mono border-b border-edge/50 bg-amber-950/20">
            {bannerText}
          </div>
        )}
        <MatchNavBar
          count={matchCount}
          activeIndex={activeMatch}
          label={activeLine ? `L${activeLine}` : undefined}
          onGo={scrollToMatch}
        />
        <div ref={containerRef} className="overflow-auto max-h-64 w-full text-meta leading-relaxed">
          <FullDiffRows rows={fullDiffRows} regionStarts={regionStarts} />
        </div>
      </div>
    );
  }

  // ── Hunk list (large files) ──
  if (hunks && hunks.length > 0) {
    return (
      <div className="border-t border-edge/50">
        {truncated && <TruncatedNote />}
        {bannerText && (
          <div className="px-3 py-1 text-caption text-amber-400 font-mono border-b border-edge/50 bg-amber-950/20">
            {bannerText}
          </div>
        )}
        <MatchNavBar
          count={matchCount}
          activeIndex={activeMatch}
          label={activeLine ? `L${activeLine}` : undefined}
          onGo={scrollToMatch}
        />
        <div ref={containerRef} className="overflow-auto max-h-64 w-full text-meta leading-relaxed">
          {preview?.virtual ? (
            <Virtualizer ref={virtualizer} data={preview.blocks} ssrCount={2}>
              {(block, index) => <HunkRows key={index} block={block} count={matchCount} />}
            </Virtualizer>
          ) : preview?.blocks.map((block) => (
            <HunkRows key={block.hunk.first} block={block} count={matchCount} />
          ))}
        </div>
      </div>
    );
  }

  // ── Legacy: file_content + single old/new patch ──
  if (fileContent) {
    const diffRows = buildDiffRows(oldContent, newContent);
    const allFileLines = splitContent(fileContent);
    const editLine0 = newContent
      ? findLineIdx(fileContent, newContent)
      : Math.max(0, linePosition - 1);
    const newLineCount = splitContent(newContent).length;
    const preLines = allFileLines.slice(0, editLine0);
    const postLines = allFileLines.slice(editLine0 + newLineCount);

    const preStartLine = linePosition > 0 ? linePosition - preLines.length : 1;
    const postStartLine = linePosition > 0 ? linePosition + newLineCount : editLine0 + newLineCount + 1;

    return (
      <div className="border-t border-edge/50">
        {replaceAll && (
          <div className="px-3 py-1 text-caption text-amber-400 font-mono border-b border-edge/50 bg-amber-950/20">
            替换全部
            {occurrences > 1 ? ` · ${occurrences} 处` : ''}
          </div>
        )}
        <div ref={containerRef} className="overflow-auto max-h-64 w-full text-meta leading-relaxed">
          {preLines.map((line, i) => (
            <div key={`pre-${i}`} data-line={preStartLine + i} className="flex hover:bg-state-soft/30">
              <span className="flex-shrink-0 w-10 text-right pr-2 text-fg-disabled select-none border-r border-edge/50 font-mono">
                {preStartLine + i}
              </span>
              <span className="text-fg-secondary whitespace-pre block px-2 font-mono">{line}</span>
            </div>
          ))}
          {preLines.length > 0 && <div className="border-t border-edge-strong/30 my-0.5" />}
          {diffRows.map((row, dIdx) => (
            <DiffRowView key={`diff-${dIdx}`} row={row} dataLine={linePosition + dIdx} dataMatch={dIdx === 0 ? 0 : undefined} />
          ))}
          {postLines.length > 0 && <div className="border-t border-edge-strong/30 my-0.5" />}
          {postLines.map((line, i) => (
            <div key={`post-${i}`} data-line={postStartLine + i} className="flex hover:bg-state-soft/30">
              <span className="flex-shrink-0 w-10 text-right pr-2 text-fg-disabled select-none border-r border-edge/50 font-mono">
                {postStartLine + i}
              </span>
              <span className="text-fg-secondary whitespace-pre block px-2 font-mono">{line}</span>
            </div>
          ))}
        </div>
      </div>
    );
  }

  // Fallback: no file content, show diff-only view
  const rows = buildDiffRows(oldContent, newContent);
  if (rows.length === 0) return null;

  return (
    <div className="border-t border-edge/50">
      {replaceAll && (
        <div className="px-3 py-1 text-caption text-amber-400 font-mono border-b border-edge/50 bg-amber-950/20">
          替换全部 &mdash;{' '}
          <code className="text-amber-300">
            {oldContent.slice(0, 50)}
            {oldContent.length > 50 ? '...' : ''}
          </code>
          共 {oldContent.split('\n').filter((l) => l).length} 行
        </div>
      )}
      <div className="overflow-auto max-h-64 w-full font-mono text-meta leading-relaxed">
        {rows.map((row, i) => (
          <DiffRowView key={i} row={row} />
        ))}
      </div>
    </div>
  );
}

export default memo(FileChangeView);
