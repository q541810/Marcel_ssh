// @vitest-environment jsdom
import { act, createRef, Profiler } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentMessage } from '@/lib/types';
import * as localPlugins from '@/lib/localPlugins';
import type { UiRegistration } from '@/lib/pluginUi';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import { PluginUiRuntime } from '@/components/plugins/pluginUiRuntime';
import { useConversationHistoryStore } from '@/stores/conversationHistoryManager';
import { useConversationStore } from '@/stores/conversationStore';
import { requestToolCallJump, useMessageJumpStore } from '@/stores/messageJumpStore';
import { useTaskStore } from '@/stores/taskStore';
import { useTurnFoldStore } from '@/stores/turnFoldStore';
import { setForcedPlatform } from '@/platform';
import AgentMessageList, { type AgentMessageListHandle } from './AgentMessageList';
import AgentTranscript from './AgentTranscript';
import { AgentPluginContext } from './agentPluginContext';

vi.mock('./AgentMessage', () => ({
  default: ({ message }: { message: AgentMessage }) => <p>{message.content}</p>,
}));
vi.mock('./HtmlVisualization', () => ({
  default: () => <iframe title="retained-chart" />,
}));
vi.mock('./MobileHtmlVisualization', () => ({
  default: () => <iframe title="retained-chart" />,
}));
vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: (selector: (s: unknown) => unknown) =>
    selector({ settings: { foldCompletedTurns: false } }),
}));

