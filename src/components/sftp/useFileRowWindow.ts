import { useCallback, useLayoutEffect, useRef, useState, type RefObject } from 'react';

export const WINDOW_THRESHOLD = 120;
const PAGE = 12;

/** 文件表、手机文件列表和目录树共用等高行测量、滚动与上下缓冲区。 */
export function useFileRowWindow(
  list: RefObject<HTMLElement | null>,
  count: number,
  visible: boolean,
  kind: 'tbody' | 'ul' | 'tree',
) {
  const table = kind === 'tbody';
  const virtual = count > WINDOW_THRESHOLD;
  const [view, setView] = useState({ page: 0, rows: 24, height: kind === 'ul' ? 66 : 28 });
  const previousHeight = useRef(view.height);
  const measuredHeight = useRef(view.height);
  const pendingIndex = useRef<number | null>(null);

  const scroller = useCallback(() => {
    const root = list.current;
    return (table ? root?.parentElement : root)?.parentElement;
  }, [list, table]);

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
      const row = root.querySelector<HTMLElement>(kind === 'tree' ? '[data-row-key]' : '[data-file-name]');
      // offsetHeight 会把 31.5px 取整，几十行后目标就被表头挡住；边界框又会受转场缩放影响。
      const height = row && parseFloat(getComputedStyle(row).height);
      measuredHeight.current = height || view.height;
      update(el, measuredHeight.current);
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
  }, [virtual, visible, scroller, update, view.height, count, kind, list]);

  const revealIndex = useCallback((index: number) => {
    const el = scroller();
    if (!virtual || index < 0 || !el) return;
    // 首次定位可能和测量新字号同帧。占位高度提交后，再按真实视口校正底边。
    if (measuredHeight.current !== view.height) {
      pendingIndex.current = index;
      return;
    }
    pendingIndex.current = null;
    // 表头占据首行上方的位置，手机玻璃底栏则依靠滚动容器的 scroll-padding。
    const header = table ? list.current?.previousElementSibling?.clientHeight ?? 0 : 0;
    const footer = table ? list.current?.parentElement?.nextElementSibling?.clientHeight ?? 0 : 0;
    const padding = parseFloat(getComputedStyle(el).scrollPaddingBottom) || 0;
    const inset = kind === 'tree' && list.current ? parseFloat(getComputedStyle(list.current).paddingTop) || 0 : 0;
    const room = Math.max(view.height, el.clientHeight - header - footer - padding);
    const top = index * view.height + inset;
    if (top < el.scrollTop) el.scrollTop = Math.floor(top);
    else if (top + view.height > el.scrollTop + room) el.scrollTop = Math.ceil(top + view.height - room);
    update(el, view.height);
  }, [virtual, scroller, table, list, kind, view.height, update]);

  useLayoutEffect(() => {
    if (pendingIndex.current != null) revealIndex(pendingIndex.current);
  }, [revealIndex]);

  const page = Math.min(view.page, Math.max(0, count - view.rows));
  const start = virtual ? Math.max(0, page - PAGE * 2) : 0;
  const end = virtual ? Math.min(count, page + view.rows + PAGE * 3) : count;
  return { virtual, start, end, height: view.height, revealIndex };
}
