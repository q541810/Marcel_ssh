// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useTransferStore } from '@/stores/transferStore';
import { useSessionStore } from '@/stores/sessionStore';
import { _resetForTests, cancelTransfer, initTransferScheduler } from '@/stores/transferScheduler';
import type { SftpFileEntry } from '@/lib/types';
import { DEFAULT_FILE_ORDER } from '@/lib/sftpFileOpen';
import { FILE_MANAGER_PATH_MEMORY_STORAGE_KEY } from '@/lib/fileManagerPathMemory';

type DropHandler = (paths: string[], position?: { x: number; y: number }) => void;

const mocks = vi.hoisted(() => ({
  sftpListDir: vi.fn(),
  sftpPrepareDragUpload: vi.fn(),
  sftpCleanupTempDir: vi.fn(async () => {}),
  /** 永不 resolve：转存入队后停在 active，便于断言条目状态 */
  sftpUploadFolderStream: vi.fn(() => new Promise<void>(() => {})),
  sftpUploadStream: vi.fn(() => new Promise<void>(() => {})),
  uploadFile: vi.fn(),
  startDownload: vi.fn(),
  dropHandler: null as DropHandler | null,
  settingsUpdate: vi.fn(async () => {}),
  treeStub: {
    cache: {},
    expanded: new Set<string>(),
    selectedPath: null as string | null,
    toggleExpand: vi.fn(),
    loadNode: vi.fn(async () => {}),
    listDirectory: (path: string) => mocks.sftpListDir('sess-1', path),
  },
}));

vi.mock('@/lib/tauri', () => ({
  sftpListDir: mocks.sftpListDir,
  sftpMkdir: vi.fn(),
  sftpRemove: vi.fn(),
  sftpRemoveViaShell: vi.fn(),
  sftpRename: vi.fn(),
  sftpWriteFile: vi.fn(),
  sftpExtractArchive: vi.fn(),
  sftpOpenWithSystem: vi.fn(),
  sftpPrepareDragUpload: mocks.sftpPrepareDragUpload,
  sftpCleanupTempDir: mocks.sftpCleanupTempDir,
  // transferScheduler 会被动态 import，用到的命令都要在 mock 里备齐
  sftpUploadFolderStream: mocks.sftpUploadFolderStream,
  sftpUploadStream: mocks.sftpUploadStream,
  sftpDownloadStream: vi.fn(() => new Promise<void>(() => {})),
  sftpCancelUpload: vi.fn(async () => {}),
  sftpCancelDownload: vi.fn(async () => {}),
  sftpCancelSysopen: vi.fn(async () => {}),
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(async () => 'C:/tmp/big.txt'),
  save: vi.fn(),
}));

vi.mock('@tauri-apps/plugin-fs', () => ({
  stat: vi.fn(async () => ({ isDirectory: false, isFile: true })),
}));

vi.mock('@/hooks/useContainerWidth', () => ({ useContainerWidth: () => 900 }));
vi.mock('@/hooks/useFileTree', () => ({ useFileTree: () => mocks.treeStub }));
vi.mock('@/hooks/useFileDrop', () => ({
  useFileDrop: (handler: DropHandler) => {
    mocks.dropHandler = handler;
    return { isDragging: false };
  },
}));
vi.mock('@/hooks/useSftpUpload', async (importOriginal) => {
  const { useSftpUpload } = await importOriginal<typeof import('@/hooks/useSftpUpload')>();
  return {
    useSftpUpload: (sessionId: string, path: string) => ({
      ...useSftpUpload(sessionId, path),
      uploadFile: mocks.uploadFile,
    }),
  };
});
vi.mock('@/hooks/useSftpDownload', () => ({
  useSftpDownload: () => ({ startDownload: mocks.startDownload }),
}));
vi.mock('@/stores/settingsStore', () => {
  const stub = {
    settings: {
      fileManagerPath: '/',
      fileManagerPaths: {},
      fileManagerShowHidden: false,
      fileManagerTreeWidth: 200,
      fileManagerTreeUserHidden: false,
      mobileBackgroundSettings: { keepAliveEnabled: false },
    },
    loaded: true,
    update: mocks.settingsUpdate,
  };
  const useSettingsStore = (selector: (s: typeof stub) => unknown) => selector(stub);
  (useSettingsStore as unknown as { getState: () => typeof stub }).getState = () => stub;
  return { useSettingsStore };
});

