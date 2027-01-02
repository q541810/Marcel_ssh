// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { EditorView } from '@codemirror/view';
import { createRoot, type Root } from 'react-dom/client';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
(globalThis as Record<string, unknown>).ResizeObserver = class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

const mocks = vi.hoisted(() => ({
  sftpListDir: vi.fn(),
  sftpHomeDir: vi.fn(),
  sftpReadFile: vi.fn(),
  sftpWriteFile: vi.fn(),
  sftpGetMtime: vi.fn(),
}));

vi.mock('@/components/terminal/TerminalInstanceManager', () => ({
  terminalInstanceManager: {
    showDisconnectBanner: vi.fn(),
    onReconnected: vi.fn(),
    setStdinEnabled: vi.fn(),
    dispose: vi.fn(),
  },
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn(), save: vi.fn() }));
vi.mock('@tauri-apps/plugin-fs', () => ({ stat: vi.fn() }));
vi.mock('@/lib/tauri', () => ({
  sftpListDir: mocks.sftpListDir,
  sftpHomeDir: mocks.sftpHomeDir,
  sftpMkdir: vi.fn(),
  sftpRemove: vi.fn(),
  sftpRemoveViaShell: vi.fn(),
  sftpRename: vi.fn(),
  sftpReadFile: mocks.sftpReadFile,
  sftpWriteFile: mocks.sftpWriteFile,
  sftpGetMtime: mocks.sftpGetMtime,
  sftpExtractArchive: vi.fn(),
}));
vi.mock('@/hooks/useSftpUpload', () => ({
  useSftpUpload: () => ({ uploadFile: vi.fn(), pickFolder: vi.fn(), uploadFolder: vi.fn() }),
}));
vi.mock('@/hooks/useSftpDownload', () => ({
  useSftpDownload: () => ({ startDownload: vi.fn() }),
}));
vi.mock('@/stores/settingsStore', () => {
  const stub = {
    settings: {
      fileManagerPath: '/',
      fileManagerPaths: {},
      fileManagerShowHidden: false,
      fileManagerTreeWidth: 200,
      fileManagerTreeUserHidden: false,
    },
    loaded: true,
    update: vi.fn(),
  };
  return {
    useSettingsStore: Object.assign(
      (selector: (s: typeof stub) => unknown) => selector(stub),
      { getState: () => stub },
    ),
  };
});

const FileManagerPanel = (await import('@/components/sftp/FileManagerPanel')).default;

import { useFileNavStore } from '@/stores/fileNavStore';
import { publishPluginList } from '@/lib/localPlugins';
import { DEFAULT_FILE_ORDER } from '@/lib/sftpFileOpen';

const entries = [
  { name: 'docs', is_dir: true, is_file: false, is_symlink: false, size: 0, mode: 0o755 },
  { name: 'a.txt', is_dir: false, is_file: true, is_symlink: false, size: 12, mode: 0o644 },
  { name: 'b.txt', is_dir: false, is_file: true, is_symlink: false, size: 7, mode: 0o644 },
];

let container: HTMLDivElement;
let root: Root;

const row = (name: string) =>
  container.querySelector(`[data-file-name="${name}"]`) as HTMLElement;

async function mount() {
  await act(async () => {
    root.render(<FileManagerPanel sessionId="sess-1" connectionKey="conn-1" />);
  });
  await act(async () => {});
}

beforeEach(() => {
  localStorage.clear();
  mocks.sftpListDir.mockReset();
  mocks.sftpListDir.mockResolvedValue(entries);
  mocks.sftpHomeDir.mockReset();
  mocks.sftpHomeDir.mockResolvedValue('/');
  useFileNavStore.setState({ pending: {}, notice: null });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  vi.unstubAllGlobals();
  container.remove();
});

