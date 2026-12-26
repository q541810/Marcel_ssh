import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MarkdownRenderManager } from './markdownRenderManager';
import { createMarkdownParser, parseMarkdown, type MarkdownRequest, type MarkdownResponse, type MarkdownTree } from './markdownProcessor';

const tree: MarkdownTree = { type: 'root', children: [] };
class FakeWorker {
  parse = createMarkdownParser();
  onmessage: ((event: MessageEvent<MarkdownResponse>) => void) | null = null;
  onerror: ((event: ErrorEvent) => void) | null = null;
  onmessageerror: ((event: MessageEvent) => void) | null = null;
  postMessage = vi.fn<(request: MarkdownRequest) => void>();
  terminate = vi.fn();
  finish(index = this.postMessage.mock.calls.length - 1) {
    this.onmessage?.({ data: { id: this.postMessage.mock.calls[index][0].id, tree } } as MessageEvent<MarkdownResponse>);
  }
  parseLatest() {
    const calls = this.postMessage.mock.calls;
    const response = structuredClone(this.parse(calls[calls.length - 1][0]));
    this.onmessage?.({ data: response } as MessageEvent<MarkdownResponse>);
    if (!('tree' in response)) throw new Error('Markdown parser failed');
    return response;
  }
}
let worker: FakeWorker;
let manager: MarkdownRenderManager;
beforeEach(() => {
  vi.useFakeTimers();
  worker = new FakeWorker();
  manager = new MarkdownRenderManager(() => worker);
});
afterEach(() => {
  manager.dispose();
  vi.useRealTimers();
});