const FileManagerPanel = (await import('@/components/sftp/FileManagerPanel')).default;

function dir(name: string): SftpFileEntry {
  return { name, is_dir: true, is_file: false, is_symlink: false, size: 0, mode: 0o040755 };
}
function file(name: string, size = 10): SftpFileEntry {
  return { name, is_dir: false, is_file: true, is_symlink: false, size, mode: 0o100644 };
}

let host: HTMLDivElement;
let root: Root;

const flush = () => act(async () => {});

/** 找到可见文本包含 text 的按钮 */
function findButton(text: string): HTMLButtonElement | undefined {
  return [...document.querySelectorAll('button')].find((b) => b.textContent?.includes(text));
}

function findRow(name: string): HTMLTableRowElement | undefined {
  return [...host.querySelectorAll('tr')].find((tr) => tr.textContent?.includes(name));
}

async function mountPanel() {
  await act(async () => {
    root.render(<FileManagerPanel sessionId="sess-1" connectionKey="conn-1" />);
  });
  await flush();
}

async function dropAsIndividualFiles(count: number) {
  await act(async () => {
    mocks.dropHandler!(Array.from({ length: count }, (_, i) => 'C:/tmp/file-' + i));
  });
  await act(async () => {
    findButton('逐个上传')!.click();
  });
}

