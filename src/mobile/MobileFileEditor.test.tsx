// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { EditorView } from '@codemirror/view';
import { Transaction } from '@codemirror/state';
import { resetBackHandlers } from '@/lib/backHandler';

const mocks = vi.hoisted(() => ({
  sftpReadFile: vi.fn(),
  sftpWriteFile: vi.fn(async () => {}),
  sftpGetMtime: vi.fn(async () => 1),
}));

vi.mock('@/lib/tauri', () => ({
  sftpReadFile: mocks.sftpReadFile,
  sftpWriteFile: mocks.sftpWriteFile,
  sftpGetMtime: mocks.sftpGetMtime,
}));

const MobileFileEditor = (await import('./MobileFileEditor')).default;

let host: HTMLDivElement;
let root: Root;

const flush = () => act(async () => {});

async function renderEditor(props: Partial<Parameters<typeof MobileFileEditor>[0]> = {}) {
  await act(async () => {
    root.render(
      <MobileFileEditor
        open
        sessionId="sess-1"
        filePath="/a.txt"
        fileName="a.txt"
        fileSize={5}
        onClose={() => {}}
        onSaved={() => {}}
        {...props}
      />,
    );
  });
  await flush();
}

const button = (label: string) =>
  [...document.querySelectorAll('button')].find(
    (b) => b.getAttribute('aria-label') === label || b.textContent === label,
  ) as HTMLButtonElement;

const view = () => {
  const dom = document.querySelector('.cm-editor') as HTMLElement;
  expect(dom, 'CodeMirror 编辑器').not.toBeNull();
  return EditorView.findFromDOM(dom)!;
};
const docText = () => view().state.sliceDoc();

/** 以「用户输入」在末尾追加文本（短时间内连续调用会合并成一个撤销组） */
async function typeAtEnd(text: string, time = Date.now()) {
  await act(async () => {
    const v = view();
    v.dispatch({
      changes: { from: v.state.doc.length, insert: text },
      userEvent: 'input.type',
      annotations: Transaction.time.of(time),
    });
  });
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.click();
  });
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // jsdom 没实现 Range 的测量 API，CodeMirror 布局时会打一堆报错（与断言无关）
  Range.prototype.getClientRects = () =>
    ({ length: 0, item: () => null }) as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect(0, 0, 0, 0);
  mocks.sftpReadFile.mockReset();
  mocks.sftpWriteFile.mockReset().mockResolvedValue(undefined);
  mocks.sftpGetMtime.mockReset();
  mocks.sftpGetMtime.mockResolvedValue(1);
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  host.remove();
  resetBackHandlers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('MobileFileEditor 全屏页延后挂载', () => {
  const original = Element.prototype.animate;
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    Element.prototype.animate = () =>
      ({ cancel: vi.fn(), ready: Promise.resolve() }) as unknown as Animation;
    mocks.sftpReadFile.mockResolvedValue({ content: 'hello', mtime: 1, hasBom: false });
  });
  afterEach(() => {
    vi.useRealTimers();
    if (original) Element.prototype.animate = original;
    else delete (Element.prototype as { animate?: unknown }).animate;
  });

  it('小文件先读完：外壳首帧不阻塞读取，正文挂载后只建一个编辑器', async () => {
    await renderEditor();
    expect(mocks.sftpReadFile).toHaveBeenCalledTimes(1);
    expect(document.querySelector('[data-region="mobile-file-editor"] header')).toBeNull();

    await act(async () => { vi.advanceTimersByTime(150); });
    expect(docText()).toBe('hello');
    expect(document.querySelectorAll('.cm-editor')).toHaveLength(1);
    expect(mocks.sftpReadFile).toHaveBeenCalledTimes(1);
    expect(button('保存').disabled).toBe(true);
  });

  it('首帧就关闭再打开：已取消的内容不挂到新容器', async () => {
    await renderEditor();
    await act(async () => { root.render(null); });
    mocks.sftpReadFile.mockResolvedValue({ content: 'next', mtime: 2, hasBom: true });
    await renderEditor();
    await act(async () => { vi.advanceTimersByTime(150); });
    expect(docText()).toBe('next');
    expect(document.querySelectorAll('.cm-editor')).toHaveLength(1);
  });
});

describe('MobileFileEditor 保存', () => {
  it.each([true, false])('读到的 hasBom=%s 原样回传给写回命令', async (hasBom) => {
    mocks.sftpReadFile.mockResolvedValue({ content: 'hello', mtime: 1, hasBom });
    await renderEditor();

    await typeAtEnd('!');
    await click(button('保存'));
    await flush();

    expect(mocks.sftpWriteFile).toHaveBeenCalledWith('sess-1', '/a.txt', 'hello!', hasBom);
  });

  it('纯 CRLF 文件：打开不算已修改，保存后仍是 CRLF', async () => {
    mocks.sftpReadFile.mockResolvedValue({ content: 'a\r\nb\r\n', mtime: 1, hasBom: false });
    await renderEditor();
    expect(button('保存').disabled).toBe(true);

    await typeAtEnd('c');
    await click(button('保存'));
    await flush();

    expect(mocks.sftpWriteFile).toHaveBeenCalledWith('sess-1', '/a.txt', 'a\r\nb\r\nc', false);
  });
});

