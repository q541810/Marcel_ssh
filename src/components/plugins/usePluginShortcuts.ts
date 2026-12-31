import { useLayoutEffect } from 'react';
import { pluginPlatform, type UiRegistration } from '@/lib/pluginUi';
import { activePluginShortcuts, pluginShortcutKey } from '@/lib/pluginUiShortcuts';

const inputArea = [
  'input', 'textarea', 'select', 'iframe', '[contenteditable]:not([contenteditable="false"])',
  '[role="textbox"]', '[role="combobox"]', '.cm-editor', '.xterm',
].join(',');

// 审批、粘贴确认等独立弹层没有 dialog 角色，焦点也可能仍在下面的页面。
const overlay = [
  '.modal-backdrop-enter', '.modal-backdrop-exit', 'dialog[open]', '[aria-modal="true"]',
  '[role="dialog"]', '[role="alertdialog"]', '[role="menu"]', '[role="listbox"]',
  '[data-plugin-ui-shell]',
].join(',');

/** 桌面只派发打开页面的意图，和点击入口使用相同的宿主校验。 */
export function usePluginShortcuts(
  entries: readonly UiRegistration[],
  open: (entry: UiRegistration) => void,
  enabled: boolean,
) {
  useLayoutEffect(() => {
    if (!enabled || document.documentElement.dataset.marcelPlatform === 'mobile') return;
    const platform = pluginPlatform(false);
    const bindings = activePluginShortcuts(entries, platform);
    if (!bindings.size) return;

    const onKeyDown = (event: KeyboardEvent) => {
      const key = pluginShortcutKey(event, platform);
      const entry = key && bindings.get(key);
      if (!entry) return;
      if (event.composedPath().some((el) => el instanceof Element && el.matches(inputArea)) ||
          document.activeElement?.closest(inputArea) || document.querySelector(overlay)) return;
      event.preventDefault();
      open(entry);
    };
    // 冒泡到 window 才接手。控件和 document 上的宿主快捷键均有优先权。
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [enabled, entries, open]);
}
