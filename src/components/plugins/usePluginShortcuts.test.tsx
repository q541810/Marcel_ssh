// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiContribution, UiRegistration } from '@/lib/pluginUi';
import { activePluginShortcuts, formatPluginShortcut, pluginShortcutKey } from '@/lib/pluginUiShortcuts';
import { usePluginShortcuts } from './usePluginShortcuts';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

function command(props: Partial<UiContribution> = {}): UiRegistration {
  return {
    pluginId: 'toolkit', pluginName: '工具箱', revision: 'current',
    contribution: {
      slot: 'app.command', id: 'convert', label: '换算', shortcut: 'Alt+J',
      view: { kind: 'text', text: '换算' }, ...props,
    },
  };
}

describe('插件键帽和键位', () => {
  it('平台、修饰键、数字布局一致', () => {
    expect(formatPluginShortcut('Mod+Shift+Y', 'windows')).toBe('Ctrl+Shift+Y');
    expect(formatPluginShortcut('Mod+Alt+Shift+4', 'macos')).toBe('⌘⌥⇧4');
    const digit = new KeyboardEvent('keydown', { key: '$', code: 'Digit4', shiftKey: true, metaKey: true });
    expect(pluginShortcutKey(digit, 'macos')).toBe('Mod+Shift+4');
    expect(pluginShortcutKey(digit, 'windows')).toBeNull();
    const key = new KeyboardEvent('keydown', { key: 'y', ctrlKey: true, shiftKey: true });
    expect(pluginShortcutKey(key, 'windows')).toBe('Mod+Shift+Y');
    expect(pluginShortcutKey(key, 'macos')).toBeNull();
  });

  it('同键即使三方竞争也无人占用，不同键仍可打开', () => {
    const other = command({ shortcut: 'Alt+K', slot: 'app.workspace' });
    const entries = [command(), command({ id: 'a' }), other, command({ id: 'b' })];
    expect([...activePluginShortcuts(entries, 'windows').values()]).toEqual([other]);
    expect(activePluginShortcuts(entries, 'android').size).toBe(0);
    expect(activePluginShortcuts(entries, 'ios').size).toBe(0);
  });

  it('跳过上下文入口、不可见平台、无页面和宿主保留按键', () => {
    const entries = [
      command({ slot: 'plugin:owner:slot' }), command({ slot: 'agent.tool.after' }),
      command({ key: 'bash' }), command({ platforms: ['android'] }), command({ view: undefined }),
      ...['Shift+E', 'Mod+Alt+F', 'Mod+C', 'Mod+Shift+V', 'Mod+1', 'Mod+W', 'Alt+F']
        .map((shortcut) => command({ shortcut })),
    ];
    for (const entry of entries) expect(activePluginShortcuts([entry], 'windows').size).toBe(0);
    const web = command({ view: undefined, web: { html: '<b>页面</b>' } });
    expect(activePluginShortcuts([...entries, web], 'windows').get('Alt+J')).toBe(web);
  });
});

describe('桌面插件快捷键', () => {
  let root: Root;
  const open = vi.fn();

  function Harness({ entries, enabled = true }: { entries: UiRegistration[]; enabled?: boolean }) {
    usePluginShortcuts(entries, open, enabled);
    return null;
  }

  beforeEach(() => {
    vi.stubEnv('TAURI_ENV_PLATFORM', 'windows');
    open.mockClear();
    root = createRoot(document.body.appendChild(document.createElement('div')));
  });

  afterEach(() => {
    act(() => root.unmount());
    document.body.replaceChildren();
    delete document.documentElement.dataset.marcelPlatform;
    vi.unstubAllEnvs();
  });

  function press(target: EventTarget = document.body, options: KeyboardEventInit = {}) {
    const event = new KeyboardEvent('keydown', {
      bubbles: true, cancelable: true, key: 'j', altKey: true, ...options,
    });
    target.dispatchEvent(event);
    return event.defaultPrevented;
  }

  it('每次只打开当前修订的页面，撤销、停用、切到手机后不消费按键', () => {
    const current = command();
    act(() => root.render(<Harness entries={[current]} />));
    expect(press()).toBe(true);
    expect(open).toHaveBeenCalledWith(current);
    const next = { ...current, revision: 'next' };
    act(() => root.render(<Harness entries={[next]} />));
    expect(press()).toBe(true);
    expect(open).toHaveBeenLastCalledWith(next);
    act(() => root.render(<Harness entries={[]} />));
    expect(press()).toBe(false);
    act(() => root.render(<Harness entries={[next]} enabled={false} />));
    expect(press()).toBe(false);
    document.documentElement.dataset.marcelPlatform = 'mobile';
    act(() => root.render(<Harness entries={[next]} />));
    expect(press()).toBe(false);
    expect(open).toHaveBeenCalledTimes(2);
  });

  it('不打断终端、编辑器、输入法、按住连发和宿主已经处理的事件', () => {
    act(() => root.render(<Harness entries={[command()]} />));
    const region = document.body.appendChild(document.createElement('div'));
    region.innerHTML = '<input><textarea></textarea><div class="xterm"><span></span></div>' +
      '<div contenteditable="plaintext-only"><i></i></div><div class="cm-editor"></div>';
    for (const el of region.querySelectorAll('*')) expect(press(el)).toBe(false);
    region.querySelector('textarea')!.focus();
    expect(press()).toBe(false);
    region.querySelector('textarea')!.blur();
    for (const options of [{ repeat: true }, { isComposing: true }, { key: 'Dead', code: 'KeyJ' }]) {
      expect(press(region, options)).toBe(false);
    }
    document.addEventListener('keydown', (event) => event.preventDefault(), { once: true });
    expect(press()).toBe(true);
    expect(open).not.toHaveBeenCalled();
  });

  it('审批和浮层即便没夺取焦点也不被插件抢先打开', () => {
    act(() => root.render(<Harness entries={[command()]} />));
    const holder = document.body.appendChild(document.createElement('div'));
    for (const attr of ['class="modal-backdrop-enter"', 'role="dialog"', 'role="menu"', 'data-plugin-ui-shell']) {
      holder.innerHTML = '<div ' + attr + '></div>';
      expect(press()).toBe(false);
    }
    expect(open).not.toHaveBeenCalled();
    holder.remove();
    expect(press()).toBe(true);
    act(() => root.render(null));
    expect(press()).toBe(false);
    expect(open).toHaveBeenCalledTimes(1);
  });
});
