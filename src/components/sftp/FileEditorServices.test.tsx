// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { EditorView } from '@codemirror/view';
import { undo } from '@codemirror/commands';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { mockPluginFrameDocument } from '@/components/plugins/pluginFrame.test-fixture';
import MobileFileEditor from '@/mobile/MobileFileEditor';
import FileEditorModal from './FileEditorModal';

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  write: vi.fn(async () => {}),
  mtime: vi.fn(),
  module: vi.fn(),
  check: vi.fn(),
  run: vi.fn(),
  closed: vi.fn(),
}));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke: mocks.invoke,
}));
vi.mock('@/lib/tauri', () => ({
  sftpReadFile: async () => ({ content: 'original\r\nline', mtime: 7, hasBom: true }),
  sftpGetMtime: mocks.mtime,
  sftpWriteFile: mocks.write,
}));

const binding = (kind: string) => ({
  sessionId: 's1', generation: '11', kind, pluginId: 'file.local', name: '文件工具',
  selection: 'selection-1', revision: 'revision-1',
});

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null }) as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect(0, 0, 0, 0);
  mocks.write.mockClear();
  mocks.mtime.mockReset().mockResolvedValue(7);
  mocks.module.mockReset().mockResolvedValue({ action: 'save' });
  mocks.closed.mockClear();
  mocks.check.mockReset().mockImplementation(async ({ kind }) => binding(kind));
  mocks.run.mockReset().mockResolvedValue({ text: 'changed\nline' });
  mocks.invoke.mockReset().mockImplementation(async (command, args) => {
    if (command === 'plugin_providers') return [binding('filePreview'), binding('fileEdit')];
    if (command === 'plugin_check_file_service') return mocks.check(args);
    if (command === 'plugin_file_service') return mocks.run(args);
    if (command === 'plugin_module_call') return mocks.module(args);
    if (command === 'plugin_cancel') return true;
    throw new Error('unexpected command');
  });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  resetBackHandlers();
});

function editor() {
  return EditorView.findFromDOM(document.querySelector<HTMLElement>('.cm-editor')!)!;
}

async function click(label: string) {
  const button = [...document.querySelectorAll('button')].find((b) => b.textContent === label);
  expect(button, label).toBeDefined();
  await act(async () => button!.click());
}

