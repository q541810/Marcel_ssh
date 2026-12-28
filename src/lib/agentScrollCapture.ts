import { getBackDiagnostics } from './backHandler';

let nextTarget = 0;
const XIAOMI_IDLE_MS = 1600;
const SESSION_IDLE_MS = 6000;
const restoring = new WeakMap<HTMLElement, number>();

// 写回位置产生的 scroll 在下一帧才派发，外层跟随和列表续载都不能把它当成用户滑动。
export function isAgentCaptureScroll(node: HTMLElement) {
  if (node.hasAttribute('data-agent-capture')) return true;
  const top = restoring.get(node);
  return top !== undefined && Math.abs(node.scrollTop - top) < 1;
}

export interface CaptureAnchor {
  row?: string;
}

declare global {
  interface Window {
    __marcelAgentCapture?: ReturnType<typeof createCapture>;
  }
}

function createCapture(node: HTMLElement, setCapture: (anchor: CaptureAnchor | null) => void) {
  // Android 先搜索，用户可能过了好几秒才点长截图。重新绑定会话后不接受旧搜索结果。
  const target = ++nextTarget;
  let active: {
    id: number;
    start: number;
    anchor?: HTMLElement;
    anchorTop?: number;
    scale: number;
  } | null = null;
  let timeout: number | undefined;
  let disposed = false;

  function search() {
    if (disposed || document.hidden || !node.isConnected || node.clientHeight <= 0 ||
      node.scrollHeight <= node.clientHeight || getBackDiagnostics().stackDepth > 1) return null;
    const rect = node.getBoundingClientRect();
    const scale = window.devicePixelRatio || 1;
    if (rect.width <= 0 || rect.height <= 0) return null;
    // 抽屉、预览、审批等覆盖了对话时不截取其背后的消息。
    if (document.elementFromPoint) {
      for (const y of [0.15, 0.5, 0.85]) {
        const hit = document.elementFromPoint(rect.left + rect.width * 0.25, rect.top + y * rect.height);
        if (!hit || !node.contains(hit)) return null;
      }
    }
    return {
      target, left: Math.ceil(rect.left * scale), right: Math.floor(rect.right * scale),
      top: Math.ceil(rect.top * scale), bottom: Math.floor(rect.bottom * scale),
    };
  }

  // 虚拟列表在滚动期间会修正上方行高。以捕获开始时那一行的位置计算实际位移。
  function delta() {
    if (!active) return 0;
    const { anchor, anchorTop, start } = active;
    if (anchor?.isConnected && anchorTop !== undefined && node.clientHeight > 0) {
      return anchorTop - anchor.getBoundingClientRect().top;
    }
    return node.scrollTop - start;
  }

  function finish() {
    if (!active) return;
    window.clearTimeout(timeout);
    node.removeEventListener('scroll', refresh);
    document.removeEventListener('visibilitychange', finish);
    // WebView 可能把分数像素向下取整。行高没变时直接写回原值，避免多次截图慢慢漂移。
    const restore = node.scrollTop - delta();
    node.scrollTop = Math.abs(restore - active.start) * active.scale < 1 ? active.start : restore;
    if (window.requestAnimationFrame) {
      restoring.set(node, node.scrollTop);
      window.requestAnimationFrame(() => restoring.delete(node));
    }
    active = null;
    delete node.dataset.agentCapture;
    setCapture(null);
  }

  function refresh() {
    if (!active) return;
    window.clearTimeout(timeout);
    timeout = window.setTimeout(finish, active.id === 0 ? XIAOMI_IDLE_MS : SESSION_IDLE_MS);
  }

  function start(expected: number, id: number) {
    if (target !== expected) return null;
    // 厂商先发出分段通知又转入系统标准流程时，沿用同一起点，由有明确结束回调的一方接管。
    if (active?.id === 0 && id > 0) {
      node.removeEventListener('scroll', refresh);
      active.id = id;
      node.dataset.agentCapture = 'android';
      return read(id);
    }
    if (active) return null;
    const bounds = search();
    if (!bounds) return null;
    const top = node.getBoundingClientRect().top;
    const anchor = Array.from(node.querySelectorAll<HTMLElement>('[data-virtual-row-key]')).find(row => {
      const rect = row.getBoundingClientRect();
      return rect.height > 0 && rect.bottom > top && rect.top < top + node.clientHeight;
    });
    active = { id, anchor, anchorTop: anchor?.getBoundingClientRect().top, start: node.scrollTop, scale: window.devicePixelRatio || 1 };
    node.dataset.agentCapture = id ? 'android' : 'xiaomi';
    setCapture({ row: anchor?.dataset.virtualRowKey });
    // 小米旧路径没有成对的开始/结束回调，系统每次滚动时续期，停下后自动还原。
    if (!id) node.addEventListener('scroll', refresh, { passive: true });
    document.addEventListener('visibilitychange', finish);
    refresh();
    return bounds;
  }

  function read(id: number) {
    if (!active || active.id !== id) return null;
    const bounds = search();
    if (!bounds || active.scale !== window.devicePixelRatio) {
      finish();
      return null;
    }
    refresh();
    return { ...bounds, delta: Math.round(delta() * active.scale) };
  }

  return {
    search, start, read,
    move(id: number, from: number, to: number) {
      const frame = read(id);
      if (!frame || !active) return null;
      const height = frame.bottom - frame.top;
      const change = Math.min(0, from - frame.delta) || Math.max(0, to - frame.delta - height);
      if (change) node.scrollTop += change / active.scale;
      return true;
    },
    end(id: number) {
      if (active?.id === id) finish();
    },
    xiaomi() {
      if (active?.id === 0) refresh();
      else if (!active) start(target, 0);
    },
    finishXiaomi() {
      if (active?.id === 0) finish();
    },
    dispose() {
      disposed = true;
      finish();
    },
  };
}

export function installAgentScrollCapture(node: HTMLElement, setCapture: (anchor: CaptureAnchor | null) => void) {
  const api = createCapture(node, setCapture);
  window.__marcelAgentCapture = api;
  return () => {
    if (window.__marcelAgentCapture === api) delete window.__marcelAgentCapture;
    api.dispose();
  };
}
