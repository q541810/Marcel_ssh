import { useLayoutEffect, useRef, type RefObject } from 'react';

interface Options {
  open: boolean;
  mobile?: boolean;
  /** 仅 SFTP 预览允许在画布上再打开插件页面与选择器。 */
  pluginPreview?: boolean;
  dialogRef: RefObject<HTMLElement>;
  initialFocusRef: RefObject<HTMLElement>;
  onClose: () => void;
}

export function hasOpenPreviewPicker(dialog: HTMLElement) {
  return !!dialog.querySelector('[data-plugin-ui-picker] [aria-haspopup="listbox"][aria-expanded="true"]');
}

/** 图片与文本预览共用焦点约定，关闭手机预览时不重新唤起键盘。 */
export function usePreviewDialogFocus({
  open,
  mobile = false,
  pluginPreview = false,
  dialogRef,
  initialFocusRef,
  onClose,
}: Options) {
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useLayoutEffect(() => {
    if (!open) return;
    const content = dialogRef.current;
    const dialog = content?.closest<HTMLElement>('[role="dialog"]') ?? content;
    if (!dialog) return;
    const originalFocus = document.activeElement;
    const focusable = () =>
      [
        ...dialog.querySelectorAll<HTMLElement>(
          'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex="0"]',
        ),
      ].filter(
        (node) => !node.closest('[hidden], [inert], [aria-hidden="true"]'),
      );
    const focusInside = () => {
      (initialFocusRef.current ?? focusable()[0] ?? dialog).focus({
        preventScroll: true,
      });
    };
    focusInside();

    // 同层级的 portal 后挂载者在上面。已经被预览盖住的浮动页不能接管预览的键盘。
    const pluginLayerAbove = (target: EventTarget | null) => {
      if (!pluginPreview) return false;
      const above = (element: Element) => !!(dialog.compareDocumentPosition(element) & Node.DOCUMENT_POSITION_FOLLOWING);
      for (const shell of document.querySelectorAll('[data-plugin-ui-shell="true"]')) {
        if (!above(shell)) continue;
        // 非模态侧栏、浮窗只在焦点位于插件内时接管键盘。
        if (mobile || shell.querySelector('[aria-modal="true"]') || (target instanceof Node && shell.contains(target))) return true;
      }
      return mobile && !!dialog.querySelector('[data-plugin-ui-picker]') &&
        [...document.querySelectorAll('.mono-phone-sheet [role="radiogroup"]')].some(above);
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' && event.key !== 'Tab') return;
      if (pluginLayerAbove(event.target)) {
        // 手机选择器弹出后焦点仍可能留在预览中的触发按钮。外接键盘与系统返回走同一个栈。
        if (mobile && event.key === 'Escape' && !event.defaultPrevented && !event.isComposing) {
          event.preventDefault();
          event.stopPropagation();
          if (!event.repeat) window.__marcelHandleBack?.();
        }
        return;
      }
      if (pluginPreview && hasOpenPreviewPicker(dialog)) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        onCloseRef.current();
      } else if (event.key === 'Tab') {
        const nodes = focusable();
        const first = nodes[0];
        const last = nodes[nodes.length - 1];
        if (!first || !last) {
          event.preventDefault();
          focusInside();
          return;
        }
        const outside = !dialog.contains(document.activeElement);
        if (event.shiftKey && (document.activeElement === first || outside)) {
          event.preventDefault();
          last.focus();
        } else if (
          !event.shiftKey &&
          (document.activeElement === last || outside)
        ) {
          event.preventDefault();
          first.focus();
        }
      }
    };
    const onFocus = (event: FocusEvent) => {
      if (event.target instanceof Node && !dialog.contains(event.target) && !pluginLayerAbove(event.target))
        focusInside();
    };
    document.addEventListener('keydown', onKeyDown, true);
    document.addEventListener('focusin', onFocus);
    return () => {
      document.removeEventListener('keydown', onKeyDown, true);
      document.removeEventListener('focusin', onFocus);
      if (
        originalFocus instanceof HTMLElement &&
        originalFocus.isConnected &&
        originalFocus !== document.body &&
        (!mobile ||
          (originalFocus.tagName !== 'TEXTAREA' &&
            originalFocus.tagName !== 'INPUT' &&
            !originalFocus.isContentEditable))
      )
        originalFocus.focus({ preventScroll: true });
    };
  }, [open, mobile, pluginPreview, dialogRef, initialFocusRef]);
}