let host: HTMLDivElement;
let viewport: HTMLDivElement;
let root: Root;
let data: AgentMessage[];
let originalScrollTo: typeof HTMLElement.prototype.scrollTo;
let originalScrollBy: typeof HTMLElement.prototype.scrollBy;
const handle = createRef<AgentMessageListHandle>();
let itemHeight = 120;
let heights: Map<string, number>;
class ResizeMock {
  static all = new Set<ResizeMock>();
  elements = new Set<Element>();
  constructor(readonly callback: ResizeObserverCallback) { ResizeMock.all.add(this); }
  observe = (element: Element) => { this.elements.add(element); };
  unobserve = (element: Element) => { this.elements.delete(element); };
  disconnect = () => { this.elements.clear(); ResizeMock.all.delete(this); };
}
const collectionHeight = (node: HTMLElement): number | undefined => {
  const collection = node.matches('[data-virtual-row-collection]') ? node
    : node.querySelector<HTMLElement>(':scope > [data-virtual-row-collection]');
  if (!collection) return;
  return Array.from(collection.children).reduce((sum, child) => sum
    + (heights.get(child.querySelector<HTMLElement>('[data-message-id]')?.dataset.messageId ?? '') ?? itemHeight), 0);
};
const dimensions = (node: HTMLElement): { width: number; height: number } => ({
  width: 600,
  height: node === viewport ? 600
    : collectionHeight(node) !== undefined ? collectionHeight(node)!
    : node.querySelector(':scope > [data-virtual-row-hidden="true"]') ? 0
    : node.querySelector(':scope > [data-virtual-row-key]')
      ? heights.get(node.querySelector<HTMLElement>('[data-message-id]')?.dataset.messageId ?? '') ?? itemHeight
    : Number.parseFloat(node.style.height) || 0,
});
function fixture(count: number): AgentMessage[] {
  // One large unfinished turn must itself be virtualized, not a single huge row.
  return Array.from({ length: count }, (_, i) => ({
    id: `m${i}`, role: i === 0 ? 'user' : 'assistant', content: `text-${i}`, timestamp: '',
  }));
}
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  heights = new Map();
  itemHeight = 120;
  vi.stubGlobal('ResizeObserver', ResizeMock);
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
  vi.stubGlobal('cancelAnimationFrame', clearTimeout);
  vi.stubGlobal('IntersectionObserver', class { observe() {} disconnect() {} });
  vi.spyOn(HTMLElement.prototype, 'offsetParent', 'get').mockImplementation(function (this: HTMLElement) {
    return this.isConnected ? this.parentElement : null;
  });
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (this: HTMLElement) {
    return dimensions(this).height;
  });
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockImplementation(function (this: HTMLElement) {
    if (this !== viewport) return dimensions(this).height;
    return Number.parseFloat(this.querySelector<HTMLElement>('[style*="contain: size"]')?.style.height ?? '') || 600;
  });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    const { width, height } = dimensions(this);
    // 跳转对齐计算只读取消息元素的坐标。它的定位 top 在外层虚拟项上。
    const positioned = this.hasAttribute('data-message-id')
      ? this.closest<HTMLElement>('[style*="position: absolute"]') ?? this
      : this;
    const top = this === viewport ? 0 : (Number.parseFloat(positioned.style.top) || 0) - viewport.scrollTop;
    return { x: 0, y: top, top, left: 0, width, height, bottom: top + height, right: width, toJSON() {} };
  });
  const scrollOffsets = new WeakMap<Element, number>();
  vi.spyOn(Element.prototype, 'scrollTop', 'get').mockImplementation(function (this: Element) {
    return scrollOffsets.get(this) ?? 0;
  });
  vi.spyOn(Element.prototype, 'scrollTop', 'set').mockImplementation(function (this: Element, value: number) {
    const next = Math.max(0, Math.min(value, this.scrollHeight - this.clientHeight));
    if (next === (scrollOffsets.get(this) ?? 0)) return;
    scrollOffsets.set(this, next);
    queueMicrotask(() => { if (this.isConnected) this.dispatchEvent(new Event('scroll')); });
  });
  originalScrollTo = HTMLElement.prototype.scrollTo;
  originalScrollBy = HTMLElement.prototype.scrollBy;
  HTMLElement.prototype.scrollTo = function (options: ScrollToOptions | number = {}, y?: number) {
    this.scrollTop = Math.max(0, Math.min(this.scrollHeight - this.clientHeight,
      typeof options === 'number' ? y ?? 0 : options.top ?? this.scrollTop));
  };
  HTMLElement.prototype.scrollBy = function (options: ScrollToOptions | number = {}, y?: number) {
    this.scrollTo({ top: this.scrollTop + (typeof options === 'number' ? y ?? 0 : options.top ?? 0) });
  };
  useConversationStore.setState(useConversationStore.getInitialState(), true);
  useTaskStore.setState(useTaskStore.getInitialState(), true);
  useTurnFoldStore.setState({ expanded: {} });
  host = document.createElement('div');
  viewport = document.createElement('div');
  viewport.className = 'overflow-y-auto';
  host.append(viewport);
  document.body.append(host);
  root = createRoot(viewport);
  data = fixture(10000);
});
afterEach(async () => {
  await act(async () => root.unmount());
  useMessageJumpStore.setState({ request: null });
  setForcedPlatform(null);
  host.remove();
  vi.restoreAllMocks();
  HTMLElement.prototype.scrollTo = originalScrollTo;
  HTMLElement.prototype.scrollBy = originalScrollBy;
  vi.unstubAllGlobals();
  ResizeMock.all.clear();
});
async function settle() {
  for (let pass = 0; pass < 8; pass++) {
    await act(async () => {
      for (const observer of [...ResizeMock.all]) {
        observer.callback([...observer.elements].filter((node) => node.isConnected).map((target) => ({
          target, contentRect: (target as HTMLElement).getBoundingClientRect(),
        })) as ResizeObserverEntry[], observer as unknown as ResizeObserver);
      }
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}
async function render(extra: Partial<Parameters<typeof AgentMessageList>[0]> = {}) {
  await act(async () => root.render(
    <AgentMessageList messages={data} conversationId="test" listRef={handle} {...extra} />,
  ));
  await settle();
}
async function scroll(top: number) {
  await act(async () => {
    viewport.dispatchEvent(new Event('wheel'));
    viewport.scrollTo({ top });
  });
  await settle();
}
function renderedIds() {
  return [...viewport.querySelectorAll<HTMLElement>('[data-message-id]')].map((el) => el.dataset.messageId);
}

// 真实 virtualizer + 10,000 行夹具，单个用例在 CI 的 Windows 机器上会逼近 vitest 默认的 5 秒上限
// （同一文件在 CI 上整体约 19 秒，本地只要 1/4）。超时一旦触发，用例的残余异步会串进下一个用例，
// 报出的 scrollTop 空指针是这个连锁结果，所以这里整组放宽超时，而不是逐个用例碰运气。
describe('real virtualizer integration', { timeout: 20_000 }, () => {
  it('手机切到其他页面保留消息的 iframe 和交互，暂停时清空含宿主读取权限的表单', async () => {
    data = fixture(8);
    data[6] = {
      ...data[6], role: 'tool', content: '',
      toolResult: { toolName: 'render_html', result: '', summary: 'chart', success: true, blocked: false },
    };
    useConversationStore.setState({ messages: { test: data }, activeConversationId: 'test' });
    const registry = buildUiRegistry([{
      pluginId: 'layout', pluginName: '扩展', revision: 'one', hostOperations: ['draft.read'],
      contribution: { id: 'timeline', slot: 'agent.timeline', mode: 'wrap', label: '增强',
        inline: { kind: 'stack', children: [
          { kind: 'input', id: 'text', label: '临时字段' },
          { kind: 'host', operation: 'draft.read', label: '取草稿', field: 'text' },
          { kind: 'content' },
        ] } },
    }], 'android');
    async function draw(visible: boolean) {
      const targets = { input: { key: 'session', actions: {}, signal: new AbortController().signal },
        conversationId: 'test', message: vi.fn() };
      await act(async () => root.render(
        <PluginUiRuntime.Provider value={{ registry, mobile: true, show: vi.fn(), reload: vi.fn() }}>
          <AgentPluginContext.Provider value={visible ? targets : undefined}>
            <AgentTranscript mobile visible={visible} retainedLayout="same-page" canInteract conversationId="test"
              rollbackDisabled={false} userJustSentRef={{ current: false }} onCopy={vi.fn()} onRollback={vi.fn()} emptyState={null} />
          </AgentPluginContext.Provider>
        </PluginUiRuntime.Provider>,
      ));
      viewport = host.querySelector<HTMLDivElement>('.overflow-y-auto .overflow-y-auto')!;
      await settle();
    }
    await draw(true);
    const frame = viewport.querySelector('iframe')!;
    const page = frame.contentDocument!;
    page.body.textContent = '已填内容';
    const field = viewport.querySelector<HTMLInputElement>('input[aria-label="临时字段"]')!;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, '私密文字');
      field.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(field.value).toBe('私密文字');
    await draw(false);
    expect(field.disabled).toBe(true);
    expect(field.value).toBe('');
    await draw(true);
    expect(viewport.querySelector('iframe')).toBe(frame);
    expect(frame.contentDocument).toBe(page);
    expect(frame.contentDocument?.body.textContent).toBe('已填内容');
    expect(field.value).toBe('');
    expect(field.disabled).toBe(false);
  });

  it.each([false, true])('替换时间线仍可跳到隐藏的远处工具行，切回后保留原虚拟列表（手机 %s）', async (mobile) => {
    data[5000] = {
      ...data[5000], role: 'tool', content: '',
      toolResult: { toolName: 'bash', toolCallId: 'run', summary: '已执行', result: '私密结果', success: true, blocked: false },
    };
    useConversationStore.setState({ messages: { test: data }, activeConversationId: 'test' });
    const entry: UiRegistration = {
      pluginId: 'layout', pluginName: '简览', revision: 'one',
      contribution: { id: 'timeline', slot: 'agent.timeline', mode: 'replace', label: '任务简览',
        inline: { kind: 'text', text: '自定义内容' } },
    };
    const targets = { input: { key: 'private-key', actions: {} }, conversationId: 'test', message: vi.fn() };
    const draw = async (entries: UiRegistration[]) => {
      const registry = buildUiRegistry(entries, mobile ? 'android' : 'windows');
      await act(async () => root.render(
        <PluginUiRuntime.Provider value={{ registry, mobile, show: vi.fn(), reload: vi.fn() }}>
          <AgentPluginContext.Provider value={targets}>
            <AgentTranscript mobile={mobile} canInteract conversationId="test" rollbackDisabled={false}
              userJustSentRef={{ current: false }} onCopy={vi.fn()} onRollback={vi.fn()} emptyState={null} />
          </AgentPluginContext.Provider>
        </PluginUiRuntime.Provider>,
      ));
      viewport = host.querySelector<HTMLDivElement>('.overflow-y-auto .overflow-y-auto')!;
      await settle();
    };
    await draw([entry]);
    expect(viewport.textContent).toContain('自定义内容');
    expect(viewport.querySelector('[data-agent-message-list]')).toBeNull();
    await act(async () => requestToolCallJump('test', 'run'));
    await settle();
    expect(useMessageJumpStore.getState().request).toBeNull();
    expect(renderedIds()).toContain('m5000');
    expect(renderedIds().length).toBeLessThan(40);
    expect(viewport.textContent).not.toContain('自定义内容');
    const list = viewport.querySelector('[data-agent-message-list]');
    await act(async () => viewport.querySelector<HTMLButtonElement>('[data-plugin-layout-toggle]')!.click());
    expect(viewport.textContent).toContain('自定义内容');
    await draw([]);
    expect(viewport.querySelector('[data-agent-message-list]')).toBe(list);
  });

  // 回归：曾给 Virtualizer 传 ssrCount，virtua 的 store 会停在「SSR 模式」直到第一次
  // 有效滚动事件；内容不足一屏的会话永远滚不动，于是第 12 个槽位之后的行（新会话第一轮
  // 的后续工具卡、回复）只有正在执行时靠 keepMounted 露面，一完成就从列表消失。
  it('renders every row of a short, non-scrollable conversation without any scroll', async () => {
    // 逐条到达（与流式对话一致）：每行都已测量，总高度始终小于视口，列表从未可滚动。
    itemHeight = 20;
    const all = fixture(20);
    for (let n = 1; n <= all.length; n++) {
      data = all.slice(0, n);
      await render();
    }
    expect(viewport.scrollTop).toBe(0);
    expect(renderedIds()).toEqual(all.map((m) => m.id));
  });

  it('bounds DOM for 10,000 rows and navigates to offscreen search matches and the bottom', async () => {
    await render();
    expect(renderedIds()).toContain('m9999');
    expect(renderedIds().length).toBeLessThan(40);
    await render({ highlightMessageId: 'm5000' });
    expect(renderedIds()).toContain('m5000');
    expect(renderedIds()).not.toContain('m9999');
    expect(renderedIds().length).toBeLessThan(40);
    await act(async () => handle.current!.scrollToBottom());
    await settle();
    expect(renderedIds()).toContain('m9999');
  });

  it('只读预览的翻页按钮只出现在对应快照，不能串到相同对话的实时消息流', async () => {
    const snapshot = fixture(100);
    useConversationHistoryStore.setState({
      selectedConvId: 'test', messages: snapshot, hasLaterMessages: true,
    });
    try {
      data = snapshot.slice();
      await render();
      expect(viewport.textContent).not.toContain('加载更新消息');
      data = snapshot;
      await render({ highlightMessageId: 'm48' });
      expect(renderedIds()).toContain('m48');
      expect(viewport.textContent).toContain('加载更新消息');
    } finally {
      await act(async () => useConversationHistoryStore.getState().reset());
    }
  });

  it('restores tool expansion after a real virtual unmount without keeping all tools mounted', async () => {
    data[5000] = {
      ...data[5000], role: 'tool', content: '',
      toolResult: { toolName: 'bash', summary: 'test-command', result: 'PRESERVED_OUTPUT', success: true, blocked: false },
    };
    await render({ highlightMessageId: 'm5000' });
    const row = viewport.querySelector('[data-message-id="m5000"]')!;
    const button = row.querySelector('button')!;
    await act(async () => button.click());
    expect(row.textContent).toContain('PRESERVED_OUTPUT');
    // Blur the clicked control, otherwise the accessibility keep-mounted policy retains it.
    await act(async () => {
      viewport.tabIndex = -1;
      viewport.focus();
      handle.current!.scrollToBottom();
    });
    await settle();
    expect(renderedIds()).not.toContain('m5000');
    await render({ highlightMessageId: 'm5001' });
    await render({ highlightMessageId: 'm5000' });
    expect(viewport.querySelector('[data-message-id="m5000"]')?.textContent).toContain('PRESERVED_OUTPUT');
  });

  it('retains only visited dedicated views, preserving the same iframe instance', async () => {
    for (const index of [4000, 5000]) {
      data[index] = { ...data[index], role: 'tool', toolResult: {
        toolName: 'render_html', result: '', summary: '', success: true, blocked: false,
      } };
    }
    await render({ highlightMessageId: 'm5000' });
    const frame = viewport.querySelector('iframe')!;
    expect(frame).not.toBeNull();
    expect(viewport.querySelectorAll('iframe')).toHaveLength(1);
    await act(async () => handle.current!.scrollToBottom());
    await settle();
    expect(viewport.querySelector('iframe')).toBe(frame);
    expect(renderedIds()).not.toContain('m4000');
    expect(renderedIds().length).toBeLessThan(40);
  });

  it('with a retain limit, unmounts the view that was seen longest ago', async () => {
    for (const index of [4000, 5000, 6000]) {
      data[index] = { ...data[index], role: 'tool', toolResult: {
        toolName: 'render_html', result: '', summary: '', success: true, blocked: false,
      } };
    }
    const framesAfter = async (highlightMessageId: string) => {
      await render({ highlightMessageId, maxRetainedViews: 2 });
      return viewport.querySelector<HTMLIFrameElement>(`[data-message-id="${highlightMessageId}"] iframe`)!;
    };
    const first = await framesAfter('m4000');
    const second = await framesAfter('m5000');
    // Two are within the limit: scrolling away keeps both, same instances.
    await act(async () => handle.current!.scrollToBottom());
    await settle();
    expect(first.isConnected).toBe(true);
    expect(second.isConnected).toBe(true);

    // A third visit pushes the oldest (4000) out; the newer two stay.
    const third = await framesAfter('m6000');
    await act(async () => handle.current!.scrollToBottom());
    await settle();
    expect(first.isConnected).toBe(false);
    expect(second.isConnected).toBe(true);
    expect(third.isConnected).toBe(true);
    expect(viewport.querySelectorAll('iframe')).toHaveLength(2);
  });

  it.each([
    { mobile: false, transcript: false },
    { mobile: true, transcript: false },
    { mobile: false, transcript: true },
    { mobile: true, transcript: true },
  ])('cold multi-view mount stays stable (mobile=$mobile, transcript=$transcript)', async ({ mobile, transcript }) => {
    setForcedPlatform(mobile ? 'mobile' : 'desktop');
    data = fixture(40);
    itemHeight = 24;
    // All four are in the virtualizer's initial SSR window, before height measurement.
    for (const index of [1, 3, 5, 7]) {
      data[index] = { ...data[index], role: 'tool', toolResult: {
        toolName: 'render_html', result: '', summary: `chart-${index}`, success: true, blocked: false,
      } };
    }

    const commits = vi.fn();
    const onCopy = vi.fn();
    const onRollback = vi.fn();
    const userJustSentRef = { current: false };
    const content = (rollbackDisabled = false) => <Profiler id="list" onRender={commits}>
      {transcript ? <AgentTranscript canInteract conversationId="test" mobile={mobile}
        rollbackDisabled={rollbackDisabled} onCopy={onCopy} onRollback={onRollback}
        userJustSentRef={userJustSentRef} emptyState={null} />
        : <AgentMessageList messages={data} conversationId="test" listRef={handle}
          rollbackDisabled={rollbackDisabled} />}
    </Profiler>;
    useConversationStore.setState({ messages: { test: data }, activeConversationId: 'test' });
    await act(async () => root.render(content()));
    if (transcript) viewport = host.querySelector<HTMLDivElement>('.overflow-y-auto .overflow-y-auto')!;
    await settle();

    expect(renderedIds().length).toBeGreaterThan(0);
    expect(viewport.querySelectorAll('iframe')).toHaveLength(4);
    const views = [1, 3, 5, 7].map((index) => viewport.querySelector(`[data-message-id="m${index}"]`));
    for (const view of views) {
      expect(view).not.toBeNull();
    }
    // A parent update must not reattach view refs and schedule another commit.
    commits.mockClear();
    await act(async () => root.render(content(true)));
    expect(commits).toHaveBeenCalled();
    expect(commits.mock.calls.every((call) => call[1] === 'update')).toBe(true);
    expect(useConversationStore.getState().messages.test).toBe(data);

    const frames = [...viewport.querySelectorAll('iframe')];
    data = [...data, ...fixture(400).slice(40)];
    data[100] = { ...data[100], role: 'tool', toolResult: {
      toolName: 'render_html', result: '', summary: 'unvisited', success: true, blocked: false,
    } };
    await act(async () => {
      useConversationStore.setState({ messages: { test: data } });
      root.render(content(true));
    });
    await settle();
    await scroll(viewport.scrollHeight);
    expect(renderedIds()).toContain('m399');
    expect(renderedIds()).not.toContain('m100');
    expect(renderedIds()).not.toContain('m2');
    for (const view of views) expect(view!.isConnected).toBe(true);
    expect([...viewport.querySelectorAll('iframe')]).toEqual(frames);
  });

  it('preserves the visible anchor on prepend and does not follow new output while reading up', async () => {
    await render({ highlightMessageId: 'm5000' });
    const before = viewport.scrollTop;
    data = [...fixture(100).map((m) => ({ ...m, id: `old-${m.id}` })), ...data];
    await render({ highlightMessageId: 'm5000' });
    expect(renderedIds()).toContain('m5000');
    expect(viewport.scrollTop).toBeGreaterThan(before);
    const afterPrepend = viewport.scrollTop;
    data = [...data, { id: 'new', role: 'assistant', content: 'new output', timestamp: '' }];
    await render({ highlightMessageId: 'm5000' });
    expect(viewport.scrollTop).toBe(afterPrepend);
    expect(renderedIds()).toContain('m5000');
  });

  it('does not load archived pages for a read-only list belonging to another data snapshot', async () => {
    const load = vi.fn();
    useConversationStore.setState({
      activeConversationId: 'other', hasEarlierMessages: { other: true, test: true },
      messages: { other: fixture(2) }, loadEarlierHistory: load,
    });
    await render({ highlightMessageId: 'm0' });
    await scroll(0);
    expect(load).not.toHaveBeenCalled();
  });

  it('keeps expanded turn and tool members in one natural-flow virtual item', async () => {
    data = [
      { ...fixture(1)[0], turnState: 'completed' },
      ...Array.from({ length: 40 }, (_, i): AgentMessage => ({
        id: `tool-${i}`, role: 'tool', content: '', timestamp: '',
        toolResult: { toolName: 'read_file', result: 'read', summary: 'read', success: true, blocked: false },
      })),
      { id: 'answer', role: 'assistant', content: 'done', timestamp: '' },
    ];
    await render({ foldTurns: true });
    const turn = viewport.querySelector<HTMLButtonElement>('[data-turn-fold-control] button')!;
    await act(async () => turn.click());
    await settle();
    const group = viewport.querySelector<HTMLButtonElement>('[data-virtual-row-key^="group:"] button')!;
    expect(group).not.toBeNull();
    await act(async () => group.click());
    await settle();
    expect(renderedIds().some((id) => id?.startsWith('tool-'))).toBe(true);
    expect(renderedIds().filter((id) => id?.startsWith('tool-'))).toHaveLength(40);
    const collections = [...viewport.querySelectorAll('[data-message-id^="tool-"]')].map((node) => node.closest('[data-virtual-row-collection]'));
    expect(new Set(collections).size).toBe(1);
  });

  it('keeps the same natural-flow tool nodes after reveal without remounting them', async () => {
    const originalAnimate = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'animate');
    const pending: Animation[] = [];
    Object.defineProperty(HTMLElement.prototype, 'animate', {
      configurable: true,
      value: vi.fn(() => {
        const animation = { cancel: vi.fn(), onfinish: null } as unknown as Animation;
        pending.push(animation);
        return animation;
      }),
    });
    try {
      data = [fixture(1)[0], ...Array.from({ length: 40 }, (_, i): AgentMessage => ({
        id: `tool-${i}`, role: 'tool', content: '', timestamp: '',
        toolResult: { toolName: 'bash', result: 'output', summary: `command-${i}`, success: true, blocked: false },
      })), { id: 'answer', role: 'assistant', content: 'done', timestamp: '' }];
      await render();
      const group = viewport.querySelector<HTMLButtonElement>('[data-virtual-row-key^="group:"] button')!;
      expect(group).not.toBeNull();
      await act(async () => group.click());
      // Flush both entry frames and ResizeObserver measurements while WAAPI remains pending.
      await settle();
      expect(pending).toHaveLength(40);
      const enteringNodes = [...viewport.querySelectorAll<HTMLElement>('[data-message-id^="tool-"]')];
      expect(enteringNodes).toHaveLength(40);
      await scroll(viewport.scrollHeight);
      expect(enteringNodes.every((node) => node.isConnected)).toBe(true);
      expect(pending).toHaveLength(40);
      await act(async () => {
        for (const animation of pending) {
          animation.onfinish?.call(animation, new Event('finish') as AnimationPlaybackEvent);
        }
      });
      await settle();
      expect(renderedIds().filter((id) => id?.startsWith('tool-'))).toHaveLength(40);
      expect(enteringNodes.every((node) => node.isConnected)).toBe(true);
      expect(pending).toHaveLength(40);
    } finally {
      if (originalAnimate) Object.defineProperty(HTMLElement.prototype, 'animate', originalAnimate);
      else delete (HTMLElement.prototype as Partial<HTMLElement>).animate;
    }
  });

  it('keeps focused rows alive only until focus moves elsewhere', async () => {
    data[5000] = { ...data[5000], role: 'tool', toolResult: {
      toolName: 'bash', result: 'output', summary: 'focus-test', success: true, blocked: false,
    } };
    await render({ highlightMessageId: 'm5000' });
    const button = viewport.querySelector<HTMLButtonElement>('[data-message-id="m5000"] button')!;
    await act(async () => {
      button.focus();
      handle.current!.scrollToBottom();
    });
    await settle();
    expect(document.activeElement).toBe(button);
    expect(renderedIds()).toContain('m5000');
    await act(async () => {
      viewport.tabIndex = -1;
      viewport.focus();
    });
    await settle();
    expect(renderedIds()).not.toContain('m5000');
  });

  it('行内插件并行操作滚出屏幕后仍完成，回到这行恢复独立表单和结果，撤权后清空', async () => {
    data = fixture(300);
    const entries: UiRegistration[] = ['one', 'two'].map((id) => ({
      pluginId: 'example', pluginName: '测试', revision: 'rev1',
      contribution: {
        id, label: id, slot: 'agent.tool.after', key: 'bash',
        inline: { kind: 'stack', children: [
          { kind: 'input', id: 'note', label: id },
          { kind: 'button', action: 'submit', label: '执行' },
          { kind: 'output' },
        ] },
      },
    }));
    for (const i of [150, 152]) {
      data[i] = { ...data[i], role: 'tool', content: '',
        toolResult: { toolName: 'bash', result: 'ok', summary: 'test', success: true, blocked: false } };
    }
    const pending: ((output: string) => void)[] = [];
    const failed: ((err: unknown) => void)[] = [];
    const cancel = vi.spyOn(localPlugins, 'cancelPendingPluginRequest').mockImplementation(() => {});
    const run = vi.spyOn(localPlugins, 'runPluginUi').mockImplementation(() => new Promise((resolve, reject) => {
      pending.push((output) => resolve({ output, elapsedMs: 1, memoryBytes: 1 }));
      failed.push(reject);
    }));
    async function renderAt(highlightMessageId: string, items = entries) {
      const registry = buildUiRegistry(items, 'android');
      await act(async () => root.render(
        <PluginUiRuntime.Provider value={{ registry, mobile: true, show: vi.fn(), reload: vi.fn() }}>
          <AgentMessageList messages={data} listRef={handle} highlightMessageId={highlightMessageId} />
        </PluginUiRuntime.Provider>,
      ));
      await settle();
    }
    const row = () => viewport.querySelector<HTMLElement>('[data-message-id="m150"]')!;
    const input = () => row().querySelector<HTMLInputElement>('input')!;
    const buttons = () => row().querySelectorAll<HTMLButtonElement>('[data-plugin-ui-inline] button');
    function edit(text: string) {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input(), text);
      input().dispatchEvent(new Event('input', { bubbles: true }));
    }
    await renderAt('m150');
    const original = row();
    await act(async () => edit('仅本行'));
    await act(async () => { buttons()[0].click(); buttons()[1].click(); });
    expect(run).toHaveBeenCalledTimes(2);
    // 窗口最小化期间显示高度变化，恢复时的重测也不能中断请求。
    heights.set('m150', 400);
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'));
      await new Promise((resolve) => setTimeout(resolve, 60));
    });
    expect(row()).toBe(original);
    await act(async () => {
      viewport.tabIndex = -1;
      viewport.focus();
      handle.current!.scrollToBottom();
    });
    await settle();
    expect(renderedIds()).toContain('m299');
    expect(renderedIds()).not.toContain('m152');
    expect(row()).toBe(original);
    await act(async () => pending[0]('结果一'));
    await settle();
    expect(row()).toBe(original);
    await act(async () => pending[1]('结果二'));
    await settle();
    expect(cancel).not.toHaveBeenCalled();
    expect(row()).toBeNull();
    await renderAt('m151');
    await renderAt('m150');
    expect(input().value).toBe('仅本行');
    expect(row().querySelectorAll('input')[1].value).toBe('');
    expect(row().textContent).toContain('结果一');
    expect(row().textContent).toContain('结果二');
    const other = viewport.querySelector('[data-message-id="m152"]')!;
    expect(other.querySelector('input')!.value).toBe('');
    expect(other.textContent).not.toContain('结果一');
    await act(async () => edit('新输入'));
    await act(async () => buttons()[0].click());
    await act(async () => handle.current!.scrollToBottom());
    await settle();
    await act(async () => failed[2]({ kind: 'PluginRun', message: '这个操作失败了' }));
    await settle();
    expect(row()).toBeNull();
    await renderAt('m151');
    await renderAt('m150');
    expect(row().textContent).toContain('这个操作失败了');
    expect(row().textContent).toContain('输入已修改');
    expect(input().value).toBe('新输入');
    await act(async () => buttons()[0].click());
    expect(row().textContent).not.toContain('这个操作失败了');
    await renderAt('m150', []);
    expect(cancel).toHaveBeenCalledOnce();
    await act(async () => pending[3]('过期结果'));
    await renderAt('m150');
    expect(input().value).toBe('');
    expect(row().textContent).not.toMatch(/结果一|结果二|过期结果/);
  });

  it('shows a retryable archive error without clearing history or repeatedly loading', async () => {
    data = fixture(10);
    const load = vi.fn().mockRejectedValueOnce({ kind: 'Storage', message: 'archive unavailable' })
      .mockImplementationOnce(async () => {
        useConversationStore.setState({ hasEarlierMessages: { test: false } });
      });
    useConversationStore.setState({
      activeConversationId: 'test', hasEarlierMessages: { test: true }, messages: { test: data },
      loadEarlierHistory: load,
    });
    await render({ highlightMessageId: 'm0' });
    expect(viewport.textContent).toContain('archive unavailable');
    expect(load).toHaveBeenCalledTimes(1);
    expect(useConversationStore.getState().messages.test).toBe(data);
    const retry = [...viewport.querySelectorAll('button')].find((button) => button.textContent?.includes('重试'))!;
    await act(async () => retry.click());
    await settle();
    expect(load).toHaveBeenCalledTimes(2);
    expect(viewport.textContent).not.toContain('archive unavailable');
  });

  it('repairs the size book on visibility restore (minimized-window measurement loss)', async () => {
    data[6] = { ...data[6], role: 'tool', toolResult: {
      toolName: 'render_html', result: '', summary: 'chart', success: true, blocked: false,
    } };
    await render();
    heights.set('m3', 224);
    await settle();
    const withContent = viewport.scrollHeight;
    // 模拟最小化期间 RO 停发：行被清空过滤（槽位转零高）但账面欠下修正，不跑 settle
    data = data.map((m) => m.id === 'm3' ? { ...m, role: 'assistant' as const, content: '' } : m);
    await act(async () => root.render(
      <AgentMessageList messages={data} conversationId="test" listRef={handle} />,
    ));
    expect(viewport.scrollHeight).toBe(withContent);
    const staleSlot = viewport.querySelector('[data-virtual-row-key="message:m3"]')!;
    const healthyIframe = viewport.querySelector('iframe')!;
    const healthyRow = viewport.querySelector('[data-virtual-row-key="message:m5"]')!;
    // 恢复可见：只重挂账实不符的槽位
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'));
      await new Promise((resolve) => setTimeout(resolve, 100)); // 等审计的双 rAF
    });
    expect(viewport.querySelector('[data-virtual-row-key="message:m3"]')).not.toBe(staleSlot);
    expect(viewport.querySelector('iframe')).toBe(healthyIframe);
    expect(viewport.querySelector('[data-virtual-row-key="message:m5"]')).toBe(healthyRow);
    await settle();
    expect(viewport.scrollHeight).toBeLessThan(withContent);
  });

  it('does not remount an iframe slot on visibility restore even when its cached height mismatches', async () => {
    data[6] = { ...data[6], role: 'tool', toolResult: {
      toolName: 'render_html', result: '', summary: 'chart', success: true, blocked: false,
    } };
    await render();
    await settle();
    const iframe = viewport.querySelector('iframe')!;
    const iframeRow = viewport.querySelector('[data-virtual-row-key="message:m5"]')!;
    // 对照槽位：同样账实不符（行内容被清空）但没有 iframe，应当被重挂
    data = data.map((m) => m.id === 'm3' ? { ...m, role: 'assistant' as const, content: '' } : m);
    heights.set(data[6].id, 400); // iframe 槽位实际高度变了，账面还是旧值，且不跑 settle
    await act(async () => root.render(
      <AgentMessageList messages={data} conversationId="test" listRef={handle} />,
    ));
    const plainSlot = viewport.querySelector('[data-virtual-row-key="message:m3"]')!;
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'));
      await new Promise((resolve) => setTimeout(resolve, 100));
    });
    expect(viewport.querySelector('iframe')).toBe(iframe);
    expect(viewport.querySelector('[data-virtual-row-key="message:m5"]')).toBe(iframeRow);
    // 审计确实跑过了（否则上面两条断言是空转）：无 iframe 的账实不符槽位被重挂
    expect(viewport.querySelector('[data-virtual-row-key="message:m3"]')).not.toBe(plainSlot);
  });

  it('follows streamed/async height growth in the real transcript, but respects a reader above the bottom', async () => {
    useConversationStore.setState({ messages: { test: data }, activeConversationId: 'test' });
    await act(async () => root.render(<AgentTranscript
      canInteract conversationId="test" rollbackDisabled={false} userJustSentRef={{ current: false }}
      onCopy={vi.fn()} onRollback={vi.fn()} emptyState={null}
    />));
    viewport = host.querySelector<HTMLDivElement>('.overflow-y-auto .overflow-y-auto')!;
    await settle();
    expect(renderedIds()).toContain('m9999');
    heights.set('m9999', 500);
    await settle();
    expect(viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight).toBeLessThanOrEqual(1);
    await scroll(500000);
    const before = viewport.scrollTop;
    await act(async () => useConversationStore.getState().updateConversationMessages('test', (messages) => [
      ...messages, { id: 'stream-tail', role: 'assistant', content: 'new', timestamp: '' },
    ]));
    await settle();
    expect(viewport.scrollTop).toBe(before);
    expect(renderedIds()).not.toContain('stream-tail');
  });
});
