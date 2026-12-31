// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiRegistration } from '@/lib/pluginUi';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import { resetBackHandlers } from '@/lib/backHandler';
import NavRail from '@/components/nav/NavRail';
import AppHeader from '@/components/layout/AppHeader';
import MobilePluginBar from '@/mobile/MobilePluginBar';
import MobilePluginFloat from '@/mobile/MobilePluginFloat';
import DesktopPluginFloat from './DesktopPluginFloat';
import { PluginUiRuntime, type PluginPage } from './pluginUiRuntime';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const snapshot: UiRegistration[] = [];
const show = vi.fn<(page: PluginPage) => void>();
const windowDrag = vi.hoisted(() => vi.fn(() => ({ isMaximized: async () => false })));
vi.mock('@/components/HelpModal', () => ({ default: () => null }));
vi.mock('@/components/sftp/TransferQueue', () => ({ default: () => null }));
vi.mock('@/components/layout/MonoWorkspace', () => ({ MonoSwitch: () => null }));
vi.mock('@/components/layout/WindowControls', () => ({ default: () => null }));
vi.mock('@/components/layout/UpdatePill', () => ({ default: () => null }));
vi.mock('@/components/layout/SyncStatusButton', () => ({ default: () => null }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: windowDrag }));
vi.mock('@/stores/updateStore', () => ({
  useUpdateStore: { getState: () => ({ init: async () => undefined }) },
}));

function entry(slot: string, label: string, pluginId = 'example.note') {
  const item: UiRegistration = {
    pluginId,
    pluginName: '便签',
    revision: '1',
    contribution: {
      id: slot, slot, label,
      [slot === 'app.status' ? 'inline' : 'view']: { kind: 'text', text: label },
      shortcut: slot === 'app.command' && pluginId === 'example.note' ? 'Mod+Shift+Y' : undefined,
    },
  };
  snapshot.push(item);
  return item;
}

function runtime(mobile: boolean) {
  return { registry: buildUiRegistry(snapshot, mobile ? 'android' : 'windows'), mobile, show, reload: vi.fn() };
}

