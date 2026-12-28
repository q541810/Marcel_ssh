// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installAgentScrollCapture } from './agentScrollCapture';

describe('手机系统长截图', () => {
  let node: HTMLDivElement;
  let dispose: () => void;
  const changed = vi.fn();

  beforeEach(() => {
    vi.useFakeTimers();
    changed.mockClear();
    node = document.createElement('div');
    document.body.append(node);
    node.scrollTop = 350;
    Object.defineProperties(node, {
      clientHeight: { value: 500 }, scrollHeight: { configurable: true, value: 2400 },
    });
    node.getBoundingClientRect = () => new DOMRect(0, 50, 360, 500);
    dispose = installAgentScrollCapture(node, changed);
  });

  afterEach(() => {
    dispose();
    node.remove();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('不截取被覆盖的会话或不足一屏的内容，普通截图只查询范围', () => {
    const api = window.__marcelAgentCapture!;
    expect(api.search()).toMatchObject({ left: 0, right: 360, top: 50, bottom: 550 });
    Object.defineProperty(node, 'scrollHeight', { value: 500 });
    expect(api.search()).toBeNull();
    Object.defineProperty(node, 'scrollHeight', { value: 2400 });
    const original = document.elementFromPoint;
    try {
      document.elementFromPoint = () => document.body;
      expect(api.search()).toBeNull();
    } finally {
      document.elementFromPoint = original;
    }
    expect(changed).not.toHaveBeenCalled();
  });

  it('按设备像素请求上下相邻片段，补偿虚拟列表重测高度造成的起点偏移', () => {
    vi.stubGlobal('devicePixelRatio', 2.5);
    const row = document.createElement('div');
    node.append(row);
    row.dataset.virtualRowKey = 'first';
    let offset = 360;
    row.getBoundingClientRect = () => new DOMRect(0, 50 + offset - node.scrollTop, 360, 300);
    const api = window.__marcelAgentCapture!;
    const { target } = api.search()!;
    api.start(target, 9);
    expect(changed).toHaveBeenLastCalledWith({ row: 'first' });
    api.move(9, -625, 0);
    expect(node.scrollTop).toBe(100);
    offset += 45;
    node.scrollTop += 45;
    expect(api.read(9)?.delta).toBe(-625);
    api.move(9, 1250, 1875);
    expect(api.read(9)?.delta).toBe(625);
    api.end(8);
    expect(node.dataset.agentCapture).toBe('android');
    api.end(9);
    expect(node.scrollTop).toBe(395);
    expect(changed).toHaveBeenLastCalledWith(null);
    expect(api.read(9)).toBeNull();
  });

  it('小米未发送结束通知时，滚动期间保持隐藏，停止后自动还原，不影响下一次操作', () => {
    const api = window.__marcelAgentCapture!;
    api.xiaomi();
    vi.advanceTimersByTime(1200);
    node.scrollTop = 550;
    node.dispatchEvent(new Event('scroll'));
    vi.advanceTimersByTime(1100);
    expect(node.dataset.agentCapture).toBe('xiaomi');
    vi.advanceTimersByTime(1000);
    expect(node.scrollTop).toBe(350);
    expect(node.hasAttribute('data-agent-capture')).toBe(false);
    node.scrollTop = 650;
    vi.runAllTimers();
    expect(node.scrollTop).toBe(650);
  });

  it('小米先发分段通知再进系统流程时保留原起点，不会被短超时或厂商结束通知打断', () => {
    const api = window.__marcelAgentCapture!;
    const { target } = api.search()!;
    api.xiaomi();
    node.scrollTop = 600;
    expect(api.start(target, 4)).toMatchObject({ target });
    expect(api.read(4)?.delta).toBe(250);
    api.finishXiaomi();
    vi.advanceTimersByTime(2100);
    expect(node.dataset.agentCapture).toBe('android');
    api.end(4);
    expect(node.scrollTop).toBe(350);
  });

  it('标准截图不被小米分段通知抢占，取消、退后台或丢失结束回调均释放', () => {
    const api = window.__marcelAgentCapture!;
    const { target } = api.search()!;
    api.start(target, 5);
    api.xiaomi();
    api.finishXiaomi();
    expect(node.dataset.agentCapture).toBe('android');
    api.move(5, 500, 700);
    document.dispatchEvent(new Event('visibilitychange'));
    expect(node.scrollTop).toBe(350);
    expect(api.read(5)).toBeNull();
    api.start(target, 6);
    api.move(6, 500, 750);
    vi.runAllTimers();
    expect(node.scrollTop).toBe(350);
    expect(node.hasAttribute('data-agent-capture')).toBe(false);
  });
});
