// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AgentTranscript from './AgentTranscript';
import { useConversationStore } from '@/stores/conversationStore';
import { useTaskStore } from '@/stores/taskStore';

vi.mock('./AgentMessageList', () => ({
  default: ({ messages }: { messages: { content: string }[] }) => <div>{messages.map((m) => m.content).join('')}</div>,
}));
let root: Root;
let host: HTMLDivElement;
let observers: { callback: ResizeObserverCallback; targets: Element[] }[];
let frames: Map<number, FrameRequestCallback>;
const justSent = createRef<boolean>() as { current: boolean };
const props = {
  canInteract: true, conversationId: 'a', rollbackDisabled: false,
  userJustSentRef: justSent, onRollback: vi.fn(), onCopy: vi.fn(), emptyState: 'empty',
};
async function render(visible = true, conversationId = 'a') {
  await act(async () => root.render(<AgentTranscript {...props} visible={visible} conversationId={conversationId} />));
}
function messages(id: string, text: string) {
  useConversationStore.getState().updateConversationMessages(id, () => [
    { id: 'message', role: 'assistant', content: text, timestamp: '' },
  ]);
}
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  frames = new Map();
  let id = 0;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => { frames.set(++id, callback); return id; });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
  observers = [];
  vi.stubGlobal('ResizeObserver', class {
    private entry: { callback: ResizeObserverCallback; targets: Element[] };
    constructor(callback: ResizeObserverCallback) {
      this.entry = { callback, targets: [] };
      observers.push(this.entry);
    }
    observe(target: Element) { this.entry.targets.push(target); }
    disconnect() {}
  });
  useConversationStore.setState(useConversationStore.getInitialState(), true);
  messages('a', 'first');
  justSent.current = false;
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  useTaskStore.setState(useTaskStore.getInitialState(), true);
  host.remove();
  vi.unstubAllGlobals();
});
function geometry() {
  const node = host.querySelector('.overflow-y-auto') as HTMLDivElement;
  Object.defineProperty(node, 'scrollHeight', { configurable: true, value: 1000 });
  Object.defineProperty(node, 'clientHeight', { configurable: true, value: 200 });
  return node;
}
async function userScroll(node: HTMLElement, top: number) {
  await act(async () => {
    node.dispatchEvent(new Event('wheel'));
    node.scrollTop = top;
    node.dispatchEvent(new Event('scroll'));
  });
}
async function resizeContent() {
  await act(async () => {
    // 只驱动观察滚动容器的那个 ResizeObserver：玛瑟尔活动区等子组件也各建一个，
    // 拿「最后一个创建的」会被它们抢走，消息区跟随就测不到了。
    const node = host.querySelector('.overflow-y-auto');
    const owner = observers.find((item) => node && item.targets.includes(node));
    owner?.callback([], {} as ResizeObserver);
    const callbacks = [...frames.values()];
    frames.clear();
    callbacks.forEach((cb) => cb(0));
  });
}
describe('transcript follow ownership', () => {
  it('断开时只有明确绑定的只读会话保留消息，未绑定时仍显示空状态', async () => {
    await act(async () =>
      root.render(<AgentTranscript {...props} canInteract={false} mobile readOnly />),
    );
    expect(host.textContent).toContain('first');
    expect(host.textContent).not.toContain('empty');
    await act(async () =>
      root.render(
        <AgentTranscript {...props} canInteract={false} mobile readOnly conversationId={null} />,
      ),
    );
    expect(host.textContent).toContain('empty');
    await act(async () => root.render(<AgentTranscript {...props} canInteract={false} />));
    expect(host.textContent).not.toContain('first');
  });

  // 「思考时往上滑会打架」的回归。旧实现两处坏：
  //  1. 滚轮刚下去、浏览器还没滚（没有 scroll 事件）时新内容先到 → 判成「在底部」→
  //     写回 scrollHeight，用户的滚动被吃掉、滚轮动画被掐死；
  //  2. 那次程序化贴底顺手把「用户在滚」标记清成假 → 之后用户真的滚上去了也不认账，
  //     永远判成在底部，每来一段内容就把视口拽回去。
  it('滚轮刚上滑、新内容先到：不被拽回，且用户意图不被程序化贴底抹掉', async () => {
    await render();
    const node = geometry();
    await act(async () => messages('a', 'grown'));
    expect(node.scrollTop).toBe(1000);

    // 手势开始：浏览器还没把这次滚动落到 scrollTop，也没有 scroll 事件。
    await act(async () => { node.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 })); });
    Object.defineProperty(node, 'scrollHeight', { configurable: true, value: 1400 });
    await act(async () => messages('a', 'streaming'));
    expect(node.scrollTop).toBe(1000);

    // 用户的滚动真的落下来了：此后新内容不许再把视口拽回去。
    await act(async () => {
      node.scrollTop = 700;
      node.dispatchEvent(new Event('scroll'));
    });
    await act(async () => messages('a', 'more'));
    await resizeContent();
    expect(node.scrollTop).toBe(700);
    expect(host.querySelector('[aria-label="回到底部"]')).not.toBeNull();

    // 自己滑回底部：跟随恢复。
    await act(async () => {
      node.scrollTop = 1200;
      node.dispatchEvent(new Event('scroll'));
    });
    await resizeContent();
    expect(node.scrollTop).toBe(1400);
  });

  it('follows large stream/async layout growth, but leaves a reader alone', async () => {
    await render();
    const node = geometry();
    await act(async () => messages('a', 'grown'));
    expect(node.scrollTop).toBe(1000);
    await userScroll(node, 20);
    await act(async () => messages('a', 'more'));
    await resizeContent();
    expect(node.scrollTop).toBe(20);
    expect(host.querySelector('[aria-label="回到底部"]')).not.toBeNull();
    await userScroll(node, 800);
    await resizeContent();
    expect(node.scrollTop).toBe(1000);
  });
  it('preserves a reader while hidden and ignores geometry resets from hiding', async () => {
    await render();
    const node = geometry();
    await userScroll(node, 20);
    await render(false);
    await act(async () => messages('a', 'hidden update'));
    expect(host.textContent).not.toContain('hidden update');
    await render(true);
    expect(host.textContent).toContain('hidden update');
    expect(node.scrollTop).toBe(20);
    await userScroll(node, 800);
    await render(false);
    await userScroll(node, 0);
    await render(true);
    expect(node.scrollTop).toBe(1000);
  });
  it('隐藏时停止更新运行条，回来直接显示最新计数或已完成状态，不打断阅读', async () => {
    useTaskStore.setState({
      tasks: {
        t: { id: 't', sessionId: 's', conversationId: 'a', status: 'executing', mode: 'agent', prompt: '', createdAt: '' },
      },
      taskOutputByConversation: { a: { base: 0, settled: 0, live: 12 } },
    });
    await render();
    const node = geometry();
    const count = () => host.querySelector('.rolling-text')?.getAttribute('aria-label');
    expect(count()).toBe('12');
    await userScroll(node, 20);
    await render(false);
    await act(async () => useTaskStore.getState().recordOutputTokens('a', 25));
    expect(host.textContent).not.toContain('任务运行中');
    await render(true);
    expect(count()).toBe('37');
    expect(host.querySelector('.rolling-in, .rolling-out')).toBeNull();
    expect(node.scrollTop).toBe(20);

    await render(false);
    await act(async () => useTaskStore.getState().updateTaskStatus('t', 'completed'));
    await render(true);
    expect(host.textContent).not.toContain('任务运行中');
    expect(node.scrollTop).toBe(20);
  });
  it('pins on conversation changes and explicit sends, without clearing unloaded data', async () => {
    await render();
    const node = geometry();
    await userScroll(node, 20);
    justSent.current = true;
    await act(async () => messages('a', 'sent'));
    expect(node.scrollTop).toBe(1000);
    expect(justSent.current).toBe(false);
    await userScroll(node, 20);
    await act(async () => messages('b', 'other'));
    await render(true, 'b');
    expect(node.scrollTop).toBe(1000);
    const before = useConversationStore.getState();
    await render(true, 'unloaded');
    expect(host.textContent).toBe('empty');
    expect(useConversationStore.getState()).toBe(before);
  });
});