function deferTwoUploads() {
  const complete: Array<() => void> = [];
  const wait = () => new Promise<void>((resolve) => complete.push(resolve));
  mocks.sftpUploadStream.mockImplementationOnce(wait).mockImplementationOnce(wait);
  return complete;
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // 目录记忆落在 localStorage：上一条用例点进子目录后，下一条会从那里起步而不是 `/`。
  localStorage.clear();
  mocks.settingsUpdate.mockClear();
  mocks.sftpListDir.mockReset();
  mocks.sftpPrepareDragUpload.mockReset();
  mocks.sftpCleanupTempDir.mockClear();
  mocks.sftpUploadStream.mockClear();
  mocks.uploadFile.mockReset();
  mocks.startDownload.mockReset();
  mocks.dropHandler = null;
  mocks.sftpListDir.mockImplementation(async (_sessionId: string, path: string) =>
    path === '/' ? [dir('sub'), file('a.txt')] : [file('inner.txt')],
  );
  _resetForTests();
  useSessionStore.setState({
    sessions: { 'sess-1': { id: 'sess-1', status: 'connected' } },
  } as never);
  useTransferStore.setState({ items: {}, order: [], unreadErrorIds: [] });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  host.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('FileManagerPanel 传输后的列表刷新', () => {
  it('已断连时整批同步失败，只刷新一次目标目录', async () => {
    await mountPanel();
    useSessionStore.setState({ sessions: {} });
    mocks.sftpListDir.mockClear();
    await dropAsIndividualFiles(160);
    expect(mocks.sftpUploadStream).not.toHaveBeenCalled();
    expect(mocks.sftpListDir.mock.calls).toEqual([['sess-1', '/']]);
  });

  it('上一次刷新还未返回时，最后一项完成仍刷新，迟到的旧列表不覆盖新结果', async () => {
    const complete = deferTwoUploads();
    await mountPanel();
    await dropAsIndividualFiles(2);
    let oldListing!: (entries: SftpFileEntry[]) => void;
    mocks.sftpListDir
      .mockClear()
      .mockImplementationOnce(() => new Promise<SftpFileEntry[]>((resolve) => { oldListing = resolve; }))
      .mockResolvedValueOnce([file('file-0'), file('file-1')]);
    await act(async () => { complete[0](); });
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
    await act(async () => { complete[1](); });
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain('file-1');
    await act(async () => { oldListing([file('file-0')]); });
    expect(host.textContent).toContain('file-1');
  });

  it('断连时每批排队项各刷新一次，正在上传的文件稍后失败仍会刷新', async () => {
    initTransferScheduler();
    let reject!: (reason: Error) => void;
    mocks.sftpUploadStream.mockImplementationOnce(() => new Promise<void>((_, fail) => {
      reject = fail;
    }));
    await mountPanel();
    await dropAsIndividualFiles(160);
    await dropAsIndividualFiles(3);
    mocks.sftpListDir.mockClear();
    await act(async () => {
      useSessionStore.setState({ sessions: {} });
    });
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(2);
    await act(async () => {
      reject(new Error('连接已断开'));
    });
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(3);
  });

  it('同批同时撤销多项只刷新一次，单项完成照常刷新，切换目录后不覆盖新列表', async () => {
    const complete = deferTwoUploads();
    await mountPanel();
    await dropAsIndividualFiles(4);
    const { order } = useTransferStore.getState();
    mocks.sftpListDir.mockClear();
    await act(async () => {
      cancelTransfer(order[3]);
      cancelTransfer(order[2]);
    });
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
    await act(async () => { complete[0](); });
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(2);
    await act(async () => {
      findRow('sub')!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    });
    await act(async () => { complete[1](); });
    expect(mocks.sftpListDir.mock.calls.map(([, path]) => path)).toEqual(['/', '/', '/sub']);
    expect(host.textContent).toContain('inner.txt');
  });

  it('拖入多个文件后选择逐个上传，列表一次出现整批，先启动第一个文件', async () => {
    await mountPanel();
    const paths = ['C:\\文档\\甲.txt', 'D:/b.txt', 'D:/另一个/甲.txt'];
    await act(async () => {
      mocks.dropHandler!(paths);
    });
    const sizes: number[] = [];
    const stop = useTransferStore.subscribe((state) => sizes.push(state.order.length));
    try {
      await act(async () => {
        findButton('逐个上传')!.click();
      });
    } finally {
      stop();
    }
    const { items, order } = useTransferStore.getState();
    expect(sizes).toEqual([3, 3]);
    expect(order.map((id) => items[id].localPath)).toEqual(paths);
    expect(order.map((id) => items[id].remotePath)).toEqual(['/甲.txt', '/b.txt', '/甲.txt']);
    expect(order.map((id) => items[id].status)).toEqual(['active', 'queued', 'queued']);
    expect(mocks.sftpUploadStream).toHaveBeenCalledTimes(1);
    expect(mocks.sftpUploadStream).toHaveBeenCalledWith('sess-1', '/甲.txt', paths[0], order[0]);
  });

  it('上传完成回调不会用旧目录覆盖用户已导航到的目录', async () => {
    await mountPanel();
    expect(host.textContent).toContain('a.txt');

    // 点「上传文件」→ 捕获上传完成回调（真实场景是传大文件夹，期间用户切走）
    await act(async () => {
      host.querySelector<HTMLButtonElement>('button[title="上传文件"]')!.click();
    });
    await flush();
    expect(mocks.uploadFile).toHaveBeenCalledTimes(1);
    const onFinished = mocks.uploadFile.mock.calls[0][3] as () => void;

    // 导航到 /sub
    await act(async () => {
      findRow('sub')!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    });
    await flush();
    expect(host.textContent).toContain('inner.txt');
    expect(host.textContent).not.toContain('a.txt');

    // 上传这时才完成
    await act(async () => {
      onFinished();
    });
    await flush();

    // 列表仍是 /sub 的内容，没有再次加载旧目录
    expect(host.textContent).toContain('inner.txt');
    expect(host.textContent).not.toContain('a.txt');
    expect(mocks.sftpListDir.mock.calls.map(([, path]) => path)).toEqual(['/', '/sub']);
  });
});

describe('FileManagerPanel 目录记忆', () => {
  it('切目录不整份保存设置，记忆写进 localStorage，重新打开从上次的目录起步', async () => {
    await mountPanel();
    await act(async () => {
      findRow('sub')!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    });
    await flush();
    expect(host.textContent).toContain('inner.txt');

    // 每切一次目录就 settings.update 会序列化 + fsync + 广播设置变更。
    expect(mocks.settingsUpdate).not.toHaveBeenCalled();
    const stored = JSON.parse(
      localStorage.getItem(FILE_MANAGER_PATH_MEMORY_STORAGE_KEY) ?? '{}',
    );
    expect(stored.byConnection['conn-1']).toBe('/sub');

    // 关掉再打开：从 /sub 起步，而不是设置里的 `/`。
    await act(async () => {
      root.unmount();
    });
    root = createRoot(host);
    mocks.sftpListDir.mockClear();
    await mountPanel();
    expect(mocks.sftpListDir.mock.calls[0]?.[1]).toBe('/sub');
  });
});

describe('FileManagerPanel 拖拽打包上传', () => {
  async function dropAndZipFailure(failures: string[]) {
    await mountPanel();
    mocks.sftpPrepareDragUpload.mockResolvedValue({
      tempDir: '/tmp/marcel-drag-1',
      failures,
    });
    await act(async () => {
      mocks.dropHandler!(['C:/a', 'C:/b', 'C:/c']);
    });
    await act(async () => {
      findButton('打包上传')!.click();
    });
    await flush();
  }

  it('全部条目复制失败时中止并报错，不留空任务', async () => {
    await dropAndZipFailure([
      'C:/a: 文件不存在',
      'C:/b: 文件不存在',
      'C:/c: 文件不存在',
    ]);

    expect(host.textContent).toContain('全部复制失败');
    expect(host.textContent).toContain('C:/a: 文件不存在');
    expect(mocks.sftpCleanupTempDir).toHaveBeenCalledWith('/tmp/marcel-drag-1');
    expect(useTransferStore.getState().order).toHaveLength(0);
  });

  it('部分失败仍继续上传，但显眼提示缺了哪些条目', async () => {
    await dropAndZipFailure(['C:/b: 文件不存在']);

    // 提示必须撑过上传完成后的列表刷新（loadDirectory 会清 error，但不该清它）
    expect(host.textContent).toContain('以下 1/3 项复制失败');
    expect(host.textContent).toContain('C:/b: 文件不存在');
    const order = useTransferStore.getState().order;
    expect(order).toHaveLength(1);
    expect(useTransferStore.getState().items[order[0]].fileName).toBe('拖拽上传 (2 项)');
  });
});

const review = {
  kind: 'fileTransfer', name: '传输助手', sessionId: 'sess-1', generation: '3',
  pluginId: 'transfer.local', selection: 'selected-1', revision: 'revision-1',
};

function reviewTransfers(result: object) {
  const invoke = vi.fn(async (command: string, _args: unknown) => {
    if (command === 'plugin_check_file_service') return review;
    if (command === 'plugin_file_service') return result;
    throw new Error('unexpected command');
  });
  vi.stubGlobal('__TAURI_INTERNALS__', {
    invoke: (command: string, args: { id?: string }) => command === 'plugin_module_call' && args.id === 'marcel.files.order'
      ? Promise.resolve({ keys: DEFAULT_FILE_ORDER }) : invoke(command, args),
  });
  return invoke;
}

describe('FileManagerPanel 文件服务', () => {
  it('本机没有选择文件服务时，上传和下载同时查询也各自入队', async () => {
    const waiting: Array<() => void> = [];
    const invoke = vi.fn(() => new Promise<null>((resolve) => waiting.push(() => resolve(null))));
    vi.stubGlobal('__TAURI_INTERNALS__', {
      invoke: (command: string, args: { id?: string }) => command === 'plugin_module_call' && args.id === 'marcel.files.order'
        ? Promise.resolve({ keys: DEFAULT_FILE_ORDER }) : invoke(),
    });
    await mountPanel();
    await act(async () => host.querySelector<HTMLButtonElement>('button[title="上传文件"]')!.click());
    await act(async () => {
      findRow('a.txt')!.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }));
    });
    await act(async () => findButton('下载')!.click());
    expect(waiting).toHaveLength(2);
    await act(async () => { waiting[1](); waiting[0](); });
    expect(mocks.startDownload).toHaveBeenCalledOnce();
    expect(mocks.uploadFile).toHaveBeenCalledOnce();
    expect(document.body.textContent).not.toContain('分享文件名');
  });

  it.each(['系统选择器', '拖入单个文件'])('%s 只提交文件名和方向，采纳后才在原目录入队', async (source) => {
    const invoke = reviewTransfers({ name: '归档.txt' });
    await mountPanel();
    await act(async () => {
      if (source === '系统选择器') host.querySelector<HTMLButtonElement>('button[title="上传文件"]')!.click();
      else mocks.dropHandler!(['C:/tmp/big.txt']);
    });
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(document.body.textContent).not.toContain('C:/tmp/');
    await act(async () => findButton('分享文件名')!.click());
    expect(invoke).toHaveBeenCalledWith('plugin_file_service', {
      expected: review, requestId: expect.any(String), input: { direction: 'upload', name: 'big.txt' },
    });
    expect(mocks.uploadFile).not.toHaveBeenCalled();
    await act(async () => findButton('使用新名称')!.click());
    expect(invoke).toHaveBeenLastCalledWith('plugin_check_file_service', {
      sessionId: 'sess-1', kind: 'fileTransfer', expected: review,
    });
    expect(mocks.uploadFile).toHaveBeenCalledWith('C:/tmp/big.txt', '归档.txt', '/归档.txt', expect.any(Function));
  });

  it('撤权后不走内置上传，重新选择服务前保留提示', async () => {
    const invoke = reviewTransfers({});
    invoke.mockRejectedValueOnce({ kind: 'PluginConflict', message: '已选插件不可用' });
    await mountPanel();
    await act(async () => host.querySelector<HTMLButtonElement>('button[title="上传文件"]')!.click());
    expect(host.textContent).toContain('已选插件不可用');
    expect(mocks.uploadFile).not.toHaveBeenCalled();
  });

  it('放行后在入队复核时失效，不能启动上传', async () => {
    const invoke = reviewTransfers({});
    await mountPanel();
    await act(async () => host.querySelector<HTMLButtonElement>('button[title="上传文件"]')!.click());
    invoke.mockResolvedValueOnce({}).mockRejectedValueOnce({ kind: 'PluginConflict', message: '服务已更改' });
    await act(async () => findButton('分享文件名')!.click());
    expect(host.textContent).toContain('服务已更改');
    expect(mocks.uploadFile).not.toHaveBeenCalled();
  });

  it('拖入多项批量上传不触发文件服务', async () => {
    const invoke = reviewTransfers({ deny: '禁止' });
    await mountPanel();
    await dropAsIndividualFiles(2);
    expect(invoke).not.toHaveBeenCalled();
    expect(useTransferStore.getState().order).toHaveLength(2);
  });
});