describe('应用栏与插件工作台', () => {
  let root: Root;
  let container: HTMLDivElement;
  beforeEach(() => {
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      disconnect() {}
    });
    show.mockClear();
    windowDrag.mockClear();
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    snapshot.length = 0;
    resetBackHandlers();
    vi.unstubAllGlobals();
  });

  function desktop() {
    act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(false)}>
        <AppHeader onToggleSidebar={vi.fn()} onToggleDock={vi.fn()} dockPanel="agent" />
        <NavRail activeId="builtin.sessions" onChange={vi.fn()} />
        <DesktopPluginFloat />
      </PluginUiRuntime.Provider>,
    ));
  }

  function mobile() {
    act(() => root.render(
      <PluginUiRuntime.Provider value={runtime(true)}>
        <MobilePluginBar />
        <MobilePluginFloat />
      </PluginUiRuntime.Provider>,
    ));
  }

  it('无应用级插件时两端不占位，选中文件才有的命令不混入工作台', () => {
    entry('files.menu', '文件预览');
    desktop();
    expect(container.querySelector('[title="插件工作台"]')).toBeNull();
    expect(container.querySelector('.plugin-top-status')).toBeNull();
    mobile();
    expect(container.childElementCount).toBe(0);
  });

  it('同一个包可只为桌面提供命令、只为手机提供悬浮入口', () => {
    entry('app.command', '翻译').contribution.platforms = ['windows'];
    entry('app.floating', '速记').contribution.platforms = ['android'];
    desktop();
    expect(container.querySelector('[title="插件工作台"]')).not.toBeNull();
    expect(container.textContent).not.toContain('速记');
    mobile();
    expect(container.querySelector('[aria-label="插件栏"]')).toBeNull();
    expect(container.textContent).toContain('速记');
  });

  it('桌面侧栏可直接打开插件，状态栏内点按不会拖动窗口', () => {
    const item = entry('app.sidebar', '便签（工作）');
    entry('app.status', '已保存');
    desktop();
    const status = container.querySelector('.plugin-top-status')!;
    expect(status.textContent).toBe('已保存');
    act(() => {
      status.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
      container.querySelector<HTMLButtonElement>('[title^="便签（工作）"]')!.click();
    });
    expect(windowDrag).not.toHaveBeenCalled();
    expect(show).toHaveBeenCalledWith({ entry: item, context: {}, parents: [] });
  });

  it('桌面滚轮可翻到其余状态，不接管长表单的纵向滚动', () => {
    entry('app.status', '用量');
    desktop();
    const status = container.querySelector('.plugin-top-status')!;
    Object.defineProperties(status, {
      scrollWidth: { value: 640 }, clientWidth: { value: 210 },
      scrollHeight: { value: 28, configurable: true }, clientHeight: { value: 28 },
    });
    status.dispatchEvent(new WheelEvent('wheel', { deltaY: 80, bubbles: true }));
    expect(status.scrollLeft).toBe(80);
    Object.defineProperty(status, 'scrollHeight', { value: 80 });
    status.dispatchEvent(new WheelEvent('wheel', { deltaY: 50, bubbles: true }));
    expect(status.scrollLeft).toBe(80);
  });

  it('桌面多个悬浮入口可用键盘选择，选择后焦点回到统一按钮', () => {
    const first = entry('app.floating', '计算');
    entry('app.floating', '图例', 'example.plot');
    desktop();
    const launcher = container.querySelector<HTMLButtonElement>('[aria-label="悬浮插件"]')!;
    act(() => launcher.click());
    expect(launcher.getAttribute('aria-expanded')).toBe('true');
    const search = document.querySelector('input[type=search]')!;
    expect(document.activeElement).toBe(search);
    act(() => {
      search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(show).toHaveBeenCalledWith({ entry: first, context: {}, parents: [] });
    expect(document.activeElement).toBe(launcher);
  });

  it('桌面能按插件标识检索同名命令，输入法选词不会启动插件', () => {
    entry('app.command', '查找');
    const second = entry('app.command', '查找', 'example.more');
    entry('app.workspace', '工作笔记');
    desktop();
    const launcher = container.querySelector<HTMLButtonElement>('[title="插件工作台"]')!;
    act(() => launcher.click());
    const search = document.querySelector<HTMLInputElement>('input[type=search]')!;
    expect(document.activeElement).toBe(search);
    expect(document.querySelector('kbd')?.textContent).toBe('Ctrl+Shift+Y');
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, 'MORE');
      search.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(document.querySelectorAll('[role=dialog] section button')).toHaveLength(1);
    const enter = (isComposing: boolean) => act(() => {
      search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, isComposing }));
    });
    enter(true);
    expect(show).not.toHaveBeenCalled();
    enter(false);
    expect(show).toHaveBeenCalledOnce();
    expect(show).toHaveBeenCalledWith({ entry: second, context: {}, parents: [] });
    expect(document.activeElement).toBe(launcher);
  });

  it('工作台的输入和按钮激活不会把回车传到底层，Escape 可正常退出', () => {
    entry('app.workspace', '笔记');
    desktop();
    const launcher = container.querySelector<HTMLButtonElement>('[title="插件工作台"]')!;
    const received = vi.fn();
    document.addEventListener('keydown', received);
    const press = (target: Element, key: string) => act(() => {
      target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
    });
    try {
      press(launcher, 'Enter');
      act(() => launcher.click());
      const panel = document.querySelector('[data-plugin-ui-workbench]')!;
      const search = panel.querySelector('input')!;
      const item = panel.querySelector('button')!;
      press(search, 'ArrowDown');
      expect(document.activeElement).toBe(item);
      press(item, 'Enter');
      expect(received).not.toHaveBeenCalled();
      press(item, 'Escape');
      expect(launcher.getAttribute('aria-pressed')).toBe('false');
    } finally {
      document.removeEventListener('keydown', received);
    }
  });

  it('手机通过抽屉访问命令，不抢软键盘，返回只关闭一层', () => {
    const item = entry('app.command', '查找');
    entry('app.status', '已保存');
    entry('app.sidebar', '统计');
    mobile();
    expect(container.textContent).toContain('已保存');
    const launcher = container.querySelector('button')!;
    act(() => launcher.click());
    const sheet = document.querySelector('[role=dialog]')!;
    expect(sheet.textContent).toContain('统计');
    expect(sheet.querySelector('kbd')).toBeNull();
    expect(document.activeElement).not.toBe(sheet.querySelector('input'));
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(launcher.getAttribute('aria-expanded')).toBe('false');
    expect(window.__marcelHandleBack?.()).toBe(false);
    act(() => launcher.click());
    act(() => {
      sheet.querySelector('input')!.dispatchEvent(new KeyboardEvent('keydown', {
        key: 'Escape', bubbles: true, cancelable: true,
      }));
    });
    expect(launcher.getAttribute('aria-expanded')).toBe('false');
    act(() => launcher.click());
    act(() => {
      document.querySelector<HTMLButtonElement>('section[aria-label="命令"] button')!.click();
    });
    expect(show).toHaveBeenCalledWith({ entry: item, context: {}, parents: [] });
    expect(launcher.getAttribute('aria-expanded')).toBe('false');
  });

  it('手机撤掉最后一个入口时收起工作台，重新授权不会自动弹出', () => {
    entry('app.workspace', '画板');
    mobile();
    act(() => container.querySelector('button')!.click());
    snapshot.length = 0;
    mobile();
    expect(document.querySelector('[role=dialog]')).toBeNull();
    expect(window.__marcelHandleBack?.()).toBe(false);
    entry('app.workspace', '画板');
    mobile();
    expect(document.querySelector('[role=dialog]')).toBeNull();
  });

  it('手机把多个悬浮入口收成一个按钮，选择工具打开对应页面', () => {
    const item = entry('app.floating', '换算');
    mobile();
    act(() => container.querySelector('button')!.click());
    expect(show).toHaveBeenCalledWith({ entry: item, context: {}, parents: [] });
    show.mockClear();
    const other = entry('app.floating', '词典', 'example.other');
    mobile();
    expect(container.querySelectorAll('button')).toHaveLength(1);
    act(() => container.querySelector('button')!.click());
    expect(show).not.toHaveBeenCalled();
    const buttons = document.querySelectorAll<HTMLButtonElement>('section[aria-label="悬浮入口"] button');
    expect(buttons).toHaveLength(2);
    act(() => buttons[1].click());
    expect(show).toHaveBeenCalledWith({ entry: other, context: {}, parents: [] });
  });

  it('手机拖动悬浮入口受可用区域约束，不会误触打开', () => {
    entry('app.floating', '换算');
    mobile();
    const button = container.querySelector('button')!;
    const thumb = button.parentElement!;
    const track = thumb.parentElement!;
    Object.defineProperty(track, 'clientHeight', { value: 120 });
    button.setPointerCapture = vi.fn();
    function pointer(type: string, clientY: number) {
      const event = new MouseEvent(type, { bubbles: true, clientY });
      Object.assign(event, { isPrimary: true, pointerId: 7 });
      button.dispatchEvent(event);
    }
    act(() => {
      pointer('pointerdown', 400);
      pointer('pointermove', 500);
      pointer('pointerup', 500);
      button.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });
    expect(thumb.style.top).toBe('100%');
    expect(show).not.toHaveBeenCalled();
    act(() => {
      pointer('pointerdown', 460);
      pointer('pointerup', 460);
      button.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });
    expect(show).toHaveBeenCalledOnce();
  });
});
