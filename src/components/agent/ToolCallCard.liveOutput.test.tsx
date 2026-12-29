// @vitest-environment jsdom
/**
 * 执行中实时输出的出入场回归测试。
 *
 * 背景：输出区原先是条件渲染——第一行输出一到，一整块（最高 120px）瞬间顶出来，
 * 命令一结束又靠 `hidden` 瞬间消失，卡片下面的内容上下各跳一次。命令快的时候两次
 * 跳动挨在一起，用户看到的就是「突然弹起来，又突然没了」。
 *
 * 本测试锁定：
 *  1. 快命令（观望时间内就结束）输出区从头到尾不挂载——没有可抽动的东西；
 *  2. 慢命令连续有输出满观望时间后才挂载，且走进场动画类；
 *  3. 命令结束后不当场拔掉：先走退场动画（类名切换、aria-hidden），播完才卸载；
 *  4. 退场期间内容定格在最后一帧实时输出，不会中途换成最终结果文本；
 *  5. 「模型审批中…」同属瞬态块，同样不对快审批闪一下。
 *
 * jsdom 不会自己派发 animationend：卸载的兜底路径（useAnimatedPresence 的超时）和
 * 「动画播完」路径（Simulate.animationEnd）分别覆盖。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import type { AgentMessage } from '@/lib/types';
import { appendOutput, SEGMENT_CHARS } from '@/lib/liveOutputSegments';
import ToolCallCard from '@/components/agent/ToolCallCard';
import { TRANSIENT_REVEAL_DELAY_MS } from '@/components/agent/TransientReveal';
import {
  cleanupStreamState,
  flushLeftoverDeltas,
  handleToolCallDelta,
  handleToolCallStart,
  handleToolOutput,
  handleToolResult,
} from '@/stores/agentStreamHandlers';
import { mockHandler } from '@/stores/streamHandlerMock';
import { storedMessageToAgentMessage } from '@/stores/messageConversion';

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

let container: HTMLDivElement | null = null;
let root: Root | null = null;

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  if (root) {
    act(() => root?.unmount());
    root = null;
  }
  container?.remove();
  container = null;
  vi.useRealTimers();
});

function bash(
  result: string,
  isExecuting: boolean,
  modelApproval?: AgentMessage['modelApproval'],
): AgentMessage {
  return {
    id: 'bash-1',
    role: 'tool',
    content: '',
    timestamp: '2026-01-01T00:00:00Z',
    isExecuting,
    modelApproval,
    toolResult: {
      toolName: 'bash',
      summary: 'bash',
      result,
      success: true,
      blocked: false,
      arguments: { command: 'make build' },
    },
  };
}

function mount(message: AgentMessage): HTMLElement {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => {
    root?.render(<ToolCallCard message={message} />);
  });
  return container;
}

function rerender(message: AgentMessage) {
  act(() => {
    root?.render(<ToolCallCard message={message} />);
  });
}

function advance(ms: number) {
  act(() => {
    vi.advanceTimersByTime(ms);
  });
}

const panel = () => container?.querySelector<HTMLElement>('.transient-reveal') ?? null;

describe('执行中实时输出的出入场', () => {
  it('插件调用按调用 id 显示进度，结束和历史回放以宿主摘要为准，不把 host 参数当作服务器', () => {
    const handler = mockHandler();
    const task = 'plugin-progress';
    const conversation = 'plugin-conversation';
    const name = 'plugin__org_example__lookup__0123456789abcdef';
    const id = 'tool-1';
    const args = { host: '自定义参数', pluginName: '伪造来源' };
    const summary = '插件 词典 / 查词';
    const result = '查询完成';
    const current = () => handler.getMessages(conversation).find((m) => m.toolResult?.toolCallId === id)!;
    try {
      handleToolCallStart(handler, task, conversation, { type: 'toolCallStart', id, name });
      handleToolCallDelta(handler, task, conversation, {
        type: 'toolCallDelta', id, argumentsDelta: JSON.stringify(args),
      });
      handleToolOutput(handler, task, conversation, id, '正在调用插件 词典 / 查词\n');
      handleToolOutput(handler, task, conversation, id, '插件进度 52% · 正在处理\n');
      handleToolOutput(handler, task, conversation, 'other', '另一条进度\n');
      handleToolOutput(handler, task, conversation, id, '插件进度 · 收尾\n');
      flushLeftoverDeltas(task);
      const card = mount(current());
      advance(TRANSIENT_REVEAL_DELAY_MS);
      expect(card.textContent).toContain('插件工具');
      expect(card.textContent).not.toContain(name);
      expect(card.textContent).not.toContain('伪造来源');
      expect(card.querySelector('[title^="目标机器"]')).toBeNull();
      expect(panel()?.querySelector('pre')?.textContent).toBe(
        '正在调用插件 词典 / 查词\n插件进度 52% · 正在处理\n插件进度 · 收尾\n',
      );
      handleToolResult(handler, task, conversation, '', {
        type: 'toolResult', toolName: name, toolCallId: id, arguments: args,
        summary, result, success: true, blocked: false,
      });
      rerender(current());
      act(() => Simulate.animationEnd(panel()!));
      expect(card.textContent).toContain(summary);
      expect(card.textContent).not.toContain('插件进度');
      expect(current().toolResult?.result).toBe(result);
      const replay = storedMessageToAgentMessage({
        id: 'saved', role: 'tool', conversationId: conversation, content: result,
        timestamp: current().timestamp, createdAt: current().timestamp,
        toolCallsJson: JSON.stringify({ id, name, arguments: args, summary, success: true, blocked: false }),
      });
      rerender(replay);
      expect(card.textContent).toContain(summary);
      expect(card.textContent).not.toContain(name);
      expect(card.querySelector('[title^="目标机器"]')).toBeNull();
      rerender({
        ...replay, toolResult: {
          ...replay.toolResult!, summary: name, success: false, blocked: true, result: '用户已拒绝',
        },
      });
      expect(card.textContent).toContain('插件工具');
      expect(card.textContent).not.toContain(name);
      expect(card.querySelector('[title*="plugin__"]')).toBeNull();
      rerender({
        ...replay, role: 'assistant', toolResult: undefined, isExecuting: true,
        toolCall: { id, name, arguments: args, disposition: 'ForceApproval' },
      });
      expect(card.textContent).toContain('插件工具');
      expect(card.textContent).not.toContain(name);
      expect(card.querySelector('[title^="目标机器"]')).toBeNull();
    } finally {
      cleanupStreamState(task);
    }
  });

  it('超长单行在实时展示和结束后展开时都由输出区横滚，保留完整原文', () => {
    const line = 'x'.repeat(SEGMENT_CHARS * 2) + '末尾';
    const card = mount(bash(line, true));
    advance(TRANSIENT_REVEAL_DELAY_MS);

    // jsdom 不做布局。单列 minmax(0, 1fr) 允许动画结束后的网格按卡片宽度收窄。
    function checkOutput() {
      const pre = card.querySelector('pre')!;
      act(() => Simulate.animationEnd(pre.closest('.transient-reveal')!));
      expect(pre.closest('.transient-reveal-settled')).toBeTruthy();
      expect(pre.parentElement?.classList).toContain('grid');
      expect(pre.parentElement?.classList).toContain('grid-cols-1');
      expect(pre.classList).toContain('overflow-x-auto');
      expect(pre.classList).toContain('whitespace-pre');
      expect(pre.textContent).toBe(line);
    }
    checkOutput();
    rerender(bash(line, false));
    act(() => Simulate.animationEnd(panel()!));
    act(() => card.querySelector<HTMLButtonElement>('button[aria-expanded]')!.click());
    checkOutput();
  });

  it('刚好整页时仍显示；追加复用旧页，收起动画保留所有原文', () => {
    const message = bash('', true);
    const first = '中'.repeat(SEGMENT_CHARS - 1) + '\n';
    const output = appendOutput(message.toolResult!, first);
    mount({ ...message, toolResult: { ...message.toolResult!, ...output } });
    advance(TRANSIENT_REVEAL_DELAY_MS);
    const page = panel()?.querySelector('pre span');
    expect(page?.textContent).toBe(first);
    const next = appendOutput(output, '第二页🙂\n'.repeat(15000) + '末行');
    rerender({ ...message, toolResult: { ...message.toolResult!, ...next } });
    expect(panel()?.querySelector('pre span')).toBe(page);
    rerender(bash('最终预览', false));
    expect(panel()?.querySelector('pre')?.textContent).toBe(first + '第二页🙂\n'.repeat(15000) + '末行');
  });

  it('快命令：观望时间内就结束，输出区从头到尾不挂载', () => {
    mount(bash('ok\n', true));
    expect(panel()).toBeNull();

    advance(TRANSIENT_REVEAL_DELAY_MS - 50);
    expect(panel()).toBeNull();

    rerender(bash('ok\n', false));
    advance(TRANSIENT_REVEAL_DELAY_MS * 2);
    expect(panel()).toBeNull();
    expect(container?.textContent).not.toContain('ok');
  });

  it('没有输出就没有输出区，输出来了才开始计观望时间', () => {
    mount(bash('', true));
    advance(TRANSIENT_REVEAL_DELAY_MS * 3);
    expect(panel()).toBeNull();

    rerender(bash('first\n', true));
    expect(panel()).toBeNull();
    advance(TRANSIENT_REVEAL_DELAY_MS);
    expect(panel()?.className).toContain('transient-reveal-enter');
    expect(panel()?.textContent).toContain('first');
  });

  it('慢命令：连续有输出满观望时间后挂载并走进场动画', () => {
    mount(bash('building…\n', true));
    expect(panel()).toBeNull();

    advance(TRANSIENT_REVEAL_DELAY_MS);
    const el = panel();
    expect(el).not.toBeNull();
    expect(el?.className).toContain('transient-reveal-enter');
    expect(el?.getAttribute('aria-hidden')).toBeNull();
    expect(el?.textContent).toContain('building…');
    // 旧写法的残留：结束后靠 hidden 类瞬间拔掉
    expect(container?.querySelector('.hidden')).toBeNull();
  });

  it('命令结束：先走退场动画，播完才卸载，不当场消失', () => {
    mount(bash('step 1\n', true));
    advance(TRANSIENT_REVEAL_DELAY_MS);
    expect(panel()).not.toBeNull();

    rerender(bash('step 1\nstep 2\ndone', false));
    const el = panel();
    expect(el).not.toBeNull();
    expect(el?.className).toContain('transient-reveal-exit');
    expect(el?.getAttribute('aria-hidden')).toBe('true');

    // 动画播完（真实浏览器会派发 animationend；jsdom 里 React 监听的是带前缀的事件名，
    // 手动 dispatchEvent 触达不到，用 Simulate 直接触发 React 的 onAnimationEnd）
    act(() => {
      Simulate.animationEnd(el!);
    });
    expect(panel()).toBeNull();
  });

  it('动画事件没来也会兜底卸载（减少动态效果 / 不可见祖先）', () => {
    mount(bash('step 1\n', true));
    advance(TRANSIENT_REVEAL_DELAY_MS);
    rerender(bash('step 1\ndone', false));
    expect(panel()).not.toBeNull();

    advance(1000);
    expect(panel()).toBeNull();
  });

  it('退场期间内容定格在最后一帧实时输出，不换成最终结果', () => {
    mount(bash('live line\n', true));
    advance(TRANSIENT_REVEAL_DELAY_MS);
    expect(panel()?.textContent).toContain('live line');

    rerender(bash('FINAL SUMMARY: exit code 0', false));
    expect(panel()?.textContent).toContain('live line');
    expect(panel()?.textContent).not.toContain('FINAL SUMMARY');
  });

  it('命令结束后卡片折叠，不再留任何输出', () => {
    mount(bash('x\n', true));
    advance(TRANSIENT_REVEAL_DELAY_MS);
    rerender(bash('x\ndone', false));
    advance(1000);
    expect(panel()).toBeNull();
    expect(container?.querySelector('pre')).toBeNull();
  });
});

describe('「模型审批中…」瞬态行', () => {
  it('快审批不闪；慢审批观望后进场，结束后退场', () => {
    mount(bash('', true, { status: 'checking' }));
    expect(container?.textContent).not.toContain('模型审批中');

    advance(TRANSIENT_REVEAL_DELAY_MS);
    expect(container?.textContent).toContain('模型审批中');
    expect(panel()?.className).toContain('transient-reveal-enter');

    rerender(bash('', true, { status: 'done', decision: 'approve' }));
    expect(panel()?.className).toContain('transient-reveal-exit');
    advance(1000);
    expect(container?.textContent).not.toContain('模型审批中');
  });

  it('审批在观望时间内就完成：从头到尾不出现', () => {
    mount(bash('', true, { status: 'checking' }));
    advance(TRANSIENT_REVEAL_DELAY_MS - 100);
    rerender(bash('', true, { status: 'done', decision: 'approve' }));
    advance(TRANSIENT_REVEAL_DELAY_MS * 2);
    expect(container?.textContent).not.toContain('模型审批中');
    expect(panel()).toBeNull();
  });
});