describe('FileManagerPanel 右键下载', () => {
  async function openDownloadMenuItem() {
    await mountPanel();
    await act(async () => {
      findRow('a.txt')!.dispatchEvent(
        new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }),
      );
    });
    await act(async () => {
      findButton('下载')!.click();
    });
    await flush();
  }

  it('插件可阻止单次下载，未放行不启动保存选择器', async () => {
    const invoke = reviewTransfers({ deny: '请确认数据分类' });
    await openDownloadMenuItem();
    await act(async () => findButton('分享文件名')!.click());
    expect(invoke).toHaveBeenLastCalledWith('plugin_file_service', {
      expected: review, requestId: expect.any(String), input: { direction: 'download', name: 'a.txt' },
    });
    expect(document.body.textContent).toContain('请确认数据分类');
    expect(mocks.startDownload).not.toHaveBeenCalled();
  });

  it('取消分享直接结束下载，插件不接收文件信息', async () => {
    const invoke = reviewTransfers({});
    await openDownloadMenuItem();
    await act(async () => document.querySelector<HTMLButtonElement>('[role=dialog] button[aria-label=关闭]')!.click());
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(mocks.startDownload).not.toHaveBeenCalled();
  });

  it('save 对话框失败时给出可见错误（不再是未捕获 rejection）', async () => {
    mocks.startDownload.mockRejectedValue({ kind: 'Ssh', message: '磁盘已满' });
    await openDownloadMenuItem();
    expect(host.textContent).toContain('下载失败：磁盘已满');
  });

  it('Android 取消保存对话框不算错误', async () => {
    mocks.startDownload.mockRejectedValue(new Error('File picker cancelled'));
    await openDownloadMenuItem();
    expect(host.textContent).not.toContain('下载失败');
  });
});
