/**
 * useFileDrop — 通用文件拖拽 hook
 *
 * Tauri v2 的文件拖拽事件（注意：不是 HTML5 drag-and-drop，Tauri 原生拦截了拖拽）：
 *   - tauri://drag-enter  — 文件拖入窗口，payload: { paths: string[], position: {x, y} }
 *   - tauri://drag-over   — 文件悬停，payload: { position: {x, y} }（paths 为 null）
 *   - tauri://drag-drop   — 文件放下，payload: { paths: string[], position: {x, y} }
 *   - tauri://drag-leave  — 拖拽离开，payload: {}
 *
 * 使用方式：
 *   useFileDrop((paths) => { ... }, enabled)
 *
 * 优先命中指针下可见的局部区域，否则交给最后注册的窗口级消费者（如弹窗覆盖 SFTP）。
 */

import { useEffect, useRef, useState, type RefObject } from 'react';
import { subscribeTauriEvent, type Unsubscribe } from '@/lib/tauriEvent';

export type DropPosition = { x: number; y: number };
type DropHandler = (paths: string[], position?: DropPosition) => void;

type DropTarget = { region?: RefObject<HTMLElement> };
const handlerStack: DropTarget[] = [];

function activeTarget(position?: DropPosition): DropTarget | undefined {
  let fallback: DropTarget | undefined;
  const hit = position && handlerStack.some((target) => target.region)
    ? document.elementFromPoint(position.x, position.y) : null;
  for (let i = handlerStack.length - 1; i >= 0; i--) {
    const target = handlerStack[i];
    if (!target.region) fallback ??= target;
    else if (hit && target.region.current?.contains(hit)) return target;
  }
  return fallback;
}

/** Tauri drag-drop 的 position 是物理像素，DOM 用 CSS 像素；统一成 CSS 坐标 */
function toCssPosition(position?: DropPosition): DropPosition | undefined {
  if (!position) return undefined;
  const dpr =
    typeof window !== 'undefined' && window.devicePixelRatio > 0
      ? window.devicePixelRatio
      : 1;
  if (dpr === 1) return position;
  return { x: position.x / dpr, y: position.y / dpr };
}

/**
 * @param onHover 拖拽途中指针位置（CSS 像素）；拖拽结束/离开时给 null。
 * @param region 限制落点到这个元素，未命中时不占用窗口级拖放。
 */
export function useFileDrop(
  handler: DropHandler,
  enabled: boolean,
  onHover?: (position: DropPosition | null) => void,
  region?: RefObject<HTMLElement>,
) {
  const handlerRef = useRef(handler);
  handlerRef.current = handler;
  const hoverRef = useRef(onHover);
  hoverRef.current = onHover;

  const [isDragging, setIsDragging] = useState(false);

  useEffect(() => {
    setIsDragging(false);
    if (!enabled) return;

    const target = { region };
    handlerStack.push(target);
    let hovered = false;
    const leave = () => {
      if (!hovered) return;
      hovered = false;
      setIsDragging(false);
      hoverRef.current?.(null);
    };
    const hover = (payload: { position?: DropPosition }) => {
      const position = toCssPosition(payload?.position);
      if (activeTarget(position) !== target) return leave();
      hovered = true;
      setIsDragging(true);
      hoverRef.current?.(position ?? null);
    };

    // 用事件订阅原语而非裸 listen：旧实现把 `listenersAttached = true` 写在
    // `await listen` **之前**且不接错误，任何一次注册失败都会留下未捕获 rejection，
    // 并让本进程内的拖拽上传**永久失效**（守卫再也放不开）。
    // subscribeTauriEvent 同步返回取消函数、注册失败只记日志并摘掉空壳通道；
    // 失败后只要有新的挂载（或本实例重挂），同一事件名会重新注册，即可重试。
    const offs: Unsubscribe[] = [
      subscribeTauriEvent<{ paths?: string[]; position?: DropPosition }>(
        'tauri://drag-drop',
        ({ paths, position }) => {
          const point = toCssPosition(position);
          // 事件总线向每个订阅者扇出，只有命中者调用自己的处理器一次。
          const selected = activeTarget(point) === target;
          leave();
          if (selected && paths?.length) handlerRef.current(paths, point);
        },
      ),
      subscribeTauriEvent('tauri://drag-enter', hover),
      subscribeTauriEvent('tauri://drag-over', hover),
      subscribeTauriEvent('tauri://drag-leave', leave),
    ];

    return () => {
      for (const off of offs) off();
      const idx = handlerStack.lastIndexOf(target);
      if (idx >= 0) handlerStack.splice(idx, 1);
    };
  }, [enabled, region]);

  return { isDragging };
}