describe('桌面文件排序模块', () => {
  it('隐藏过滤后仅发数量，改选和切换过滤均取消旧请求，排序完成后才能定位或操作', async () => {
    const pending: Array<(value: object) => void> = [];
    const invoke = vi.fn(async (command: string, args: { requestId: string }) => {
      if (command === 'plugin_cancel') return true;
      if (command === 'plugin_module_call') return new Promise<object>((resolve) => pending.push(resolve));
      throw new Error(`unexpected command: ${command} ${args.requestId}`);
    });
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
    mocks.sftpListDir.mockResolvedValue([...entries, { ...entries[1], name: '.private' }]);
    await mount();
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith('plugin_module_call', {
      id: 'marcel.files.order', requestId: expect.any(String), arguments: { showHidden: false, count: 3 },
    }, undefined);
    await act(async () => {
      useFileNavStore.getState().push({ sessionId: 'sess-1', path: '/b.txt', isDir: false, size: 7, intent: 'reveal' });
    });
    expect(row('b.txt')).toBeNull();
    expect(invoke).toHaveBeenCalledTimes(1);
    await act(async () => container.querySelector<HTMLButtonElement>('[title="显示隐藏文件"]')!.click());
    expect(invoke).toHaveBeenCalledWith('plugin_cancel', { requestId: invoke.mock.calls[0][1].requestId }, undefined);
    expect(invoke).toHaveBeenLastCalledWith('plugin_module_call', {
      id: 'marcel.files.order', requestId: expect.any(String), arguments: { showHidden: true, count: 4 },
    }, undefined);
    await act(async () => publishPluginList());
    expect(pending).toHaveLength(3);
    await act(async () => pending[2]({ keys: [{ field: 'size', descending: true }] }));
    expect(row('b.txt').getAttribute('aria-rowindex')).toBe('4');
    expect(row('b.txt').getAttribute('aria-selected')).toBe('true');
    expect(row('docs').getAttribute('aria-rowindex')).toBe('5');
    await act(async () => { pending[1]({ keys: DEFAULT_FILE_ORDER }); pending[0]({ keys: [] }); });
    expect(row('docs').getAttribute('aria-rowindex')).toBe('5');
    expect(container.textContent).not.toContain('文件排序失败');
    expect(pending).toHaveLength(3);
    await act(async () => publishPluginList());
    expect(row('docs')).toBeNull();
    const last = invoke.mock.calls[invoke.mock.calls.length - 1][1];
    await act(async () => root.render(null));
    expect(invoke).toHaveBeenLastCalledWith('plugin_cancel', { requestId: last.requestId }, undefined);
    await act(async () => pending[3]({ keys: DEFAULT_FILE_ORDER }));
  });

  it('同目录重排时撤下旧行，结果到达后恢复滚动位置', async () => {
    let finish!: () => void;
    const invoke = vi.fn().mockResolvedValueOnce({ keys: DEFAULT_FILE_ORDER })
      .mockImplementationOnce(() => new Promise((resolve) => {
        finish = () => resolve({ keys: [{ field: 'name', descending: true }] });
      }));
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
    mocks.sftpListDir.mockResolvedValue(Array.from({ length: 200 }, (_, i) => ({ ...entries[1], name: `file-${i}` })));
    await mount();
    const scroller = container.querySelector('table')!.parentElement!;
    const scroll = (top: number) => act(() => {
      scroller.scrollTop = top;
      scroller.dispatchEvent(new Event('scroll'));
    });
    scroll(2800);
    expect(row('file-100').getAttribute('aria-rowindex')).toBe('102');
    await act(async () => publishPluginList());
    expect(scroller.querySelector('[data-file-name]')).toBeNull();
    // jsdom 不做布局，模拟浏览器在表格缩成加载提示后把滚动位置夹到顶部。
    scroll(0);
    await act(async () => finish());
    expect(scroller.scrollTop).toBe(2800);
    expect(row('file-99').getAttribute('aria-rowindex')).toBe('102');
  });

  it('模块结果不合规时停止展示，不伪装为空目录；重试只请求规则', async () => {
    const invoke = vi.fn().mockResolvedValueOnce({ keys: [] }).mockResolvedValue({ keys: DEFAULT_FILE_ORDER });
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
    await mount();
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('文件排序模块返回的规则无效');
    expect(container.textContent).not.toContain('空目录');
    expect(row('docs')).toBeNull();
    const reads = mocks.sftpListDir.mock.calls.length;
    await act(async () => container.querySelector<HTMLButtonElement>('[role="alert"] button')!.click());
    expect(row('docs').getAttribute('aria-rowindex')).toBe('2');
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(reads);
  });
});

/**
 * agent 链接「在文件管理中显示」：只把那一行标出来（资源管理器式的单选高亮），
 * 不能勾选它——勾选会弹出「已选 1 个 · 复制/剪切/删除」批量操作条，用户根本没要批量。
 */
