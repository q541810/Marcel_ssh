import { forwardRef, useCallback, useImperativeHandle, useLayoutEffect, useRef, useState, type ReactElement } from 'react';
import { flashElement } from '@/lib/flashElement';
import type { SftpFileEntry } from '@/lib/types';

export interface FileEntryRowsHandle {
  reveal(name: string): void;
}

interface Props {
  as: 'tbody' | 'ul';
  entries: SftpFileEntry[];
  visible?: boolean;
  children: (entry: SftpFileEntry, index: number) => ReactElement;
}

const WINDOW_THRESHOLD = 120;
const PAGE = 12;

/**
 * 文件行等高，保留原生表格列宽、吸顶表头、列表层级和滚动容器。
 * 只在滚过一组行后换一批，滚动时只重绘这里，不让文件页、目录树或编辑器跟着重绘。
 */
const FileEntryRows = forwardRef<FileEntryRowsHandle, Props>(function FileEntryRows(
  { as, entries, visible = true, children }, ref,
) {
  const table = as === 'tbody';
  const virtual = entries.length > WINDOW_THRESHOLD;
  const list = useRef<HTMLElement | null>(null);
  const bind = useCallback((node: HTMLElement | null) => { list.current = node; }, []);
  const [view, setView] = useState({ page: 0, rows: 24, height: table ? 28 : 66 });
  const previousHeight = useRef(view.height);
  const [jump, setJump] = useState<{ name: string } | null>(null);

  const scroller = useCallback(() => {
    const root = list.current;
    return (table ? root?.parentElement : root)?.parentElement;
  }, [table]);

  const update = useCallback((el: HTMLElement, height: number) => {
    const page = Math.floor(Math.max(0, el.scrollTop) / (height * PAGE)) * PAGE;
    const rows = Math.max(1, Math.ceil(el.clientHeight / height));
    setView((old) => old.page === page && old.rows === rows && old.height === height
      ? old : { page, rows, height });
  }, []);

  useLayoutEffect(() => {
    const el = scroller();
    const root = list.current;
    if (!virtual || !visible || !el || !root) return;
    // 字号变化时，等上下占位都按新行高提交后再还原正在看的那一行。
    if (view.height !== previousHeight.current) {
      el.scrollTop = el.scrollTop / previousHeight.current * view.height;
      previousHeight.current = view.height;
    }
    const scroll = () => update(el, view.height);
    const measure = () => {
      const row = root.querySelector<HTMLElement>('[data-file-name]');
      // offsetHeight 会把 31.5px 取整，几十行后目标就被表头挡住；边界框又会受转场缩放影响。
      const height = row && parseFloat(getComputedStyle(row).height);
      update(el, height || view.height);
    };
    measure();
    el.addEventListener('scroll', scroll, { passive: true });
    // 工具条、选择模式、手机底栏和字号都可能使可用空间改变。隐藏时保留上次行高。
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    observer.observe(root);
    return () => {
      el.removeEventListener('scroll', scroll);
      observer.disconnect();
    };
  }, [virtual, visible, scroller, update, view.height, entries.length]);

  useImperativeHandle(ref, () => ({
    reveal(name) {
      const index = entries.findIndex((e) => e.name === name);
      if (index < 0) return;
      const el = scroller();
      if (virtual && el) {
        // 表头占据首行上方的位置，手机玻璃底栏则依靠滚动容器的 scroll-padding。
        const header = table ? list.current?.previousElementSibling?.clientHeight ?? 0 : 0;
        const footer = table ? list.current?.parentElement?.nextElementSibling?.clientHeight ?? 0 : 0;
        const padding = parseFloat(getComputedStyle(el).scrollPaddingBottom) || 0;
        const room = Math.max(view.height, el.clientHeight - header - footer - padding);
        const top = index * view.height;
        if (top < el.scrollTop) el.scrollTop = Math.floor(top);
        else if (top + view.height > el.scrollTop + room) el.scrollTop = Math.ceil(top + view.height - room);
        update(el, view.height);
      }
      setJump({ name });
    },
  }), [entries, scroller, table, update, view.height, virtual]);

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

  const count = entries.length;
  const page = Math.min(view.page, Math.max(0, count - view.rows));
  const start = virtual ? Math.max(0, page - PAGE * 2) : 0;
  const end = virtual ? Math.min(count, page + view.rows + PAGE * 3) : count;
  const spacer = (rows: number) => {
    if (rows <= 0) return null;
    const height = rows * view.height;
    return table
      ? <tr aria-hidden="true"><td colSpan={4} style={{ height, padding: 0, border: 0 }} /></tr>
      : <li aria-hidden="true" style={{ height, border: 0 }} />;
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
