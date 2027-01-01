import { Fragment, useContext, useLayoutEffect, useState, useSyncExternalStore, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { MobileSurfaceVisible } from '@/mobile/ui/MobileSurfaceVisible';

/** 宿主持有真实组件和固定的 portal 容器。切换布局只改变容器的位置，
 * 避免重建终端、编辑器、虚拟列表，也不把原生节点交给插件脚本。 */
function createTarget() {
  const node = document.createElement('div');
  node.className = 'contents';
  const listeners = new Set<() => void>();
  let previous: HTMLElement | null = null;
  return {
    node,
    attach(anchor: HTMLDivElement | null) {
      if (anchor) {
        anchor.append(node);
        // 同一提交中换了外层包裹，只有原控件仍可见且没有其它控件接管焦点才交还。
        if (previous?.isConnected && document.activeElement === document.body &&
          !previous.closest('[hidden],[inert],[aria-hidden="true"],.xterm') &&
          !document.querySelector('[data-plugin-host-prompt], [role="alertdialog"], [aria-modal="true"]')) {
          previous.focus({ preventScroll: true });
        }
        previous = null;
      } else {
        const focused = document.activeElement;
        if (focused instanceof HTMLElement && node.contains(focused)) {
          previous = focused;
          queueMicrotask(() => { previous = null; });
        }
        node.remove();
      }
      listeners.forEach((notify) => notify());
    },
    subscribe(notify: () => void) {
      listeners.add(notify);
      return () => { listeners.delete(notify); };
    },
    visible: () => !!node.parentElement,
  };
}

type Target = ReturnType<typeof createTarget>;

function MountedPart({ target, children, hidden }: { target: Target; children: ReactNode; hidden: boolean }) {
  const parentVisible = useContext(MobileSurfaceVisible);
  const visible = useSyncExternalStore(target.subscribe, target.visible);
  useLayoutEffect(() => { target.node.hidden = hidden; }, [target, hidden]);
  return createPortal(
    <MobileSurfaceVisible.Provider value={visible && parentVisible && !hidden}>
      {children}
    </MobileSurfaceVisible.Provider>,
    target.node,
  );
}

export type NativeParts = Readonly<Record<string, ReactNode>>;

export function PluginNativeParts({ parts, hidden, children }: {
  parts: NativeParts; hidden: boolean; children: (markers: NativeParts) => ReactNode;
}) {
  const [targets] = useState(() => new Map<string, Target>());
  const markers: Record<string, ReactNode> = Object.create(null);
  const portals = Object.entries(parts).map(([id, content]) => {
    if (typeof document === 'undefined') {
      markers[id] = <Fragment key={id}>{content}</Fragment>;
      return null;
    }
    let target = targets.get(id);
    if (!target) {
      target = createTarget();
      targets.set(id, target);
    }
    markers[id] = <div key={id} className="contents" ref={target.attach} />;
    return <MountedPart key={id} target={target} hidden={hidden}>{content}</MountedPart>;
  });
  return <>{children(markers)}{portals}</>;
}
