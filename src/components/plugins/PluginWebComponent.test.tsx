// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiWebPage } from '@/lib/pluginUi';
import { createUiScript, type UiScriptRequest } from '@/lib/pluginUiScript';
import { PluginWebComponent } from './PluginWebComponent';
import { mockPluginFrameDocument } from './pluginFrame.test-fixture';

vi.mock('@/lib/pluginUiScript', () => ({ createUiScript: vi.fn() }));

describe('自定义组件与脚本会话', () => {
  let host: HTMLDivElement;
  let root: Root;
  const onEmit = vi.fn();
  const sample = {
    html: '<input name="value" value="默认"><button data-emit="change">选取</button>',
    script: 'function render({html}) { return html }',
  };
  const frames = () => [...host.querySelectorAll('iframe')];
  const openFrames = () => act(async () => {
    for (const frame of frames()) frame.dispatchEvent(new Event('load'));
  });
  const render = (params: Record<string, unknown> = {}, web: UiWebPage = sample) => act(async () => {
    root.render(<PluginWebComponent web={web} params={params} onEmit={onEmit} />);
  });

  beforeEach(() => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    vi.mocked(createUiScript).mockReset();
    onEmit.mockClear();
    host = document.createElement('div');
    document.body.append(host);
    root = createRoot(host);
    mockPluginFrameDocument();
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    delete document.documentElement.dataset.marcelPlatform;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('参数变化合并到最新一帧，保留本地表单；加载或脚本重绘不能触发事件', async () => {
    let finish!: (value: string) => void;
    const guest = {
      render: vi.fn<(data: UiScriptRequest['data']) => Promise<string>>()
        .mockResolvedValueOnce(sample.html)
        .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
        .mockResolvedValueOnce(sample.html + '<p>新结果</p>'),
      dispose: vi.fn(),
    };
    vi.mocked(createUiScript).mockReturnValue(guest);
    await render({ point: { n: 1 } });
    await openFrames();
    const frame = frames()[0];
    const body = frame.contentDocument!.body;
    const control = body.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(control, '用户输入');
      control.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await render({ point: { n: 1 } });
    await render({ point: { n: 2 } });
    await render({ point: { n: 3 } });
    await render({ point: { n: 4 } });
    expect(guest.render).toHaveBeenCalledTimes(2);
    await act(async () => { finish('<p>过期内容</p>'); });
    expect(guest.render.mock.calls.map(([data]) => data.event)).toEqual(['mount', 'props', 'props']);
    expect(guest.render.mock.calls[2][0]).toEqual({
      event: 'props', html: sample.html, props: { point: { n: 4 } }, values: { value: '用户输入' },
    });
    expect(body.textContent).toContain('新结果');
    expect(body.querySelector('input')?.value).toBe('用户输入');
    await act(async () => { body.querySelector('button')!.click(); });
    expect(onEmit).not.toHaveBeenCalled();
    expect(createUiScript).toHaveBeenCalledTimes(1);
  });

  it('相同定义启动独立脚本；卸载丢弃晚到的 HTML 和事件', async () => {
    let finish!: (value: string) => void;
    const a = { render: vi.fn(() => new Promise<string>(resolve => { finish = resolve; })), dispose: vi.fn() };
    const b = { render: vi.fn().mockResolvedValue(sample.html), dispose: vi.fn() };
    vi.mocked(createUiScript).mockReturnValueOnce(a).mockReturnValueOnce(b);
    const view = (ids: string[]) => act(async () => {
      root.render(ids.map(id => <PluginWebComponent key={id} web={sample} params={{ id }} onEmit={onEmit} />));
    });
    await view(['a', 'b']);
    await openFrames();
    expect(createUiScript).toHaveBeenCalledTimes(2);
    expect(b.render.mock.calls[0][0].props).toEqual({ id: 'b' });
    await view(['b']);
    expect(a.dispose).toHaveBeenCalledOnce();
    expect(b.dispose).not.toHaveBeenCalled();
    await act(async () => { finish('<button data-emit="late">过期内容</button>'); });
    expect(frames()[0].contentDocument!.body.textContent).toBe('选取');
    await view([]);
    expect(b.dispose).toHaveBeenCalledOnce();
    expect(onEmit).not.toHaveBeenCalled();
  });

  it('有操作权限声明的定义拒绝打开；无脚本的静态图形不创建 Worker', async () => {
    await render({}, { ...sample, actions: ['write'] });
    expect(host.querySelector('[role=alert]')?.textContent).toContain('不能调用');
    expect(frames()).toHaveLength(0);
    await render({}, {
      html: '<button data-action="write">不可调用</button><button data-emit="pick">选择</button>' +
        '<svg viewBox="0 0 100 40"><rect width="5" height="5" /></svg>',
    });
    await openFrames();
    expect(createUiScript).not.toHaveBeenCalled();
    const frame = frames()[0];
    expect(frame.getAttribute('sandbox')).toBe('allow-same-origin');
    expect(frame.srcdoc).toContain("default-src 'none'");
    expect(frame.srcdoc).not.toContain('不可调用');
    const body = frame.contentDocument!.body;
    expect(body.querySelector('button')?.disabled).toBe(true);
    expect(body.querySelectorAll('button')[1]?.disabled).toBe(false);
    expect(body.querySelector('svg rect')?.getAttribute('width')).toBe('5');
    expect(host.querySelector('svg')).toBeNull();
  });

  it.each(['desktop', 'mobile'])('%s 按容器宽度响应，随内容变高、缩小，卸载释放观察器', async platform => {
    document.documentElement.dataset.marcelPlatform = platform;
    const observers = new Map<Element, () => void>();
    const disconnect = vi.fn();
    const scheduled: FrameRequestCallback[] = [];
    vi.stubGlobal('ResizeObserver', class {
      constructor(readonly callback: () => void) {}
      observe(target: Element) { observers.set(target, this.callback); }
      disconnect = disconnect;
    });
    vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => scheduled.push(callback));
    const css = '@media (max-width: 420px) { main { display: block } }';
    await render({}, { html: '<main>图表</main>', css });
    await openFrames();
    const frame = frames()[0];
    const doc = frame.contentDocument!;
    expect(frame.classList.contains('w-full')).toBe(true);
    expect(frame.style.maxHeight).toContain('--ime-bottom');
    expect(frame.style.height).not.toContain('--plugin-viewport');
    expect(doc.head.querySelector('style')?.textContent).toContain(css);
    // jsdom 不排版，模拟两种容器宽度产生的测量值。
    const height = vi.spyOn(doc.body, 'offsetHeight', 'get');
    for (const size of [212, 96]) {
      height.mockReturnValue(size);
      observers.get(doc.body)!();
      observers.get(doc.body)!();
      expect(scheduled).toHaveLength(1);
      scheduled.pop()!(0);
      expect(frame.style.height).toBe(`${size}px`);
    }
    await act(async () => { root.render(null); });
    expect(disconnect).toHaveBeenCalledTimes(2);
  });

  it('列表中尚未接近可视区的脚本不初始化，出现时只启动一次且使用最新参数', async () => {
    let enter!: () => void;
    const disconnect = vi.fn();
    vi.stubGlobal('IntersectionObserver', class {
      constructor(callback: (entries: { isIntersecting: boolean }[]) => void) {
        enter = () => callback([{ isIntersecting: true }]);
      }
      observe() {}
      disconnect = disconnect;
    });
    const guest = { render: vi.fn().mockResolvedValue(sample.html), dispose: vi.fn() };
    vi.mocked(createUiScript).mockReturnValue(guest);
    await render({ id: 'first' });
    await render({ id: 'second' });
    expect(createUiScript).not.toHaveBeenCalled();
    expect(frames()).toHaveLength(0);
    await act(async () => { enter(); });
    expect(createUiScript).toHaveBeenCalledTimes(1);
    expect(guest.render.mock.calls[0][0].props).toEqual({ id: 'second' });
    expect(disconnect).toHaveBeenCalledOnce();
  });
});
