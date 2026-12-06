// @vitest-environment jsdom
/**
 * 工具卡展开/收起的高度动画回归测试。
 *
 * 背景：展开区过去是条件渲染——点一下整块正文（diff / 输出 / 详情）瞬间顶出来，
 * 再点一下瞬间拔掉，卡片下面的内容跟着上下跳。现在与推理卡同一套 `Reveal`
 * （高度从 0 长出来 / 收回去），本测试锁定：
 *  1. 收起态不挂载正文（懒渲染没被动画改坏）；
 *  2. 点开立刻挂载并走进场动画类；
 *  3. 再点收起不当场拔掉：退场期间正文仍在，动画播完才卸载。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import type { AgentMessage } from '@/lib/types';
import ToolCallCard from '@/components/agent/ToolCallCard';

vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: (selector?: (s: unknown) => unknown) =>
    selector?.({ settings: {} }) ?? { settings: {} },
}));

vi.mock('@/stores/conversationStore', () => ({
  useConversationStore: (selector?: (s: unknown) => unknown) => {
    const state = { openSubConversation: vi.fn() };
    return selector?.(state) ?? state;
  },
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
vi.stubGlobal('ResizeObserver', ResizeObserverStub);

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const OUTPUT = 'MARKER_TOOL_OUTPUT_5c1a';

const message = (): AgentMessage => ({
  id: 'tool-1',
  role: 'tool',
  content: '',
  timestamp: '2026-01-01T00:00:00Z',
  toolResult: {
    toolName: 'execute_command',
    summary: 'ls',
    result: OUTPUT,
    success: true,
    blocked: false,
    arguments: { command: 'ls' },
  },
});

const toggle = () => container.querySelector<HTMLButtonElement>('button[aria-expanded]')!;
const revealOf = (node: Element) => node.closest('.transient-reveal');

describe('工具卡展开区高度动画', () => {
  it('收起态不挂载正文', () => {
    act(() => root.render(<ToolCallCard message={message()} />));

    expect(container.textContent).not.toContain(OUTPUT);
    expect(container.querySelector('.transient-reveal')).toBeNull();
  });

  it('点开立刻挂载并走进场动画，再点收起走退场、播完才卸载', () => {
    act(() => root.render(<ToolCallCard message={message()} />));

    act(() => toggle().click());
    const body = [...container.querySelectorAll('pre')].find((node) => node.textContent?.includes(OUTPUT));
    expect(body).toBeTruthy();
    expect(revealOf(body!)?.className).toContain('transient-reveal-enter');

    act(() => toggle().click());
    // 退场期间正文还在（不再当场拔掉）
    const exiting = [...container.querySelectorAll('pre')].find((node) => node.textContent?.includes(OUTPUT));
    expect(exiting).toBeTruthy();
    expect(revealOf(exiting!)?.className).toContain('transient-reveal-exit');

    act(() => { Simulate.animationEnd(revealOf(exiting!)!); });
    expect(container.textContent).not.toContain(OUTPUT);
  });

  it('一开始就展开的卡片不播进场动画（用户没做任何事，不该有东西在动）', () => {
    act(() => root.render(<ToolCallCard message={message()} autoExpand />));

    const body = [...container.querySelectorAll('pre')].find((node) => node.textContent?.includes(OUTPUT));
    expect(body).toBeTruthy();
    expect(revealOf(body!)?.className).not.toContain('transient-reveal-enter');
  });
});
