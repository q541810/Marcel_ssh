// @vitest-environment jsdom
import { act, useState, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiPresentation } from '@/lib/pluginUi';
import ApprovalDialog from '@/components/agent/ApprovalDialog';
import Select from '@/components/ui/Select';
import DesktopPluginShell from './DesktopPluginShell';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root;
let trigger: HTMLButtonElement;
const onClose = vi.fn();
const onClosing = vi.fn();

beforeEach(() => {
  const host = document.createElement('div');
  trigger = document.createElement('button');
  document.body.append(trigger, host);
  root = createRoot(host);
  trigger.focus();
});

afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

function Fixture({ presentation, children }: { presentation: UiPresentation; children: ReactNode }) {
  const [open, setOpen] = useState(true);
  if (!open) return null;
  return (
    <DesktopPluginShell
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
    </DesktopPluginShell>
  );
}

function mount(presentation: UiPresentation, children: ReactNode = <input />) {
  act(() => root.render(<Fixture presentation={presentation}>{children}</Fixture>));
  return document.querySelector<HTMLElement>('[data-plugin-ui-shell="true"] [role="dialog"]')!;
}

function key(node: EventTarget, name: string, extra?: KeyboardEventInit) {
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: name, ...extra });
  act(() => { node.dispatchEvent(event); });
  return event;
}