describe.each(['desktop', 'mobile'])('%s 文本文件服务', (mode) => {
  const mobile = mode === 'mobile';
  async function render(visible = true) {
    const Editor = mobile ? MobileFileEditor : FileEditorModal;
    await act(async () => root.render(
      <Editor open visible={visible} sessionId="s1" filePath="/private/doc.txt" fileName="doc.txt"
        fileSize={14} onClose={mocks.closed} onSaved={() => {}} />,
    ));
  }

  const save = () => click(mobile ? '保存' : '保存 (Ctrl+S)');
  const pressSave = () => act(async () => {
    editor().contentDOM.dispatchEvent(new KeyboardEvent('keydown', {
      key: 's', code: 'KeyS', ctrlKey: true, bubbles: true, cancelable: true,
    }));
  });
  async function edit() {
    await render();
    await act(async () => {
      editor().dispatch({ changes: { from: 0, insert: 'private ' } });
    });
  }

  it('只交付时间戳，模块要求直接保存也不能跳过外部修改确认，明确覆盖不重复调用', async () => {
    mocks.mtime.mockResolvedValueOnce(8);
    await edit();
    await save();
    expect(mocks.module).toHaveBeenCalledWith({
      id: 'marcel.editor.save', arguments: { remoteMtime: 8, loadedMtime: 7 }, requestId: expect.any(String),
    });
    expect(document.body.textContent).toContain('文件已被外部修改');
    expect(document.body.textContent).not.toContain('插件要求确认保存');
    expect(mocks.write).not.toHaveBeenCalled();
    await click('覆盖保存');
    expect(mocks.module).toHaveBeenCalledOnce();
    expect(mocks.write).toHaveBeenCalledOnce();
    expect(mocks.write).toHaveBeenCalledWith('s1', '/private/doc.txt', 'private original\r\nline', true);
  });

  it('文件已删除不调用模块，普通探测失败传 null，模块仍可要求确认', async () => {
    mocks.mtime.mockRejectedValueOnce(new Error('No such file')).mockRejectedValueOnce(new Error('denied'));
    mocks.module.mockResolvedValueOnce({ action: 'conflict' });
    await edit();
    await save();
    expect(document.body.textContent).toContain('文件已不存在');
    expect(mocks.module).not.toHaveBeenCalled();
    await save();
    expect(mocks.module.mock.calls[0][0].arguments).toEqual({ remoteMtime: null, loadedMtime: 7 });
    expect(document.body.textContent).toContain('插件要求确认保存');
    expect(document.body.textContent).not.toContain('外部修改');
    expect(mocks.write).not.toHaveBeenCalled();
    mocks.mtime.mockRejectedValueOnce(new Error('denied'));
    await click('覆盖保存');
    expect(mocks.write).toHaveBeenCalledOnce();
    expect(mocks.module).toHaveBeenCalledOnce();
  });

  it.each([true, false])('等待模块时文件是否被删除：%s，确认覆盖前复核且不再调用模块', async (deleted) => {
    let finish!: (value: unknown) => void;
    mocks.module.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await edit();
    await save();
    if (deleted) mocks.mtime.mockRejectedValueOnce({ kind: 'Ssh', message: 'No such file' });
    await act(async () => finish({ action: 'conflict' }));
    expect(mocks.write).not.toHaveBeenCalled();
    await click('覆盖保存');
    expect(mocks.module).toHaveBeenCalledOnce();
    if (deleted) {
      expect(mocks.write).not.toHaveBeenCalled();
      expect(document.body.textContent).toContain('文件已不存在');
      expect(editor().state.sliceDoc()).toBe('private original\r\nline');
      expect(mocks.closed).not.toHaveBeenCalled();
    } else {
      expect(mocks.write).toHaveBeenCalledOnce();
      expect(mocks.write).toHaveBeenCalledWith('s1', '/private/doc.txt', 'private original\r\nline', true);
    }
  });

  it('插件确认不代替新出现的外部冲突确认，取消后保留草稿并允许重新保存', async () => {
    mocks.module.mockResolvedValueOnce({ action: 'conflict' });
    await edit();
    await save();
    expect(document.body.textContent).toContain('插件要求确认保存');
    expect(document.body.textContent).not.toContain('外部修改');
    await pressSave();
    mocks.mtime.mockResolvedValue(8);
    await click('覆盖保存');
    expect(document.body.textContent).toContain('文件已被外部修改');
    expect(document.body.textContent).toContain('覆盖将丢失外部修改');
    expect(mocks.module).toHaveBeenCalledOnce();
    expect(mocks.write).not.toHaveBeenCalled();
    const cancel = [...document.querySelectorAll('button')].filter((b) => b.textContent === '取消').pop()!;
    await act(async () => cancel.click());
    expect(editor().state.sliceDoc()).toBe('private original\r\nline');
    expect(mocks.write).not.toHaveBeenCalled();
    await save();
    await click('覆盖保存');
    expect(mocks.module).toHaveBeenCalledTimes(2);
    expect(mocks.write).toHaveBeenCalledOnce();
  });

  it('返回只取消插件确认，重新保存时仍检查外部修改和确认期间发生的删除', async () => {
    mocks.module.mockResolvedValueOnce({ action: 'conflict' });
    await edit();
    await save();
    await act(async () => {
      if (mobile) window.__marcelHandleBack?.();
      else document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(document.body.textContent).not.toContain('未保存的修改');
    expect(mocks.closed).not.toHaveBeenCalled();
    expect(mocks.write).not.toHaveBeenCalled();
    mocks.mtime.mockResolvedValueOnce(8);
    await pressSave();
    expect(mocks.module).toHaveBeenCalledTimes(2);
    expect(document.body.textContent).toContain('文件已被外部修改');
    mocks.mtime.mockRejectedValueOnce(new Error('No such file'));
    await click('覆盖保存');
    expect(document.body.textContent).toContain('文件已不存在');
    expect(mocks.module).toHaveBeenCalledTimes(2);
    expect(mocks.write).not.toHaveBeenCalled();
    expect(editor().state.sliceDoc()).toBe('private original\r\nline');
  });

  it('确认后等待远端复核时快捷键不重入，隐藏后旧探测结果不能触发写入', async () => {
    mocks.module.mockResolvedValueOnce({ action: 'conflict' });
    await edit();
    await save();
    let finish!: (mtime: number) => void;
    mocks.mtime.mockReturnValueOnce(new Promise<number>((resolve) => { finish = resolve; }));
    await click('覆盖保存');
    await pressSave();
    expect(mocks.module).toHaveBeenCalledOnce();
    expect(mocks.write).not.toHaveBeenCalled();
    await render(false);
    await render();
    await act(async () => finish(7));
    expect(mocks.write).not.toHaveBeenCalled();
    await save();
    expect(mocks.module).toHaveBeenCalledTimes(2);
    expect(mocks.write).toHaveBeenCalledOnce();
  });

  it('模块响应前远端才删除或修改，提交前仍会阻止写入', async () => {
    mocks.mtime.mockResolvedValueOnce(7).mockRejectedValueOnce(new Error('No such file'))
      .mockResolvedValueOnce(7).mockResolvedValueOnce(9);
    await edit();
    await save();
    expect(document.body.textContent).toContain('文件已不存在');
    await save();
    expect(document.body.textContent).toContain('覆盖保存');
    expect(mocks.module).toHaveBeenCalledTimes(2);
    expect(mocks.write).not.toHaveBeenCalled();
  });

  it('取消、非法结果和调用失败均提示且保留草稿，允许重试', async () => {
    mocks.module.mockResolvedValueOnce({ action: 'cancel' })
      .mockResolvedValueOnce({ action: 'save', extra: true })
      .mockRejectedValueOnce({ kind: 'PluginConflict', message: '授权已变化' });
    await edit();
    for (const message of ['已取消保存', '操作无效', '授权已变化']) {
      await save();
      expect(document.body.textContent).toContain(message);
      expect(mocks.write).not.toHaveBeenCalled();
      expect(editor().state.sliceDoc()).toBe('private original\r\nline');
    }
    await save();
    expect(mocks.write).toHaveBeenCalledOnce();
  });

  it('快捷键与按钮共用一次在途保存，等待模块期间的新输入不混入提交', async () => {
    let resolve!: (value: unknown) => void;
    mocks.module.mockReturnValueOnce(new Promise((done) => { resolve = done; }));
    await edit();
    await pressSave();
    await act(async () => { editor().dispatch({ changes: { from: 0, insert: 'more ' } }); });
    await pressSave();
    expect(mocks.module).toHaveBeenCalledOnce();
    await act(async () => resolve({ action: 'save' }));
    expect(mocks.write).toHaveBeenCalledWith('s1', '/private/doc.txt', 'private original\r\nline', true);
    expect(editor().state.sliceDoc()).toBe('more private original\r\nline');
    await save();
    expect(mocks.write).toHaveBeenLastCalledWith('s1', '/private/doc.txt', 'more private original\r\nline', true);
  });

  it.each(['hide', 'close'])('等待保存时 %s，取消请求且旧结果不能写入或解除新请求的忙碌状态', async (change) => {
    let first!: (value: unknown) => void;
    let second!: (value: unknown) => void;
    mocks.module.mockReturnValueOnce(new Promise((resolve) => { first = resolve; }))
      .mockReturnValueOnce(new Promise((resolve) => { second = resolve; }));
    await edit();
    await save();
    const { requestId } = mocks.module.mock.calls[0][0];
    if (change === 'hide') await render(false);
    else await act(async () => root.render(null));
    expect(mocks.invoke).toHaveBeenCalledWith('plugin_cancel', { requestId });
    if (change === 'hide') await render();
    else await edit();
    await save();
    await act(async () => first({ action: 'save' }));
    expect(mocks.write).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('保存中');
    await act(async () => second({ action: 'save' }));
    expect(mocks.write).toHaveBeenCalledOnce();
  });

  it('仅手动确认后传递当前文件名与全文，替换可单独撤销并沿用原始 BOM 和换行', async () => {
    await render();
    await act(async () => {
      const view = editor();
      view.dispatch({ changes: { from: view.state.doc.length, insert: '!' }, userEvent: 'input.type' });
    });
    await click('插件编辑');
    expect(mocks.run).not.toHaveBeenCalled();
    expect(document.querySelector('pre')?.textContent).toBe('original\r\nline!');
    await click('分享全文');
    expect(mocks.run).toHaveBeenCalledOnce();
    expect(mocks.run).toHaveBeenCalledWith({
      requestId: expect.any(String), expected: binding('fileEdit'),
      input: { name: 'doc.txt', text: 'original\r\nline!' },
    });
    expect(editor().state.sliceDoc()).toBe('original\r\nline!');
    await click('查看原草稿');
    expect(document.querySelector('pre')?.textContent).toBe('original\r\nline!');
    expect([...document.querySelectorAll('button')].some((b) => b.textContent === '替换草稿')).toBe(false);
    await click('查看插件建议');
    expect(document.querySelector('pre')?.textContent).toBe('changed\nline');
    await click('替换草稿');
    expect(mocks.check).toHaveBeenLastCalledWith({
      sessionId: 's1', kind: 'fileEdit', expected: binding('fileEdit'),
    });
    expect(editor().state.sliceDoc()).toBe('changed\r\nline');
    expect(mocks.write).not.toHaveBeenCalled();
    await act(async () => { undo(editor()); });
    expect(editor().state.sliceDoc()).toBe('original\r\nline!');
    await click('插件编辑');
    await click('分享全文');
    await click('替换草稿');
    await save();
    expect(mocks.write).toHaveBeenCalledOnce();
    expect(mocks.write).toHaveBeenCalledWith('s1', '/private/doc.txt', 'changed\r\nline', true);
  });

  it('预览只读且返回一次保留编辑器，取消分享不交付内容', async () => {
    await render();
    await click('插件预览');
    await act(async () => {
      if (mobile) window.__marcelHandleBack?.();
      else document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(mocks.run).not.toHaveBeenCalled();
    expect(mocks.closed).not.toHaveBeenCalled();
    expect(document.body.textContent).not.toContain('分享全文');
    await click('插件预览');
    await click('分享全文');
    expect(document.querySelector('pre')?.textContent).toBe('changed\nline');
    expect(document.body.textContent).not.toContain('替换草稿');
    expect(editor().state.sliceDoc()).toBe('original\r\nline');
    expect(mocks.write).not.toHaveBeenCalled();
  });

  it('结果等待采纳期间本地草稿变化，保留新内容', async () => {
    await render();
    await click('插件编辑');
    await click('分享全文');
    await act(async () => {
      editor().dispatch({ changes: { from: 0, insert: 'new ' } });
    });
    await click('替换草稿');
    expect(document.body.textContent).toContain('草稿已变化');
    expect(editor().state.sliceDoc()).toBe('new original\r\nline');
    expect(mocks.write).not.toHaveBeenCalled();
  });

  it('返回空文本需用户明确选择清空草稿，仍然不会自动保存', async () => {
    mocks.run.mockResolvedValueOnce({ text: '' });
    await render();
    await click('插件编辑');
    await click('分享全文');
    expect(editor().state.sliceDoc()).toBe('original\r\nline');
    await click('清空草稿');
    expect(editor().state.sliceDoc()).toBe('');
    expect(mocks.write).not.toHaveBeenCalled();
    await act(async () => { undo(editor()); });
    expect(editor().state.sliceDoc()).toBe('original\r\nline');
  });

  it('静态预览只显示隔离页面支持的内容，不能打开链接、运行脚本或再申请宿主操作', async () => {
    mockPluginFrameDocument();
    mocks.run.mockResolvedValueOnce({
      html: '<strong>分析结果</strong><script>run()</script><a href="/secret">打开</a>' +
        '<img src="/secret"><button data-action="write">写文件</button>',
    });
    await render();
    await click('插件预览');
    await click('分享全文');
    await act(async () => { await import('@/components/plugins/PluginWebPage'); });
    const frame = document.querySelector('iframe')!;
    expect(frame.getAttribute('sandbox')).toBe('allow-same-origin');
    expect(frame.srcdoc).not.toContain('分析结果');
    await act(async () => { frame.dispatchEvent(new Event('load')); });
    const body = frame.contentDocument!.body;
    expect(body.textContent).toContain('分析结果');
    expect(body.querySelector('script,img,a')).toBeNull();
    await act(async () => body.querySelector('button')!.click());
    expect(mocks.run).toHaveBeenCalledOnce();
    expect(mocks.write).not.toHaveBeenCalled();
    expect(editor().state.sliceDoc()).toBe('original\r\nline');
  });

  it('修改建议等确认时撤权，不替换草稿或投向其他服务', async () => {
    await render();
    await click('插件编辑');
    await click('分享全文');
    mocks.check.mockRejectedValueOnce({ kind: 'PluginConflict', message: '授权已变化' });
    await click('替换草稿');
    expect(document.body.textContent).toContain('授权已变化');
    expect(editor().state.sliceDoc()).toBe('original\r\nline');
    expect(mocks.run).toHaveBeenCalledOnce();
    expect(mocks.write).not.toHaveBeenCalled();
  });

  it('隐藏编辑器即中断旧请求，忽略迟到的修改建议', async () => {
    let finish!: (value: { text: string }) => void;
    mocks.run.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    await render();
    await click('插件编辑');
    await click('分享全文');
    const { requestId } = mocks.run.mock.calls[0][0];
    await render(false);
    expect(mocks.invoke).toHaveBeenCalledWith('plugin_cancel', { requestId });
    await render();
    await act(async () => finish({ text: 'late' }));
    expect(document.body.textContent).not.toContain('替换草稿');
    expect(editor().state.sliceDoc()).toBe('original\r\nline');
    expect(mocks.write).not.toHaveBeenCalled();
  });
});
