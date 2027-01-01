// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import AgentTranscript from './AgentTranscript';
import { PluginUiRuntime } from '@/components/plugins/pluginUiRuntime';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import { useConversationStore } from '@/stores/conversationStore';
import { useTaskStore } from '@/stores/taskStore';
import { AgentPluginContext } from './agentPluginContext';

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
  it.each([false, true])('消息与运行条能重排，隐藏消息时仍保留状态并在报错、断线时恢复原文（手机 %s）', async (mobile) => {
    useTaskStore.setState({ tasks: {
      t: { id: 't', sessionId: 's', conversationId: 'a', status: 'executing', mode: 'agent', prompt: '', createdAt: '' },
    } });
    const draw = async (custom: boolean, enabled = true, current = 'a') => {
      const registry = buildUiRegistry([{
        pluginId: 'example', pluginName: '布局', revision: custom ? 'all' : 'parts',
        contribution: {
          id: 'timeline', label: '状态', slot: 'agent.timeline', mode: 'replace',
          inline: custom ? { kind: 'text', text: '简报 {{context.messages}} {{values.messages}}' }
            : { kind: 'stack', children: [
              { kind: 'native', id: 'status' },
              { kind: 'text', text: '正文开始' },
              { kind: 'native', id: 'messages' },
            ] },
        },
      }], mobile ? 'android' : 'windows');
      const targets = { conversationId: current, input: { key: 'host-private', actions: {} }, message: vi.fn() };
      await act(async () => root.render(
        <PluginUiRuntime.Provider value={{ registry, mobile, show: vi.fn(), reload: vi.fn() }}>
          <AgentPluginContext.Provider value={targets}>
            <AgentTranscript {...props} mobile={mobile} canInteract={enabled} readOnly={!enabled} />
          </AgentPluginContext.Provider>
        </PluginUiRuntime.Provider>,
      ));
    };
    await draw(false);
    expect(host.textContent).toMatch(/任务运行中.*正文开始.*first/);
    const scroller = geometry();
    await userScroll(scroller, 230);
    await draw(true);
    expect(host.textContent).toMatch(/简报.*任务运行中/);
    expect(host.textContent).not.toMatch(/first|host-private/);
    expect(window.__marcelAgentCapture).toBeUndefined();
    await userScroll(scroller, 0);
    await draw(true, true, 'other');
    expect(host.textContent).toContain('first');
    expect(host.textContent).not.toContain('简报');
    expect(scroller.scrollTop).toBe(230);
    await draw(true, false);
    expect(host.textContent).toContain('first');
    expect(host.textContent).not.toContain('简报');
    await draw(true);
    expect(host.textContent).toContain('简报');
    await act(async () => useConversationStore.getState().updateConversationMessages('a', (previous) => [
      ...previous, { id: 'error', role: 'system', content: '发送失败', timestamp: '' },
    ]));
    expect(host.textContent).toMatch(/first.*发送失败/);
    expect(host.textContent).not.toContain('简报');
  });

  it.each([false, true])('插件只能替换就绪的空对话，可查看原始提示，不影响断线和已有消息（手机 %s）', async (mobile) => {
    const registry = buildUiRegistry([{
      pluginId: 'demo', pluginName: '便签', revision: '1',
      contribution: {
        id: 'intro', label: '欢迎页', slot: 'agent.empty', mode: 'replace',
        inline: { kind: 'text', text: '自定义欢迎页' },
      },
    }], mobile ? 'android' : 'windows');
    const draw = async (canInteract: boolean, conversationId = 'empty', visible = true) => {
      await act(async () => root.render(
        <PluginUiRuntime.Provider value={{ registry, mobile, show: vi.fn(), reload: vi.fn() }}>
          <AgentTranscript {...props} mobile={mobile} visible={visible} conversationId={conversationId}
            canInteract={canInteract} emptyState={canInteract ? '暂无消息' : '连接已断开'} />
        </PluginUiRuntime.Provider>,
      ));
    };
    await draw(true);
    expect(host.textContent).toContain('自定义欢迎页');
    expect(host.textContent).not.toContain('暂无消息');
    act(() => host.querySelector<HTMLButtonElement>('[aria-pressed=false]')!.click());
    expect(host.textContent).toContain('暂无消息');
    await draw(true, 'other');
    expect(host.textContent).toContain('自定义欢迎页');
    await draw(false);
    expect(host.textContent).toContain('连接已断开');
    expect(host.textContent).not.toContain('自定义欢迎页');
    await draw(true, 'other', false);
    expect(host.textContent).not.toContain('自定义欢迎页');
    await draw(true, 'a');
    expect(host.textContent).toContain('first');
    expect(host.textContent).not.toContain('自定义欢迎页');
  });
  it('手机长截图只在开始后暂停跟随，结束回到原段落，切换会话后旧请求失效', async () => {
    const show = async (id = 'a', visible = true) => {
      await act(async () => root.render(<AgentTranscript {...props} mobile visible={visible} conversationId={id} />));
    };
    await show();
    const node = geometry();
    vi.spyOn(node, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 60, 390, 200));
    await userScroll(node, 210);
    const api = window.__marcelAgentCapture!;
    const target = api.search()!;
    expect(target).toMatchObject({ top: 60, bottom: 260 });
    expect(node.hasAttribute('data-agent-capture')).toBe(false);
    expect(node.scrollTop).toBe(210);
    await act(async () => {
      api.start(target.target, 1);
      api.move(1, 200, 400);
      node.dispatchEvent(new Event('scroll'));
    });
    expect(node.scrollTop).toBe(410);
    expect(node.dataset.agentCapture).toBe('android');
    await act(async () => messages('a', 'new text'));
    expect(host.textContent).toContain('first');
    await resizeContent();
    expect(node.scrollTop).toBe(410);
    await act(async () => { api.end(1); });
    expect(node.scrollTop).toBe(210);
    expect(node.hasAttribute('data-agent-capture')).toBe(false);
    expect(host.textContent).toContain('new text');
    expect(host.querySelector('[aria-label="回到底部"]')).not.toBeNull();

    await act(async () => { api.start(target.target, 2); });
    await act(async () => messages('b', 'second'));
    await show('b');
    expect(node.hasAttribute('data-agent-capture')).toBe(false);
    expect(host.textContent).toContain('second');
    expect(api.move(2, 0, 100)).toBeNull();
    expect(window.__marcelAgentCapture!.start(target.target, 3)).toBeNull();
    await show('b', false);
    expect(window.__marcelAgentCapture).toBeUndefined();
  });

  it('只从底部上翻 40px 后截图，还原产生的滚动不能让新回复把用户拽回底部', async () => {
    await act(async () => root.render(<AgentTranscript {...props} mobile />));
    const node = geometry();
    vi.spyOn(node, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 60, 390, 200));
    await userScroll(node, 800);
    await userScroll(node, 760);
    expect(host.querySelector('[aria-label="回到底部"]')).not.toBeNull();
    const api = window.__marcelAgentCapture!;
    await act(async () => {
      api.start(api.search()!.target, 3);
      api.move(3, -200, 0);
      node.dispatchEvent(new Event('scroll'));
    });
    await act(async () => { api.end(3); });
    await act(async () => { node.dispatchEvent(new Event('scroll')); });
    expect(host.querySelector('[aria-label="回到底部"]')).not.toBeNull();
    Object.defineProperty(node, 'scrollHeight', { configurable: true, value: 1300 });
    await act(async () => messages('a', 'more'));
    await resizeContent();
    expect(node.scrollTop).toBe(760);
    await userScroll(node, 1100);
    expect(host.querySelector('[aria-label="回到底部"]')).toBeNull();
  });

  it('长截图中途任务完成，等截图结束再移除运行条、显示完整回复', async () => {
    useTaskStore.setState({ tasks: {
      t: { id: 't', sessionId: 's', conversationId: 'a', status: 'executing', mode: 'agent', prompt: '', createdAt: '' },
    } });
    await act(async () => root.render(<AgentTranscript {...props} mobile />));
    const node = geometry();
    vi.spyOn(node, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 60, 390, 200));
    const api = window.__marcelAgentCapture!;
    await act(async () => { api.xiaomi(); });
    await act(async () => {
      useTaskStore.getState().updateTaskStatus('t', 'completed');
      messages('a', 'complete');
    });
    expect(host.textContent).toContain('任务运行中');
    expect(host.textContent).toContain('first');
    await act(async () => { api.finishXiaomi(); });
    expect(host.textContent).not.toContain('任务运行中');
    expect(host.textContent).toContain('complete');
  });

  it('手机普通触摸、滚动和回到底部照常工作，小米连续截图才临时收起浮件', async () => {
    await act(async () => root.render(<AgentTranscript {...props} mobile />));
    const node = geometry();
    vi.spyOn(node, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 60, 390, 200));
    await act(async () => {
      node.dispatchEvent(new Event('touchstart'));
      node.scrollTop = 240;
      node.dispatchEvent(new Event('scroll'));
    });
    expect(node.hasAttribute('data-agent-capture')).toBe(false);
    const api = window.__marcelAgentCapture!;
    await act(async () => {
      api.xiaomi();
      node.scrollTop = 600;
      node.dispatchEvent(new Event('scroll'));
      api.xiaomi();
    });
    expect(node.dataset.agentCapture).toBe('xiaomi');
    await act(async () => { api.finishXiaomi(); });
    expect(node.scrollTop).toBe(240);
    expect(node.hasAttribute('data-agent-capture')).toBe(false);
    const scrollTo = vi.fn();
    node.scrollTo = scrollTo;
    await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="回到底部"]')!.click());
    expect(scrollTo).toHaveBeenCalledWith({ top: 1000, behavior: 'smooth' });
  });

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
