import { afterEach, describe, expect, it, vi } from 'vitest';
import { createUiScript, type UiScriptData, type UiScriptRequest, type UiScriptResponse } from './pluginUiScript';
import { createUiScriptRuntime } from './pluginUiScriptRuntime';

const data: UiScriptData = {
  html: '<p>示例</p>',
  context: { model: 'local' },
  values: { query: '天气 🌤️', enabled: true },
  result: { count: 3 },
  output: '{"count":3}',
  event: '',
};

describe('插件页面独立脚本解释器', () => {
  it('真 WASM 每个页面各自保留变量、每轮复制输入，关闭后不能再调用', async () => {
    const script = `
      let count = 0;
      const render = ({html, context, values, result, output, event}) => {
        result.count++;
        return [++count, html, context.model, values.query, values.enabled,
                result.count, output, event].join('|');
      }
    `;
    const a = await createUiScriptRuntime(script);
    const b = await createUiScriptRuntime(script);
    try {
      const injection = '</script>");throw "意外求值";//\u0000末尾';
      const expected = '|<p>示例</p>|local|天气 🌤️|true|4|{"count":3}|';
      expect(a.render(data)).toBe('1' + expected);
      expect(a.render({ ...data, event: injection })).toBe('2' + expected + injection);
      expect(b.render(data)).toBe('1' + expected);
      expect(data.result).toEqual({ count: 3 });
    } finally {
      a.dispose();
      b.dispose();
    }
    expect(() => a.render(data)).toThrow();
  });

  it('组件脚本只得到自己的参数副本和表单，重复使用同一份脚本也不会共享变量', async () => {
    const script = `
      let count = 0;
      function render({props, event, values, context, result, output}) {
        if (context || result || output || typeof fetch !== 'undefined' || typeof AndroidBridge !== 'undefined') throw 1;
        return [event, ++count, ++props.point.x, values.unit, props.text].join('|');
      }`;
    const a = await createUiScriptRuntime(script);
    const b = await createUiScriptRuntime(script);
    const text = '";throw 1;//</script>';
    const input = { html: '', event: 'mount', props: { point: { x: 1 }, text }, values: { unit: '次' } };
    try {
      expect(a.render(input)).toBe(`mount|1|2|次|${text}`);
      expect(a.render({ ...input, event: 'props', props: { point: { x: 3 }, text } })).toBe(`props|2|4|次|${text}`);
      expect(b.render(input)).toBe(`mount|1|2|次|${text}`);
      expect(input.props.point.x).toBe(1);
    } finally {
      a.dispose();
      b.dispose();
    }
  });

  it('看不到宿主和 Worker API，重写客体 JSON 也不能改变宿主传入数据', async () => {
    const runtime = await createUiScriptRuntime(`
      JSON.parse = JSON.stringify = () => '改写';
      function render({html}) {
        const keys = ['window', 'document', 'self', 'AndroidBridge', '__TAURI__', 'postMessage',
          'fetch', 'XMLHttpRequest', 'WebSocket', 'localStorage', 'indexedDB', 'Worker', 'setTimeout',
          'WebAssembly', 'require', 'process', 'importScripts'];
        return html + keys.filter(k => typeof globalThis[k] !== 'undefined').join(',');
      }
    `);
    try {
      expect(runtime.render(data)).toBe(data.html);
    } finally {
      runtime.dispose();
    }
  });

  it.each([
    ['function render() { throw { get message() { while (true) {} } }; }', 'script'],
    ['function render() { return new ArrayBuffer(32 * 1024 * 1024); }', 'script'],
    ['async function render() { return "延迟"; }', 'invalid'],
    ['function render() { return { toString: () => "不是原始字符串" }; }', 'invalid'],
    ['function render() { return "a".repeat(262145); }', 'length'],
    ['function render() { return "中".repeat(87382); }', 'length'],
    ['function render() { while (true) {} }', 'timeout'],
  ])('阻止异常、超额与非同步输出：%s', async (script, expected) => {
    const runtime = await createUiScriptRuntime(script);
    try {
      expect(() => runtime.render(data)).toThrow(expect.objectContaining({ code: expected }));
    } finally {
      runtime.dispose();
    }
  });

  it('顶层脚本同样受限，异常信息不带客体内容', async () => {
    await expect(createUiScriptRuntime('throw "客体私有信息";')).rejects.toMatchObject({ message: 'script' });
    await expect(createUiScriptRuntime('while (true) {}')).rejects.toMatchObject({ code: 'timeout' });
    await expect(createUiScriptRuntime('import x from "module";')).rejects.toMatchObject({ code: 'script' });
    await expect(createUiScriptRuntime('let missing;')).rejects.toMatchObject({ code: 'script' });
  });
});

