import { forwardRef, useCallback, useImperativeHandle, useLayoutEffect, useRef, useState, type ReactElement } from 'react';
import { flashElement } from '@/lib/flashElement';
import type { SftpFileEntry } from '@/lib/types';
import { useFileRowWindow } from './useFileRowWindow';

export interface FileEntryRowsHandle {
  reveal(name: string): void;
}

interface Props {
  as: 'tbody' | 'ul';
  entries: SftpFileEntry[];
  visible?: boolean;
  children: (entry: SftpFileEntry, index: number) => ReactElement;
}

/**
 * 文件行等高，保留原生表格列宽、吸顶表头、列表层级和滚动容器。
 * 只在滚过一组行后换一批，滚动时只重绘这里，不让文件页、目录树或编辑器跟着重绘。
 */
const FileEntryRows = forwardRef<FileEntryRowsHandle, Props>(function FileEntryRows(
  { as, entries, visible = true, children }, ref,
) {
  const table = as === 'tbody';
  const list = useRef<HTMLElement | null>(null);
  const bind = useCallback((node: HTMLElement | null) => { list.current = node; }, []);
  const [jump, setJump] = useState<{ name: string } | null>(null);
  const count = entries.length;
  const { virtual, start, end, height, revealIndex } = useFileRowWindow(list, count, visible, as);

  useImperativeHandle(ref, () => ({
    reveal(name) {
      const index = entries.findIndex((e) => e.name === name);
      if (index < 0) return;
      revealIndex(index);
      setJump({ name });
    },
  }), [entries, revealIndex]);

  useLayoutEffect(() => {
    if (!jump || !visible || !list.current) return;
    // 文件名可能含引号等特殊字符，不拼进选择器。高亮在 React 提交焦点样式之后触发。
    const row = Array.from(list.current.querySelectorAll<HTMLElement>('[data-file-name]'))
      .find((node) => node.dataset.fileName === jump.name);
    if (row) {
      if (!virtual) row.scrollIntoView?.({ block: 'nearest' });
      flashElement(row);
    }
    setJump(null);
  }, [jump, visible, virtual]);
  const spacer = (rows: number) => {
    if (rows <= 0) return null;
    const gap = rows * height;
    return table
      ? <tr aria-hidden="true"><td colSpan={4} style={{ height: gap, padding: 0, border: 0 }} /></tr>
      : <li aria-hidden="true" style={{ height: gap, border: 0 }} />;
  };
  const body = virtual && !visible ? spacer(count) : (
    <>
      {spacer(start)}
      {virtual ? entries.slice(start, end).map((entry, i) => children(entry, start + i)) : entries.map(children)}
      {spacer(count - end)}
    </>
  );
  const style = virtual ? { overflowAnchor: 'none', whiteSpace: 'nowrap' } as const : undefined;
  return table
    ? <tbody ref={bind} style={style}>{body}</tbody>
    : <ul ref={bind} style={style} className="mono-file-list divide-y divide-edge-subtle/80">{body}</ul>;
});

export default FileEntryRows;
