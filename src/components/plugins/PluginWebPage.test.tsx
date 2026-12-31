// @vitest-environment jsdom
import { act, type MouseEvent, type ReactElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiWebPage } from '@/lib/pluginUi';
import { createUiScript } from '@/lib/pluginUiScript';
import { parseWebMarkup } from './pluginWebMarkup';
import { PluginWebPage } from './PluginWebPage';

vi.mock('@/lib/pluginUiScript', () => ({ createUiScript: vi.fn() }));

function bridge() {
  return { output: '', pending: false, actions: ['read'], run: vi.fn(), notify: vi.fn() };
}

describe('自由页面只接受宿主控件', () => {
  it('不创建网络资源、导航、脚本、文件框、命名空间和来自字符串的 React 属性', () => {
    const payload = `<form action="/submit"><input name="hello" value="ok" style="color:red" oninput="run()">
      <img src="/image" onerror="bad()"><style>@import "/evil.css";</style>
      <link rel=preload href="/leak"><iframe srcdoc="<script>run()</script>"></iframe>
      <meta http-equiv=refresh content="0;url=/next"><a href="/next">外部链接</a>
      <svg><script>run()</script></svg><math><mi>do()</mi></math>
      <input type="file"><input type=IMAGE src="/image"><input type=password name="pw">
      <button is="my-widget" onclick="bad()" data-action="read">读取</button>
      <output></output></form>`;
    const parsed = parseWebMarkup(payload);
    const content = renderToStaticMarkup(<>{parsed.render({ ...bridge(), output: '<script>仅文本</script>' })}</>);
    expect(parsed.values).toEqual({ hello: 'ok' });
    expect(content).toContain('读取');
    expect(content).toContain('&lt;script&gt;仅文本&lt;/script&gt;');
    expect(content).not.toMatch(/<script|<form|<a |<link|<iframe|<svg|<math|<img|<meta|style=|onclick|oninput|file|password|my-widget|src=|href=/);
  });

  it('只有真实点击且动作在本页已获授权的操作中才可触发', () => {
    const io = bridge();
    const parsed = parseWebMarkup(
      '<button data-action="read" data-input="中文">读</button>' +
      '<button data-action="write">写</button>' +
      '<button data-event="toggle">切换</button>' +
      '<button data-event="toggle" data-action="read">混用</button>',
    );
    const click = (index: number, trusted: boolean, pending = false) => {
      const node = parsed.render({ ...io, pending })[index] as ReactElement;
      const event = { isTrusted: trusted, stopPropagation: vi.fn() } as unknown as MouseEvent;
      node.props.onClick(event);
    };
    click(0, false);
    click(0, true, true);
    click(1, true);
    click(2, false);
    click(3, true);
    expect(io.run).not.toHaveBeenCalled();
    expect(io.notify).not.toHaveBeenCalled();
    click(0, true);
    click(2, true);
    expect(io.run).toHaveBeenCalledTimes(1);
    expect(io.run).toHaveBeenCalledWith('read', '中文');
    expect(io.notify).toHaveBeenCalledTimes(1);
    expect(io.notify).toHaveBeenCalledWith('toggle');
  });

  it('重绘只保留同名同类型的用户编辑，普通属性不能污染原型', () => {
    const data = parseWebMarkup(
      '<input type="checkbox" name="auto" checked><input name="__proto__" value="ok">' +
      '<textarea name="query">测试</textarea><input name="removed" value="old">',
    );
    expect(Object.getPrototypeOf(data.values)).toBeNull();
    expect(data.values.__proto__).toBe('ok');
    data.values.query = '修改过的文字 🍐';
    data.values.auto = false;
    const next = parseWebMarkup(
      '<input type="checkbox" name="auto" checked><textarea name="query"></textarea>',
      data.values,
    );
    expect(next.values).toEqual({ auto: false, query: '修改过的文字 🍐' });
    expect(parseWebMarkup('<input name="auto" value="初始">', next.values).values.auto).toBe('初始');
    expect(() => parseWebMarkup('<input name=q><input name=q>')).toThrow(/重名/);
  });

  it('结构复杂度和重复输出有界', () => {
    expect(() => parseWebMarkup('<div>'.repeat(100))).toThrow(/嵌套过深/);
    expect(() => parseWebMarkup('<br>'.repeat(5000))).toThrow(/元素过多/);
    expect(parseWebMarkup('<output></output>'.repeat(8)).accepts('x'.repeat(1024 * 1024))).toBe(false);
  });
});