class PageWorker {
  onmessage: ((e: { data: UiScriptResponse }) => void) | null = null;
  onerror: ((e: { preventDefault: () => void }) => void) | null = null;
  onmessageerror: (() => void) | null = null;
  terminate = vi.fn();
  postMessage = vi.fn<(_: UiScriptRequest) => void>();
}

describe('插件页面 Worker 生命周期', () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });
  function setup() {
    const worker = new PageWorker();
    const constructor = vi.fn(() => worker);
    vi.stubGlobal('Worker', constructor);
    const page = createUiScript('function render(data) { return data.html; }');
    return { page, worker, constructor };
  }

  it('按需创建，同一页面只传一次源码，避免在途重入或夹带额外字段', async () => {
    const { page, worker, constructor } = setup();
    expect(constructor).not.toHaveBeenCalled();
    const request = { ...data, hidden: '不可转发的宿主信息' };
    const a = page.render(request);
    await expect(page.render(data)).rejects.toThrow('还在更新');
    expect(worker.postMessage).toHaveBeenCalledTimes(1);
    expect(worker.postMessage).toHaveBeenCalledWith({ data, script: expect.any(String) });
    worker.onmessage?.({ data: { html: '第一帧' } });
    await expect(a).resolves.toBe('第一帧');
    const b = page.render(data);
    expect(worker.postMessage).toHaveBeenLastCalledWith({ data, script: undefined });
    worker.onmessage?.({ data: { html: '' } });
    await expect(b).resolves.toBe('');
    expect(constructor).toHaveBeenCalledTimes(1);
    page.dispose();
    expect(worker.terminate).toHaveBeenCalledOnce();
  });

  it('组件传输不携带普通页面的结果、上下文或回调', async () => {
    const { page, worker } = setup();
    const input = { html: '', event: 'mount', props: { point: { x: 1 } }, values: { unit: '次' } };
    const withHostFields = { ...data, ...input, onEmit: vi.fn() };
    const pending = page.render(withHostFields);
    expect(worker.postMessage.mock.calls[0][0].data).toStrictEqual(input);
    worker.onmessage?.({ data: { html: '组件' } });
    await expect(pending).resolves.toBe('组件');
    page.dispose();
  });

  it('关闭中断在途请求，旧回包不会重新启动线程', async () => {
    const { page, worker } = setup();
    const pending = page.render(data);
    const stale = worker.onmessage;
    page.dispose();
    page.dispose();
    stale?.({ data: { html: '过期结果' } });
    await expect(pending).rejects.toThrow('已关闭');
    await expect(page.render(data)).rejects.toThrow('已关闭');
    expect(worker.terminate).toHaveBeenCalledOnce();
    expect(worker.onmessage).toBeNull();
    expect(worker.onerror).toBeNull();
    expect(worker.onmessageerror).toBeNull();
  });

  it('脚本报错后不再接受调用，另开页面可重试', async () => {
    const { page, worker } = setup();
    const pending = page.render(data);
    worker.onmessage?.({ data: { error: 'script' } });
    await expect(pending).rejects.toThrow('脚本运行失败');
    await expect(page.render(data)).rejects.toThrow('已关闭');
    expect(worker.terminate).toHaveBeenCalledOnce();
    const fresh = setup();
    const next = fresh.page.render(data);
    fresh.worker.onmessage?.({ data: { html: '正常' } });
    await expect(next).resolves.toBe('正常');
    fresh.page.dispose();
  });

  it('首次加载与后续调用超时均强制终止', async () => {
    vi.useFakeTimers();
    const { page, worker } = setup();
    const first = page.render(data);
    vi.advanceTimersByTime(2100);
    worker.onmessage?.({ data: { html: '首次' } });
    await first;
    const slow = page.render(data);
    vi.advanceTimersByTime(2000);
    await expect(slow).rejects.toThrow('超时');
    expect(worker.terminate).toHaveBeenCalledOnce();
    const blocked = setup();
    const hung = blocked.page.render(data);
    vi.advanceTimersByTime(10_000);
    await expect(hung).rejects.toThrow('超时');
    expect(blocked.worker.terminate).toHaveBeenCalledOnce();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('错误消息和启动失败不泄露环境细节，且不回退到主线程执行', async () => {
    const { page, worker } = setup();
    const pending = page.render(data);
    const preventDefault = vi.fn();
    worker.onerror?.({ preventDefault });
    await expect(pending).rejects.toThrow('无法启动插件页面');
    expect(preventDefault).toHaveBeenCalledOnce();
    vi.stubGlobal('Worker', vi.fn(() => { throw new Error('宿主路径'); }));
    const unsupported = createUiScript('globalThis.untrusted = true;');
    await expect(unsupported.render(data)).rejects.toThrow('无法启动插件页面');
    expect('untrusted' in globalThis).toBe(false);
  });
});
