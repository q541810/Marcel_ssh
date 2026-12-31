// @vitest-environment jsdom
import { act, useState, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { registerBackHandler, resetBackHandlers } from '@/lib/backHandler';
import type { UiPresentation } from '@/lib/pluginUi';
import MobilePluginShell from './MobilePluginShell';
import MobileSelect from './ui/MobileSelect';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root;
const onClosing = vi.fn();
const onClose = vi.fn();
const observers = new Map<Element, () => void>();

beforeEach(() => {
  const host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  vi.stubGlobal('ResizeObserver', class {
    constructor(private callback: () => void) {}
    observe(node: Element) { observers.set(node, this.callback); }
    disconnect() {
      for (const [node, callback] of observers) if (callback === this.callback) observers.delete(node);
    }
  });
});

afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
  resetBackHandlers();
  observers.clear();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

function Fixture({ presentation, children }: { presentation: UiPresentation; children: ReactNode }) {
  const [open, setOpen] = useState(true);
  if (!open) return null;
  return (
    <MobilePluginShell
      title="配额查询"
      pluginName="本站服务"
      presentation={presentation}
      onClosing={onClosing}
      onClose={() => {
        onClose();
        setOpen(false);
      }}
    >
      {children}
    </MobilePluginShell>
  );
}

function mount(presentation: UiPresentation, children: ReactNode = <input />) {
  act(() => root.render(<Fixture presentation={presentation}>{children}</Fixture>));
  return document.querySelector<HTMLElement>('[data-plugin-ui-shell="true"]')!;
}

function finish(node: HTMLElement) {
  act(() => {
    if (node.closest('.mobile-sheet-exit')) {
      node.dispatchEvent(new Event('animationend', { bubbles: true }));
    } else Simulate.animationEnd(node);
  });
}

describe('手机插件页面外壳', () => {
  it.each(['page', 'panel', 'dialog', 'float'] as const)('%s 由原生层接管一次返回，收回完成才卸载', (presentation) => {
    const previous = vi.fn();
    registerBackHandler(previous);
    const shell = mount(presentation);
    const fullscreen = presentation === 'page' || presentation === 'panel';
    const layer = fullscreen ? shell.closest<HTMLElement>('[data-region="mobile-plugin-shell"]')! : shell;
    expect(shell.getAttribute('aria-label')).toBe('配额查询 · 本机插件 本站服务');
    expect(shell.textContent).toContain('本机插件本站服务');
    expect(shell.getAttribute('role')).toBe('dialog');
    expect(layer.getAttribute('style')).toContain('--ime-bottom');
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(onClosing).toHaveBeenCalledTimes(1);
    expect(previous).not.toHaveBeenCalled();
    expect(layer.classList.contains(fullscreen ? 'mobile-fullscreen-exit' : 'mobile-sheet-exit')).toBe(true);
    finish(shell.querySelector('input')!);
    expect(onClose).not.toHaveBeenCalled();
    finish(layer);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(previous).toHaveBeenCalledTimes(1);
    expect(window.__marcelHandleBack?.()).toBe(false);
  });

  it.each(['page', 'dialog'] as const)('%s 由键盘缩小时让焦点输入框回到可见区，原地失效不留返回处理器', (presentation) => {
    const shell = mount(presentation);
    const input = shell.querySelector('input')!;
    input.scrollIntoView = vi.fn();
    input.focus();
    const scroller = [...observers.keys()].find((body) => body.contains(input))!;
    observers.get(scroller)!();
    expect(input.scrollIntoView).toHaveBeenCalledWith({ block: 'nearest' });
    act(() => root.render(null));
    expect(observers.size).toBe(0);
    expect(window.__marcelHandleBack?.()).toBe(false);
    expect(onClosing).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
  });

  it('外接键盘的 Escape 优先收起页内下拉，不会连带关闭工作台', () => {
    const shell = mount('page', (
      <MobileSelect ariaLabel="切换" options={[{ value: 'a', label: '工作' }]} value="a" onChange={vi.fn()} />
    ));
    const trigger = shell.querySelector<HTMLButtonElement>('button[aria-haspopup]')!;
    act(() => trigger.click());
    const option = document.querySelector<HTMLElement>('[role="radio"]')!;
    act(() => {
      option.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true, bubbles: true }));
    });
    expect(option.closest('.mobile-sheet-exit')).not.toBeNull();
    expect(onClosing).not.toHaveBeenCalled();
    const back = shell.querySelector<HTMLButtonElement>('[aria-label="返回"]')!;
    act(() => back.click());
    expect(onClosing).toHaveBeenCalledTimes(1);
    finish(shell.closest<HTMLElement>('[data-region]')!);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(window.__marcelHandleBack?.()).toBe(false);
  });
});