describe('Markdown worker coordination', () => {
  it('连续追加只传回尾部，已完成的代码复用原节点，滚回仍拿到整条回答', () => {
    const owner = Symbol();
    const deliver = vi.fn();
    const start = '```ts\nconst value = 42;\n```\n\n答';
    manager.request(owner, start, deliver);
    worker.parseLatest();
    const first = deliver.mock.calls[0][0] as MarkdownTree;
    manager.request(owner, start + '案', deliver);
    const tail = worker.parseLatest();
    expect(tail.reuse).toBe(2);
    expect(tail.tree).toEqual(parseMarkdown('答案'));
    const next = deliver.mock.calls[1][0] as MarkdownTree;
    expect(next.children[0]).toBe(first.children[0]);
    expect(next).toEqual(parseMarkdown(start + '案'));
    manager.request(Symbol(), start + '案', deliver);
    expect(deliver).toHaveBeenLastCalledWith(next, start + '案');
    expect(worker.postMessage).toHaveBeenCalledTimes(2);
  });

  it('多个面板交替、取消、替换、重启线程后不借用其他快照的节点', () => {
    const a = Symbol();
    const b = Symbol();
    const deliver = vi.fn();
    const text = '开头\n\n结尾';
    manager.request(a, text, deliver);
    manager.request(b, text + 'B', deliver);
    worker.parseLatest();
    expect(worker.parseLatest().reuse).toBe(0);
    manager.request(b, text + 'B追加', deliver)();
    manager.request(a, text + 'B追加2', deliver);
    worker.parseLatest();
    expect(deliver).toHaveBeenCalledTimes(2);
    expect(worker.parseLatest().reuse).toBe(0);
    manager.request(a, '替换\n\n尾', deliver);
    expect(worker.parseLatest().reuse).toBe(0);
    vi.advanceTimersByTime(5000);
    manager.request(a, '替换\n\n尾部', deliver);
    expect(worker.parseLatest().reuse).toBe(0);
    expect(deliver).toHaveBeenLastCalledWith(parseMarkdown('替换\n\n尾部'), '替换\n\n尾部');
  });

  it('同一条流的旧快照不挤掉其他已阅读消息的滚动缓存', () => {
    manager.request(Symbol(), '已读', vi.fn());
    worker.parseLatest();
    const owner = Symbol();
    for (let i = 1; i <= 30; i++) {
      manager.request(owner, '开头\n\n' + '答'.repeat(i), vi.fn());
      worker.parseLatest();
    }
    const remount = vi.fn();
    manager.request(Symbol(), '已读', remount);
    expect(remount).toHaveBeenCalledWith(parseMarkdown('已读'), '已读');
  });

  it('含行内 HTML 的节点不复用已被 react-markdown 转义的版本', () => {
    const owner = Symbol();
    const start = '示例 <b>原文</b>\n\n继续';
    manager.request(owner, start, vi.fn());
    worker.parseLatest();
    manager.request(owner, start + '回答', vi.fn());
    expect(worker.parseLatest().reuse).toBe(0);
  });

  it.each([
    ['[文件][id]\n\n说明', '\n\n[id]', ': remote:/etc/config'],
    ['脚注[^1]\n\n内容', '\n\n[^1]: 末尾', '\n\n    续行'],
    ['示例\n\n```js\nconst a = 1;', '\n\nconst b = 2;', '\n```\n\n继续', '输出'],
    ['列表\n\n- [x] 已做', '\n\n- [ ] 待做', '\n  - 子项', '\n\n    内容'],
    ['表格\n\nA | B', '\n- | -', '\n1 | 2', '\n\n标题', '\n==='],
    ['    缩进代码\n\n-', '\n<!--注释', '\n\n-->'],
    ['正文\n\n<script>', '\n\nalert(1)', '</script>\n\n正常', '文本'],
    ['\\(x\\)\n\n公式', '\n\n\\[y', '\\]', ' 尾部', '\n\n$$\nz', '\n$$'],
    ['https://example.com/（说明）\n\n尾', '部', '\n\n更多'],
    ['标题\r\n\r\n> 引用', '\r\n>\r\n> 继续', '\r\n\r\n完成'],
    ['段落\n\n\uFEFF# 标题', '\n\n后文', '继续'],
  ])('每次追加的中间结果和完整解析一致 %j', (...parts) => {
    const owner = Symbol();
    const deliver = vi.fn();
    let text = '';
    for (const part of parts) {
      text += part;
      manager.request(owner, text, deliver);
      worker.parseLatest();
      expect(deliver).toHaveBeenLastCalledWith(parseMarkdown(text), text);
    }
  });

  it('阅读已渲染的对话时释放空闲线程，短暂滚回仍命中缓存，久置后重新解析', () => {
    const first = vi.fn();
    manager.request(Symbol(), 'shown', first);
    worker.finish();
    vi.advanceTimersByTime(5000);
    expect(worker.terminate).toHaveBeenCalledTimes(1);
    const remount = vi.fn();
    manager.request(Symbol(), 'shown', remount);
    expect(remount).toHaveBeenCalledWith(tree, 'shown');
    expect(worker.postMessage).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(30000);
    manager.request(Symbol(), 'shown', vi.fn());
    expect(worker.postMessage).toHaveBeenCalledTimes(2);
    worker.finish();
    expect(first).toHaveBeenCalledTimes(1);
  });

  it('新请求打断空闲回收，后续解析失败不影响已排版的消息', () => {
    const done = vi.fn();
    manager.request(Symbol(), 'done', done);
    worker.finish();
    vi.advanceTimersByTime(4500);
    const next = vi.fn();
    manager.request(Symbol(), 'next', next);
    vi.advanceTimersByTime(1000);
    expect(worker.terminate).not.toHaveBeenCalled();
    worker.onmessageerror?.({} as MessageEvent);
    expect(next).toHaveBeenCalledWith(null, 'next');
    expect(done).toHaveBeenCalledTimes(1);
  });

  it('keeps one parse in flight and coalesces 100 snapshots to the latest without starving progress', () => {
    const owner = Symbol();
    const deliver = vi.fn();
    let cancel = manager.request(owner, 'x', deliver);
    for (let i = 2; i <= 100; i++) {
      cancel();
      cancel = manager.request(owner, 'x'.repeat(i), deliver);
    }
    expect(worker.postMessage).toHaveBeenCalledTimes(1);
    worker.finish();
    expect(deliver).toHaveBeenCalledWith(tree, 'x');
    expect(worker.postMessage).toHaveBeenCalledTimes(2);
    expect(worker.postMessage.mock.calls[1][0].text).toBe('x'.repeat(100));
    worker.finish();
    expect(deliver).toHaveBeenLastCalledWith(tree, 'x'.repeat(100));
    cancel();
    vi.advanceTimersByTime(5000);
    expect(worker.terminate).toHaveBeenCalledTimes(1);
  });

  it('does not leak a replaced message or an unmounted conversation into the next view', () => {
    const first = Symbol();
    const second = Symbol();
    const deliver = vi.fn();
    const other = vi.fn();
    const cancel = manager.request(first, 'old content', deliver);
    cancel();
    manager.request(first, 'replacement', deliver);
    manager.request(second, 'another conversation', other);
    worker.finish();
    expect(deliver).not.toHaveBeenCalled();
    worker.finish();
    expect(deliver).toHaveBeenCalledWith(tree, 'replacement');
    worker.finish();
    expect(other).toHaveBeenCalledWith(tree, 'another conversation');
  });

  it('removes cancelled queued work without losing other messages', () => {
    manager.request(Symbol(), 'running', vi.fn());
    const cancelled = vi.fn();
    manager.request(Symbol(), 'cancelled', cancelled)();
    const live = vi.fn();
    manager.request(Symbol(), 'live', live);
    worker.finish();
    expect(worker.postMessage.mock.calls[1][0].text).toBe('live');
    worker.finish();
    expect(live).toHaveBeenCalled();
    expect(cancelled).not.toHaveBeenCalled();
  });

  it.each(['error', 'messageerror', 'timeout'])('falls back for every active client on %s', (failure) => {
    const callbacks = [vi.fn(), vi.fn()];
    callbacks.forEach((callback, i) => manager.request(Symbol(), `text${i}`, callback));
    if (failure === 'error') worker.onerror?.({ preventDefault: vi.fn() } as unknown as ErrorEvent);
    if (failure === 'messageerror') worker.onmessageerror?.({} as MessageEvent);
    if (failure === 'timeout') vi.advanceTimersByTime(15000);
    callbacks.forEach((callback, i) => expect(callback).toHaveBeenCalledWith(null, `text${i}`));
    expect(worker.terminate).toHaveBeenCalledTimes(1);
    const next = vi.fn();
    manager.request(Symbol(), 'next', next);
    expect(next).toHaveBeenCalledWith(null, 'next');
  });

  it('handles worker construction and posting failure', () => {
    const callback = vi.fn();
    const broken = new MarkdownRenderManager(() => { throw new Error('unavailable'); });
    broken.request(Symbol(), 'keep text', callback);
    expect(callback).toHaveBeenCalledWith(null, 'keep text');
    worker.postMessage.mockImplementation(() => { throw new Error('closed'); });
    manager.request(Symbol(), 'still text', callback);
    expect(callback).toHaveBeenLastCalledWith(null, 'still text');
  });

  it('reuses recently parsed text across virtual remounts and bounds its cache', () => {
    const cancel = manager.request(Symbol(), 'recent', vi.fn());
    worker.finish();
    cancel();
    const cached = vi.fn();
    manager.request(Symbol(), 'recent', cached)();
    expect(cached).toHaveBeenCalledWith(tree, 'recent');
    expect(worker.postMessage).toHaveBeenCalledTimes(1);
    for (let i = 0; i < 25; i++) {
      const release = manager.request(Symbol(), `message-${i}`, vi.fn());
      worker.finish();
      release();
    }
    manager.request(Symbol(), 'recent', vi.fn());
    expect(worker.postMessage).toHaveBeenCalledTimes(27);
  });

  it('a cached replacement cancels an older in-flight request for that owner', () => {
    manager.request(Symbol(), 'cached', vi.fn())();
    worker.finish();
    // A cancelled request does not cache its result, so complete one while still subscribed.
    const stop = manager.request(Symbol(), 'cached', vi.fn());
    worker.finish();
    stop();
    const owner = Symbol();
    const old = vi.fn();
    manager.request(owner, 'old', old);
    const current = vi.fn();
    manager.request(owner, 'cached', current);
    worker.finish();
    expect(old).not.toHaveBeenCalled();
    expect(current).toHaveBeenCalledTimes(1);
    expect(current).toHaveBeenCalledWith(tree, 'cached');
  });
});
