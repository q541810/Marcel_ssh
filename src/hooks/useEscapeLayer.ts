import { useLayoutEffect, useRef } from 'react';

type Layer = { current: (() => void) | null };
const layers: Layer[] = [];

function onKeyDown(event: KeyboardEvent) {
  if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return;
  // 只有栈顶可以处理。强制弹窗也占一层；按住 Esc 不连续关闭下层。
  event.preventDefault();
  event.stopPropagation();
  if (!event.repeat) layers[layers.length - 1]?.current?.();
}

/** Modal 和 Select 都通过 portal 渲染：按打开顺序处理，不依赖焦点或监听器注册次序。 */
export function useEscapeLayer(open: boolean, close: (() => void) | null) {
  const layer = useRef(close);
  useLayoutEffect(() => {
    layer.current = close;
  }, [close]);

  useLayoutEffect(() => {
    if (!open) return;
    layers.push(layer);
    if (layers.length === 1) document.addEventListener('keydown', onKeyDown);
    return () => {
      layers.splice(layers.indexOf(layer), 1);
      if (layers.length === 0) document.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);
}