describe('MobileFileEditor 保存并关闭', () => {
  beforeEach(() => {
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      unobserve() {}
      disconnect() {}
    });
    mocks.sftpReadFile.mockResolvedValue({ content: 'hello', mtime: 1, hasBom: true });
  });

  async function saveAndClose() {
    await click(button('返回'));
    await click(button('保存并关闭'));
  }

  it.each(['追加', '撤销'])('写入等待期间%s：保留新内容并能按新基线再保存', async (action) => {
    let finish!: () => void;
    mocks.sftpWriteFile.mockReturnValueOnce(new Promise<void>((resolve) => { finish = resolve; }));
    const onCloseStart = vi.fn();
    await renderEditor({ onCloseStart });
    await typeAtEnd('1');
    await saveAndClose();
    expect(mocks.sftpWriteFile).toHaveBeenCalledWith('sess-1', '/a.txt', 'hello1', true);

    if (action === '撤销') await click(button('撤销'));
    else await typeAtEnd('2');
    await act(async () => { finish(); });

    const expected = action === '撤销' ? 'hello' : 'hello12';
    expect(onCloseStart).not.toHaveBeenCalled();
    expect(docText()).toBe(expected);
    expect(button('保存').disabled).toBe(false);
    expect(document.body.textContent).not.toContain('已保存');
    await click(button('保存'));
    expect(mocks.sftpWriteFile).toHaveBeenLastCalledWith('sess-1', '/a.txt', expected, true);
    expect(button('保存').disabled).toBe(true);
    expect(document.body.textContent).toContain('已保存');
  });

  it('在写入后的 mtime 探测期间继续输入：保留草稿并沿用新 mtime', async () => {
    let finish!: (mtime: number) => void;
    mocks.sftpGetMtime.mockResolvedValueOnce(1)
      .mockReturnValueOnce(new Promise<number>((resolve) => { finish = resolve; }))
      .mockResolvedValue(2);
    const onCloseStart = vi.fn();
    await renderEditor({ onCloseStart });
    await typeAtEnd('1');
    await saveAndClose();
    expect(mocks.sftpGetMtime).toHaveBeenCalledTimes(2);
    await typeAtEnd('2');
    await act(async () => { finish(2); });
    expect(onCloseStart).not.toHaveBeenCalled();
    await click(button('保存'));
    expect(mocks.sftpWriteFile).toHaveBeenLastCalledWith('sess-1', '/a.txt', 'hello12', true);
  });

  it.each([false, true])('退出动画结束才关闭，期间是否有输入法提交：%s', async (changed) => {
    // jsdom 不播放 CSS 动画；推进组件自己的退出兜底，不能假设 React 监听哪种厂商事件。
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const onClose = vi.fn();
    const onCloseStart = vi.fn();
    await renderEditor({ onClose, onCloseStart });
    await typeAtEnd('1');
    await saveAndClose();
    expect(onCloseStart).toHaveBeenCalledTimes(1);
    const page = document.querySelector('[data-region="mobile-file-editor"]')!;
    expect(page.classList.contains('mobile-fullscreen-exit')).toBe(true);
    if (changed) await typeAtEnd('2');
    await act(async () => { vi.advanceTimersByTime(500); });
    expect(page.classList.contains('mobile-fullscreen-exit')).toBe(false);
    expect(onClose).toHaveBeenCalledTimes(changed ? 0 : 1);
    if (changed) {
      expect(button('保存').disabled).toBe(false);
      expect(docText()).toBe('hello12');
    }
  });
});

describe('MobileFileEditor 撤销 / 重做', () => {
  beforeEach(() => {
    mocks.sftpReadFile.mockResolvedValue({ content: 'hello', mtime: 1, hasBom: false });
  });

  it('刚打开时两个按钮都置灰，初始内容不可被撤销成空', async () => {
    await renderEditor();
    expect(docText()).toBe('hello');
    expect(button('撤销').disabled).toBe(true);
    expect(button('重做').disabled).toBe(true);
  });

  it('按钮撤销回原文后不再算未保存，重做能恢复', async () => {
    await renderEditor();
    // 指定连续按键的时间，避免慢 CI 调度超过 CodeMirror 的合并窗口。
    const start = Date.now();
    await typeAtEnd('!', start);
    await typeAtEnd('!', start + 100);
    expect(button('撤销').disabled).toBe(false);
    expect(button('保存').disabled).toBe(false);

    // 短时间内的连续输入合并成一组：一次撤销直接回到原文
    await click(button('撤销'));
    expect(docText()).toBe('hello');
    expect(button('撤销').disabled).toBe(true);
    expect(button('重做').disabled).toBe(false);
    expect(button('保存').disabled).toBe(true);

    await click(button('重做'));
    expect(docText()).toBe('hello!!');
    expect(button('重做').disabled).toBe(true);
    expect(button('保存').disabled).toBe(false);
  });

  it('外接键盘 Ctrl+Z / Ctrl+Y 走同一份历史', async () => {
    await renderEditor();
    await typeAtEnd('!');

    const press = async (init: KeyboardEventInit) => {
      const ev = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
      await act(async () => {
        view().contentDOM.dispatchEvent(ev);
      });
      return ev;
    };

    const undoEv = await press({ key: 'z', code: 'KeyZ', keyCode: 90, ctrlKey: true });
    expect(undoEv.defaultPrevented).toBe(true);
    expect(docText()).toBe('hello');

    await press({ key: 'y', code: 'KeyY', keyCode: 89, ctrlKey: true });
    expect(docText()).toBe('hello!');
  });

  it('输入法 / 系统菜单的 historyUndo / historyRedo 被接管，不走浏览器原生撤销', async () => {
    await renderEditor();
    await typeAtEnd('!');

    const fire = async (inputType: string) => {
      const ev = new Event('beforeinput', { bubbles: true, cancelable: true });
      Object.defineProperty(ev, 'inputType', { value: inputType });
      await act(async () => {
        view().contentDOM.dispatchEvent(ev);
      });
      return ev;
    };

    expect((await fire('historyUndo')).defaultPrevented).toBe(true);
    expect(docText()).toBe('hello');
    expect((await fire('historyRedo')).defaultPrevented).toBe(true);
    expect(docText()).toBe('hello!');
  });
});