describe('插件页容器与脚本生命周期', () => {
  let host: HTMLDivElement;
  let root: Root;
  const run = vi.fn();
  const sample = {
    html: '<button data-action="read">读取</button><output></output>',
    css: 'body { color: green }',
    script: 'function render(x) { return x.html }',
    actions: ['read'],
  };
  const render = async (web: UiWebPage = sample, output = '', resultVersion?: number) => {
    await act(async () => {
      root.render(<PluginWebPage web={web} context={{ role: 'assistant' }} output={output}
        resultVersion={resultVersion} busy={false} run={run} />);
    });
  };
  const frame = () => host.querySelector('iframe')!;
  const frameDoc = () => frame().contentDocument!;
  beforeEach(() => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    run.mockClear();
    vi.mocked(createUiScript).mockReset();
    host = document.createElement('div');
    document.body.append(host);
    root = createRoot(host);
    // jsdom 不执行 srcdoc 导航。仅将宿主固定的 CSP 头放进模拟子文档，再投递 load。
    const get = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, 'contentDocument')!.get!;
    vi.spyOn(HTMLIFrameElement.prototype, 'contentDocument', 'get').mockImplementation(function (this: HTMLIFrameElement) {
      const child: Document | null = get.call(this);
      if (child && !child.head.querySelector('meta[http-equiv]')) {
        const meta = child.createElement('meta');
        meta.httpEquiv = 'Content-Security-Policy';
        meta.content = /http-equiv="Content-Security-Policy" content="([^"]+)"/.exec(this.srcdoc)?.[1] ?? '';
        child.head.appendChild(meta);
      }
      return child;
    });
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('无脚本时不创建 Worker，页面永不允许浏览器直接执行脚本', async () => {
    await render({ ...sample, script: undefined });
    expect(createUiScript).not.toHaveBeenCalled();
    expect(frame().getAttribute('sandbox')).toBe('allow-same-origin');
    expect(frame().srcdoc).toContain("default-src 'none'");
    expect(frame().srcdoc).toContain("base-uri 'none'");
    expect(frame().srcdoc).not.toContain(sample.css);
    expect(frame().srcdoc).not.toContain('读取');
    await act(async () => { frame().dispatchEvent(new Event('load')); });
    expect(frameDoc().head.querySelector('style:last-child')?.textContent).toBe(sample.css);
    expect(frameDoc().body.textContent).toContain('读取');
    expect(host.textContent).not.toContain('读取');
    await act(async () => { frameDoc().querySelector('button')!.click(); });
    expect(run).not.toHaveBeenCalled();
    const onEsc = vi.fn();
    host.addEventListener('keydown', onEsc);
    frameDoc().dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true }));
    frameDoc().dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    expect(onEsc).toHaveBeenCalledTimes(1);
  });

  it('脚本随页创建、用同一实例处理动作结果，卸载立即释放', async () => {
    const guest = { render: vi.fn().mockResolvedValue(sample.html), dispose: vi.fn() };
    vi.mocked(createUiScript).mockReturnValue(guest);
    await render();
    await act(async () => { frame().dispatchEvent(new Event('load')); });
    await render(sample, '{"remaining":42}');
    expect(createUiScript).toHaveBeenCalledTimes(1);
    expect(guest.render.mock.calls.map(([data]) => data.event)).toEqual(['mount', 'result']);
    expect(guest.render.mock.calls[1][0].result).toEqual({ remaining: 42 });
    expect(frameDoc().querySelector('output')?.textContent).toBe('{"remaining":42}');
    await act(async () => { root.render(null); });
    expect(guest.dispose).toHaveBeenCalled();
  });

  it('未指定默认值和超出范围的数字框提交显示值，重绘后也按新范围校正', async () => {
    const mount = async (max: number, previous = {}) => {
      const parsed = parseWebMarkup(
        '<input name="level" type="range" min="0" max="' + max + '">' +
        '<input name="rate" type="range" min="0" max="' + max + '" value="11">' +
        '<input name="invalid" type="number" value="not-a-number">',
        previous,
      );
      await act(async () => { root.render(<>{parsed.render(bridge())}</>); });
      return parsed.values;
    };
    const values = await mount(10);
    expect(values).toEqual({ level: '5', rate: '10', invalid: '' });
    const first = host.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(first, '9');
      first.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(values.level).toBe('9');
    const next = await mount(6, values);
    expect(next).toEqual({ level: '6', rate: '6', invalid: '' });
  });

  it('未放输出控件的静态页由宿主显示纯文本结果', async () => {
    await render({ html: '<p>静态页面</p>' }, '<img src="test">');
    await act(async () => { frame().dispatchEvent(new Event('load')); });
    expect(host.querySelector('[role=status]')?.textContent).toBe('<img src="test">');
    expect(host.querySelector('img')).toBeNull();
  });

  it('软键盘挤矮页面时仅跟随被遮住的当前输入项，卸载后释放监听', async () => {
    let resize = () => {};
    const disconnect = vi.fn();
    vi.stubGlobal('ResizeObserver', class {
      constructor(callback: () => void) { resize = callback; }
      observe() {}
      disconnect = disconnect;
    });
    await render({ html: '<textarea name="query"></textarea>' });
    await act(async () => { frame().dispatchEvent(new Event('load')); });
    const control = frameDoc().querySelector('textarea')!;
    const scroll = vi.fn();
    control.scrollIntoView = scroll;
    vi.spyOn(control, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 380, 200, 60));
    let height = 248;
    vi.spyOn(frame(), 'clientHeight', 'get').mockImplementation(() => height);
    resize();
    expect(scroll).not.toHaveBeenCalled();
    control.focus();
    resize();
    expect(scroll).toHaveBeenCalledWith({ block: 'nearest' });
    height = 468;
    resize();
    expect(scroll).toHaveBeenCalledTimes(1);
    await act(async () => { root.render(null); });
    expect(disconnect).toHaveBeenCalled();
  });

  it('错误只影响插件页，重试创建新实例，避免旧页面结果覆盖', async () => {
    const failed = { render: vi.fn().mockRejectedValue(new Error('脚本运行失败')), dispose: vi.fn() };
    const ok = { render: vi.fn().mockResolvedValue('<p>恢复</p>'), dispose: vi.fn() };
    vi.mocked(createUiScript).mockReturnValueOnce(failed).mockReturnValueOnce(ok);
    await render();
    expect(host.querySelector('[role=alert]')?.textContent).toContain('脚本运行失败');
    expect(failed.dispose).toHaveBeenCalled();
    await act(async () => { host.querySelector('button')!.click(); });
    await act(async () => { frame().dispatchEvent(new Event('load')); });
    expect(frameDoc().body.textContent).toBe('恢复');
    expect(createUiScript).toHaveBeenCalledTimes(2);
  });

  it('按成功次数通知，连续获取相同的结果也各自更新一次', async () => {
    const guest = { render: vi.fn().mockResolvedValue(sample.html), dispose: vi.fn() };
    vi.mocked(createUiScript).mockReturnValue(guest);
    await render(sample, '', 0);
    await render(sample, '42', 1);
    await render(sample, '42', 1);
    await render(sample, '42', 2);
    expect(guest.render.mock.calls.map(([data]) => data.event)).toEqual(['mount', 'result', 'result']);
  });

  it('切换页面时丢弃上一个脚本晚到的结果', async () => {
    let finish!: (result: string) => void;
    const old = { render: () => new Promise<string>(resolve => { finish = resolve; }), dispose: vi.fn() };
    const next = { render: vi.fn().mockResolvedValue('<p>当前页面</p>'), dispose: vi.fn() };
    vi.mocked(createUiScript).mockReturnValueOnce(old).mockReturnValueOnce(next);
    await render();
    await act(async () => { frame().dispatchEvent(new Event('load')); });
    await render({ ...sample, script: 'function render(){return "当前页面"}' });
    expect(old.dispose).toHaveBeenCalledTimes(1);
    await act(async () => { finish('<p>失效的页面</p>'); });
    expect(frameDoc().body.textContent).toBe('当前页面');
  });
});
