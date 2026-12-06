// @vitest-environment jsdom
/**
 * 推理卡的行为锁定：
 *  - 思考中默认展开，思考一结束自动收成一行（与工具卡「跑完自动收起」同一节奏）；
 *  - 手动点开/收起优先于自动，且跨重挂不丢（存在列表本地 view cache 里）；
 *  - 协议字段被清空后（live 工具轮）仍能从展示副本出卡片；
 *  - 标题行不放推理摘要（那与展开后的正文是同一段内容，折叠态再念一遍只会重复）。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import type { AgentMessage } from '@/lib/types';
import ReasoningCard from './ReasoningCard';
import {
  MessageViewCacheContext, MessageViewIdContext, type MessageViewCache,
} from '@/hooks/messageViewState';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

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
  vi.useRealTimers();
});

function mount(node: React.ReactNode) {
  act(() => root.render(node));
}

const message = (overrides: Partial<AgentMessage> = {}): AgentMessage => ({
  id: 'm1',
  role: 'assistant',
  content: '',
  timestamp: '2026-01-01T00:00:00Z',
  ...overrides,
});

const toggle = () => container.querySelector<HTMLButtonElement>('button[aria-expanded]')!;
const body = () => container.querySelector<HTMLElement>('.max-h-\\[40vh\\]');

function render(message_: AgentMessage, cache?: MessageViewCache) {
  const node = (
    <MessageViewCacheContext.Provider value={cache ?? new Map()}>
      <MessageViewIdContext.Provider value={message_.id}>
        <ReasoningCard message={message_} />
      </MessageViewIdContext.Provider>
    </MessageViewCacheContext.Provider>
  );
  mount(node);
  return node;
}

describe('ReasoningCard', () => {
  it('expands while the model is still thinking', () => {
    render(message({ isThinking: true, reasoningContent: '先看日志\n再看配置' }));

    expect(container.textContent).toContain('思考中');
    expect(toggle().getAttribute('aria-expanded')).toBe('true');
    expect(body()?.textContent).toBe('先看日志\n再看配置');
  });

  it('collapses to one line when thinking finishes', () => {
    vi.useFakeTimers();
    const node = render(message({ isThinking: true, reasoningContent: '想完了' }));
    expect(toggle().getAttribute('aria-expanded')).toBe('true');

    act(() => root.render(
      <MessageViewCacheContext.Provider value={new Map()}>
        <MessageViewIdContext.Provider value="m1">
          <ReasoningCard message={message({ reasoningContent: '想完了' })} />
        </MessageViewIdContext.Provider>
      </MessageViewCacheContext.Provider>,
    ));

    expect(container.textContent).toContain('已思考');
    expect(toggle().getAttribute('aria-expanded')).toBe('false');
    // 退场动画播完（jsdom 不发 animationend，靠兜底定时器）才真正卸载正文
    act(() => { vi.advanceTimersByTime(600); });
    expect(body()).toBeNull();
    // 收起后标题行只剩「已思考」：不放推理摘要（那与展开后的正文是同一段文字）
    expect(container.textContent).not.toContain('想完了');
    void node;
  });

  it('keeps a manual expansion across thinking completion and remounts', () => {
    const cache: MessageViewCache = new Map();
    const node = (m: AgentMessage) => (
      <MessageViewCacheContext.Provider value={cache}>
        <MessageViewIdContext.Provider value={m.id}>
          <ReasoningCard message={m} />
        </MessageViewIdContext.Provider>
      </MessageViewCacheContext.Provider>
    );
    mount(node(message({ reasoningContent: '想完了' })));
    expect(toggle().getAttribute('aria-expanded')).toBe('false');

    act(() => toggle().click());
    expect(toggle().getAttribute('aria-expanded')).toBe('true');

    // 模拟虚拟列表把这一行滚出视口再滚回来：用户的 choice 还在
    act(() => root.render(<div />));
    mount(node(message({ reasoningContent: '想完了' })));
    expect(toggle().getAttribute('aria-expanded')).toBe('true');
  });

  it('reads the display copy when the protocol field has been retired', () => {
    render(message({ reasoningDisplay: '搬走的思考' }));

    expect(container.textContent).toContain('已思考');
    // 收起态不显示正文；点开才看得到（正文来自展示副本）
    expect(container.textContent).not.toContain('搬走的思考');
    act(() => toggle().click());
    expect(body()?.textContent).toBe('搬走的思考');
  });

  it('keeps the collapsed title row free of a reasoning summary', () => {
    render(message({ reasoningContent: '\n\n  第二行才是正文  \n第三行' }));

    expect(container.textContent).toContain('已思考');
    expect(container.textContent).not.toContain('第二行才是正文');
    act(() => toggle().click());
    expect(body()?.textContent).toContain('第二行才是正文');
  });
});