describe('桌面文件管理器：定位文件只设焦点，不进入批量选择', () => {
  it('放大字号后按实际小数行高定位，向上滚动时目标留在吸顶表头下面', async () => {
    const style = document.createElement('style');
    style.textContent = 'tr[data-file-name] { height: 31.5px }';
    document.head.appendChild(style);
    try {
      mocks.sftpListDir.mockResolvedValue(Array.from({ length: 1000 }, (_, i) => ({
        ...entries[1], name: 'file-' + i,
      })));
      await mount();
      const table = container.querySelector('table')!;
      const scroller = table.parentElement!;
      Object.defineProperty(scroller, 'clientHeight', { value: 320 });
      Object.defineProperty(table.tHead!, 'clientHeight', { value: 32 });
      const jump = async (index: number) => {
        await act(async () => {
          useFileNavStore.getState().push({
            sessionId: 'sess-1', path: '/file-' + index, isDir: false, size: 12, intent: 'reveal',
          });
        });
      };
      await jump(888);
      expect(scroller.scrollTop).toBe(Math.ceil(889 * 31.5 - 320 + 32));
      await jump(333);
      expect(scroller.scrollTop).toBe(Math.floor(333 * 31.5));
      expect(row('file-333').getAttribute('aria-selected')).toBe('true');
    } finally {
      style.remove();
    }
  });

  it('大目录只建附近的行，屏外定位按排序后的完整文件名，勾选和全选不受渲染范围限制', async () => {
    const target = 'z-"[1]"-' + '长文件名'.repeat(38) + '.txt';
    const items = Array.from({ length: 2000 }, (_, i) => ({ ...entries[1], name: 'file-' + i }));
    mocks.sftpListDir.mockResolvedValue([{ ...entries[1], name: target }, ...items.reverse()]);
    await mount();
    const table = container.querySelector('table')!;
    const scroller = table.parentElement!;
    const scrollTo = (top: number) => act(() => {
      scroller.scrollTop = top;
      scroller.dispatchEvent(new Event('scroll'));
    });
    expect(table.querySelectorAll('[data-file-name]').length).toBeLessThan(100);
    expect(table.getAttribute('aria-rowcount')).toBe('2002');
    expect(row('file-0')).toBeTruthy();
    expect(table.textContent).not.toContain(target);
    await act(async () => {
      useFileNavStore.getState().push({
        sessionId: 'sess-1', path: '/' + target, isDir: false, size: 12, intent: 'reveal',
      });
    });
    const last = table.querySelector<HTMLElement>('[aria-selected=true]')!;
    expect(last.dataset.fileName).toBe(target);
    expect(last.getAttribute('aria-rowindex')).toBe('2002');
    expect(last.classList.contains('jump-flash')).toBe(true);
    expect(container.textContent).not.toContain('已选');
    expect(row('file-0')).toBeNull();
    const end = scroller.scrollTop;
    expect(end).toBeGreaterThan(0);
    act(() => last.querySelector('input')!.click());
    scrollTo(0);
    expect(container.textContent).toContain('已选 1 个');
    expect(row('file-0').querySelector('input')!.checked).toBe(false);
    scrollTo(end);
    expect(table.querySelector<HTMLInputElement>('[aria-rowindex="2002"] input')!.checked).toBe(true);
    act(() => table.querySelector('thead input')!.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(container.textContent).toContain('已选 2001 个');
    scrollTo(0);
    expect(row('file-0').querySelector('input')!.checked).toBe(true);
  });

  const reveal = async () => {
    await act(async () => {
      useFileNavStore.getState().push({
        sessionId: 'sess-1',
        path: '/a.txt',
        isDir: false,
        size: 12,
        intent: 'reveal',
      });
    });
    await act(async () => {});
  };

  it('目标行持久高亮（bg-state-selected），没有「已选」操作条，也没有被勾选', async () => {
    await mount();
    await reveal();
    expect(row('a.txt').className).toContain('bg-state-selected');
    expect(row('a.txt').getAttribute('aria-selected')).toBe('true');
    expect(container.textContent).not.toContain('已选');
    expect(container.querySelector<HTMLInputElement>('[data-file-name="a.txt"] input[type="checkbox"]')?.checked).toBe(false);
  });

  it('定位被过滤的点文件时撤销旧焦点，显示隐藏文件后高亮实际目标', async () => {
    mocks.sftpListDir.mockResolvedValue([...entries, { ...entries[1], name: '.private' }]);
    await mount();
    await reveal();
    expect(row('a.txt').getAttribute('aria-selected')).toBe('true');
    await act(async () => {
      useFileNavStore.getState().push({ sessionId: 'sess-1', path: '/.private', isDir: false, size: 12, intent: 'reveal' });
    });
    expect(row('.private')).toBeNull();
    expect(container.querySelector('[data-file-name][aria-selected="true"]')).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>('[title="显示隐藏文件"]')!.click());
    expect(row('.private').getAttribute('aria-selected')).toBe('true');
    expect(row('.private').classList.contains('jump-flash')).toBe(false);
  });

  it('点别的行：高亮跟着走；点空白处：取消；都不会产生勾选', async () => {
    await mount();
    await reveal();
    await act(async () => {
      row('b.txt').dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(row('a.txt').className).not.toContain('bg-state-selected');
    expect(row('b.txt').className).toContain('bg-state-selected');

    await act(async () => {
      container.querySelector('th')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(row('b.txt').className).not.toContain('bg-state-selected');
    expect(container.textContent).not.toContain('已选');
  });

  it('勾选了任何行就进入批量选择：焦点高亮让位', async () => {
    await mount();
    await reveal();
    const checkbox = container.querySelector<HTMLInputElement>('[data-file-name="b.txt"] input[type="checkbox"]')!;
    await act(async () => {
      checkbox.click();
    });
    expect(container.textContent).toContain('已选 1 个');
    expect(row('a.txt').className).not.toContain('bg-state-selected');
  });
});

describe('桌面文件管理器：写入完成后保留编辑窗口', () => {
  const view = () => EditorView.findFromDOM(document.querySelector<HTMLElement>('.cm-editor')!)!;
  async function append(value: string) {
    await act(async () => {
      const editor = view();
      editor.dispatch({ changes: { from: editor.state.doc.length, insert: value }, userEvent: 'input.type' });
    });
  }
  async function save() {
    await act(async () => {
      [...document.querySelectorAll('button')].find((b) => b.textContent === '保存 (Ctrl+S)')!.click();
    });
  }

  it.each(['保存按钮', 'Ctrl+S'])('%s：写入途中编辑，后续保存保留编辑窗口', async (entry) => {
    Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
    Range.prototype.getBoundingClientRect = () => new DOMRect();
    let finish!: () => void;
    mocks.sftpReadFile.mockReset().mockResolvedValue({ content: 'hello', mtime: 1, hasBom: false });
    mocks.sftpGetMtime.mockReset().mockResolvedValue(1);
    mocks.sftpWriteFile.mockReset().mockReturnValueOnce(new Promise<void>((resolve) => { finish = resolve; }));
    await mount();
    await act(async () => {
      row('a.txt').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    });
    await append('1');
    if (entry === '保存按钮') await save();
    else {
      await act(async () => {
        view().contentDOM.dispatchEvent(new KeyboardEvent('keydown', {
          key: 's', code: 'KeyS', ctrlKey: true, bubbles: true, cancelable: true,
        }));
      });
    }
    expect(mocks.sftpWriteFile).toHaveBeenCalledWith('sess-1', '/a.txt', 'hello1', false);
    await append('2');
    const listings = mocks.sftpListDir.mock.calls.length;
    await act(async () => { finish(); });
    expect(mocks.sftpListDir.mock.calls.length).toBeGreaterThan(listings);
    expect(view().state.sliceDoc()).toBe('hello12');
    expect(mocks.sftpReadFile).toHaveBeenCalledTimes(1);
    expect(document.body.textContent).toContain('未保存');
    expect(document.querySelector('.modal-panel-exit')).toBeNull();
    await save();
    expect(mocks.sftpWriteFile).toHaveBeenLastCalledWith('sess-1', '/a.txt', 'hello12', false);
    expect(document.querySelector('.cm-editor')).not.toBeNull();
    expect(view().state.sliceDoc()).toBe('hello12');
    expect(document.body.textContent).not.toContain('未保存');
    expect(document.querySelector('.modal-panel-exit')).toBeNull();
  });
});