describe('插件工作台桌面外壳', () => {
  it.each(['dialog', 'panel', 'page', 'float'] as const)('%s 保留来源、Esc 立即取消，待收回后恢复焦点', (presentation) => {
    const pane = mount(presentation);
    const modal = presentation === 'dialog' || presentation === 'page';
    expect(document.activeElement).toBe(pane);
    expect(pane.getAttribute('aria-label')).toBe('配额查询 · 本机插件 本站服务');
    expect(pane.hasAttribute('aria-modal')).toBe(modal);
    expect(pane.parentElement!.classList.contains('pointer-events-none')).toBe(!modal);
    key(pane, 'Escape', { isComposing: true });
    expect(onClosing).not.toHaveBeenCalled();
    key(pane, 'Escape');
    key(pane, 'Escape', { repeat: true });
    expect(onClosing).toHaveBeenCalledTimes(1);
    // jsdom 没有 AnimationEvent，直接触发 React 绑定的动画回调。
    act(() => Simulate.animationEnd(pane.querySelector('input')!));
    expect(onClose).not.toHaveBeenCalled();
    act(() => Simulate.animationEnd(pane));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });

  it('插件选项先收起，再收起页面，Enter 不会传到背景审批', () => {
    const pane = mount('dialog', (
      <Select options={[{ value: 'a', label: '工作' }]} value="a" onChange={vi.fn()} />
    ));
    const select = pane.querySelector('button[aria-haspopup]')!;
    const approve = vi.fn();
    const scroll = HTMLElement.prototype.scrollIntoView;
    HTMLElement.prototype.scrollIntoView = vi.fn();
    document.addEventListener('keydown', approve);
    try {
      key(select, 'Enter');
      expect(approve).not.toHaveBeenCalled();
      expect(select.getAttribute('aria-expanded')).toBe('true');
      key(select, 'Escape');
      expect(select.getAttribute('aria-expanded')).toBe('false');
      expect(onClosing).not.toHaveBeenCalled();
      key(select, 'Escape');
      expect(onClosing).toHaveBeenCalledTimes(1);
    } finally {
      HTMLElement.prototype.scrollIntoView = scroll;
      document.removeEventListener('keydown', approve);
    }
  });

  it('Tab 焦点循环包括网页，接住从 iframe 跳回宿主的 Tab', () => {
    const pane = mount('page', <iframe title="内容" />);
    const close = pane.querySelector('button')!;
    key(close, 'Tab', { shiftKey: true });
    expect(document.activeElement).toBe(pane.querySelector('iframe'));
    act(() => pane.querySelector<HTMLElement>('[data-focus-end]')!.focus());
    expect(document.activeElement).toBe(close);
  });

  it('后台收到待审批命令，插件表单 Enter 和 Esc 均不应处理审批', () => {
    const approve = vi.fn();
    const dismiss = vi.fn();
    vi.useFakeTimers();
    try {
      const harness = (waiting: boolean) => (
        <>
          {waiting && (
            <ApprovalDialog
              open
              toolCall={{ id: 'other', name: 'bash', arguments: { command: 'pwd' }, disposition: 'ForceApproval' }}
              onApprove={approve}
              onReject={dismiss}
              onClose={dismiss}
              onMinimize={dismiss}
            />
          )}
          <Fixture presentation="dialog"><input /></Fixture>
        </>
      );
      act(() => root.render(harness(false)));
      const input = document.querySelector<HTMLInputElement>('[data-plugin-ui-shell] input')!;
      act(() => input.focus());
      act(() => root.render(harness(true)));
      // 越过真实弹窗的 300 ms 防误触冷却。
      act(() => { vi.advanceTimersByTime(1000); });
      expect(key(input, 'Enter').defaultPrevented).toBe(false);
      key(input, 'Escape');
      expect(onClosing).toHaveBeenCalledTimes(1);
      act(() => { vi.advanceTimersByTime(450); });
      expect(onClose).toHaveBeenCalledTimes(1);
      expect(approve).not.toHaveBeenCalled();
      expect(dismiss).not.toHaveBeenCalled();
      expect(document.activeElement).toBe(trigger);
      key(trigger, 'Enter');
      expect(approve).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(['panel', 'float'] as const)('离开 %s 后终端继续接收 Esc，关闭浮层不抢回焦点', (presentation) => {
    const pane = mount(presentation);
    act(() => trigger.focus());
    expect(key(trigger, 'Escape').defaultPrevented).toBe(false);
    expect(onClosing).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(trigger);
    act(() => root.render(null));
    expect(document.activeElement).toBe(trigger);
    expect(pane.isConnected).toBe(false);
  });

  it('浮窗和侧边栏交替置前时保留表单状态，Esc 只交给最上层', () => {
    const closePanel = vi.fn();
    const closeFloat = vi.fn();
    function Workspace() {
      const [front, activate] = useState<'panel' | 'float'>('float');
      return (
        <>
          {(['panel', 'float'] as const).map((type) => (
            <DesktopPluginShell
              key={type}
              title={type}
              pluginName="工作台"
              presentation={type}
              onActivate={() => activate(type)}
              front={front === type}
              onClosing={type === 'panel' ? closePanel : closeFloat}
              onClose={vi.fn()}
            >
              <input aria-label={type} />
            </DesktopPluginShell>
          ))}
        </>
      );
    }
    act(() => root.render(<Workspace />));
    const panel = document.querySelector<HTMLInputElement>('[aria-label="panel"]')!;
    const floating = document.querySelector<HTMLInputElement>('[aria-label="float"]')!;
    const front = () => document.querySelector('[data-plugin-ui-front="true"]');
    expect(front()?.contains(floating)).toBe(true);
    act(() => floating.focus());
    floating.value = '尚未提交';
    act(() => { panel.dispatchEvent(new Event('pointerdown', { bubbles: true })); });
    expect(front()?.contains(panel)).toBe(true);
    expect(panel.closest('.z-50')).not.toBeNull();
    act(() => floating.focus());
    expect(front()?.contains(floating)).toBe(true);
    expect(floating.value).toBe('尚未提交');
    expect(document.activeElement).toBe(floating);
    key(floating, 'Escape');
    expect(closeFloat).toHaveBeenCalledTimes(1);
    expect(closePanel).not.toHaveBeenCalled();
  });

  it('按钮开始运行后浏览器把焦点移到 body，浮窗收回焦点避免回车误入后台', async () => {
    const panel = mount('float');
    const input = panel.querySelector('input')!;
    act(() => input.focus());
    await act(async () => {
      // jsdom 不会像 Chromium 那样在 disabled 置位时主动 blur。
      input.blur();
      input.disabled = true;
      input.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    });
    expect(document.activeElement).toBe(panel);
    key(panel, 'Escape');
    expect(onClosing).toHaveBeenCalledTimes(1);
  });

  it('浮窗保留抓取偏移并限于工作区，取消和窗口缩小时不丢失关闭按钮', () => {
    let resized = () => {};
    vi.stubGlobal('ResizeObserver', class {
      constructor(callback: () => void) { resized = callback; }
      observe() {}
      disconnect() {}
    });
    const pane = mount('float');
    const frame = pane.parentElement!;
    Object.defineProperties(frame, {
      clientWidth: { configurable: true, value: 840 },
      clientHeight: { configurable: true, value: 640 },
    });
    Object.defineProperties(pane, { offsetWidth: { value: 300 }, offsetHeight: { value: 200 } });
    resized();
    const grip = pane.querySelector<HTMLElement>('[aria-label="使用方向键移动浮窗"]')!;
    const handle = grip.parentElement!;
    const capture = vi.fn();
    handle.setPointerCapture = capture;
    const send = (type: string, x: number, y: number) => {
      const event = new MouseEvent(type, { bubbles: true, clientX: x, clientY: y });
      Object.defineProperty(event, 'pointerId', { value: 1 });
      act(() => { handle.dispatchEvent(event); });
    };
    send('pointerdown', 17, 50);
    expect(capture).toHaveBeenCalledWith(1);
    send('pointermove', 89, 109);
    expect(pane.style.translate).toBe('72px 59px');
    send('pointermove', 1000, 1000);
    expect(pane.style.translate).toBe('540px 440px');
    send('pointercancel', 1000, 1000);
    send('pointermove', 0, 0);
    expect(pane.style.translate).toBe('540px 440px');
    key(grip, 'ArrowLeft');
    expect(pane.style.translate).toBe('524px 440px');
    Object.defineProperty(frame, 'clientWidth', { value: 500 });
    resized();
    expect(pane.style.translate).toBe('200px 440px');
  });
});
