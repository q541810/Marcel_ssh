// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { PluginUiProvider } from '@/components/plugins/PluginUiProvider';
import * as localPlugins from '@/lib/localPlugins';
import type { SftpFileEntry } from '@/lib/types';
import type { LinuxRuntime } from '@/lib/tauri';
import type { StoredTransferItem } from '@/stores/transferStore';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

// jsdom 不实现 ResizeObserver，MobileSheet 用它测滚动区域 —— 补个空壳即可
(globalThis as Record<string, unknown>).ResizeObserver = class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  pickUpload: vi.fn(),
  uploadFile: vi.fn(),
  sftpListDir: vi.fn(),
  sftpHomeDir: vi.fn(),
  sftpRename: vi.fn(async () => {}),
  sftpCreateFile: vi.fn(async () => {}),
  sftpWriteFile: vi.fn(async () => {}),
  sftpPasteEntry: vi.fn(async () => 'a (1).txt'),
  saveSettings: vi.fn(async () => {}),
  writeText: vi.fn(async () => {}),
  save: vi.fn<() => Promise<string | null>>(),
  enqueueTransfer: vi.fn(),
  linuxControl: vi.fn<() => Promise<LinuxRuntime>>(),
}));

vi.mock('@/lib/tauri', () => ({
  sftpListDir: mocks.sftpListDir,
  sftpHomeDir: mocks.sftpHomeDir,
  sftpRename: mocks.sftpRename,
  sftpPasteEntry: mocks.sftpPasteEntry,
  saveSettings: mocks.saveSettings,
  mobileSetAppForeground: vi.fn(async () => {}),
  agentPurgeExpiredArchived: vi.fn(async () => 0),
  sftpExtractArchive: vi.fn(async () => {}),
  sftpLocalFileName: vi.fn(async () => 'x'),
  sftpMkdir: vi.fn(async () => {}),
  sftpRemove: vi.fn(async () => {}),
  sftpRemoveViaShell: vi.fn(async () => {}),
  sftpCreateFile: mocks.sftpCreateFile,
  sftpWriteFile: mocks.sftpWriteFile,
  isContentUri: (p: string) => p.startsWith('content://'),
  phoneFolders: vi.fn(async () => ({ folders: [] })),
  linuxControl: mocks.linuxControl,
  linuxPackage: vi.fn(async () => ({ phase: 'idle' })),
}));

// 只保留真实的 MobileFilesHost（被测层）与 App 的返回键兜底；其余宿主/浮层与本
// 用例无关，抹平成空组件，避免把整套 store 依赖拖进来。
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke: mocks.invoke,
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: mocks.pickUpload, save: mocks.save }));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({
  writeText: mocks.writeText,
}));
vi.mock('@/hooks/useSftpUpload', () => ({
  useSftpUpload: () => ({ uploadFile: mocks.uploadFile }),
}));
vi.mock('@/stores/transferScheduler', () => ({
  cancelTransfer: vi.fn(),
  enqueueTransfer: mocks.enqueueTransfer,
  createTransferId: () => 'mock-id',
}));
vi.mock('@/lib/mobileBridge', () => ({
  withForegroundKeepAlive: (_enabled: boolean, run: () => unknown) => run(),
}));
// 压缩面板换成一行可见的标记，用来断言「拿到的是哪个目录」
vi.mock('./MobileCompressSheet', () => ({
  default: ({ remoteDir }: { remoteDir: string }) => (
    <div data-compress-dir={remoteDir} />
  ),
}));
vi.mock('./MobileFileEditor', () => ({
  default: ({
    filePath,
    onClose,
    onCloseStart,
  }: {
    filePath: string;
    onClose: () => void;
    onCloseStart?: () => void;
  }) => (
    <div data-editor-path={filePath}>
      {/* 与真实编辑器一致：关闭开始先通知，退出动画结束再 onClose */}
      <button
        type="button"
        data-editor-close=""
        onClick={() => {
          onCloseStart?.();
          onClose();
        }}
      />
    </div>
  ),
}));
vi.mock('./MobileImageViewer', () => ({ default: () => null }));
vi.mock('./MobileTerminalHost', () => ({ default: () => null }));
vi.mock('./MobileAgentHost', () => ({ default: () => null }));
vi.mock('./MobileSettings', () => ({ default: () => null }));
vi.mock('./MobileOnboarding', () => ({ default: () => null }));
vi.mock('./MobileUpdateToast', () => ({ default: () => null }));
vi.mock('./MobileStarPromptSheet', () => ({ default: () => null }));
vi.mock('./MobileGlobalInteractionOverlay', () => ({ default: () => null }));
vi.mock('./bootstrap', () => ({
  bootstrapMobileApp: vi.fn(async () => {}),
}));
vi.mock('@/stores/interactionStore', () => ({
  initInteractionListener: vi.fn(() => () => {}),
}));
vi.mock('@/stores/jobWake', () => ({ initJobWake: vi.fn(() => () => {}) }));
vi.mock('@/stores/jobStore', () => ({
  useJobStore: {
    getState: () => ({
      initEventListener: () => () => {},
      fetchJobs: async () => {},
    }),
  },
}));
vi.mock('@/stores/updateStore', () => ({
  useUpdateStore: { getState: () => ({ init: async () => {} }) },
}));
vi.mock('@/stores/sftpTransferManager', () => ({
  attachTransferListeners: vi.fn(),
  detachTransferListeners: vi.fn(),
}));

import MobileApp from './App';
import * as filesUi from './filesUi';
import { DEFAULT_FILE_ORDER } from '@/lib/sftpFileOpen';
import { activateMobileSession, useMobileSessions } from './mobileSessions';
import { useSessionStore } from '@/stores/sessionStore';
import { useLinuxStore } from '@/stores/linuxStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useTransferStore } from '@/stores/transferStore';
import { getBackDiagnostics, resetBackHandlers } from '@/lib/backHandler';
import { useFileClipboardStore } from '@/stores/fileClipboardStore';
import { useFileNavStore } from '@/stores/fileNavStore';
import { requestMobileTab } from '@/lib/mobileTabs';
import { FILE_MANAGER_PATH_MEMORY_STORAGE_KEY } from '@/lib/fileManagerPathMemory';

const SESSION = {
  id: 's1',
  connectionId: 'user@host:22',
  configId: 'cfg-1',
  status: 'connected' as const,
  createdAt: '2026-01-01T00:00:00.000Z',
};

const DIR: SftpFileEntry = {
  name: 'docs',
  is_dir: true,
  is_file: false,
  is_symlink: false,
  size: 0,
  mode: 0o755,
};
const FILE: SftpFileEntry = {
  name: 'a.txt',
  is_dir: false,
  is_file: true,
  is_symlink: false,
  size: 12,
  mode: 0o644,
};

let container: HTMLDivElement;
let root: Root;

function setRememberedPath(path: string | undefined) {
  const settings = useSettingsStore.getState().settings;
  useSettingsStore.setState({
    loaded: true,
    settings: {
      ...settings,
      hasCompletedOnboarding: true,
      fileManagerPath: '/',
      fileManagerPaths: path ? { 'cfg-1': path } : {},
      fileManagerShowHidden: false,
      mobileBackgroundSettings: {
        ...settings.mobileBackgroundSettings,
        keepAliveEnabled: false,
      },
    },
  });
}

function findButton(label: string): HTMLButtonElement {
  const button = [...container.querySelectorAll('button')].find((b) =>
    b.textContent?.includes(label),
  );
  expect(button, `未找到「${label}」按钮`).toBeTruthy();
  return button as HTMLButtonElement;
}

/** 图标按钮没有文字，按 aria-label 找 */
function findByLabel(label: string): HTMLButtonElement {
  const button = container.querySelector(`button[aria-label="${label}"]`);
  expect(button, `未找到「${label}」按钮`).toBeTruthy();
  return button as HTMLButtonElement;
}

function findBodyButton(label: string): HTMLButtonElement {
  const button = [...document.body.querySelectorAll('button')].find((b) =>
    b.textContent?.includes(label),
  );
  expect(button, `未找到「${label}」按钮`).toBeTruthy();
  return button as HTMLButtonElement;
}

async function click(button: HTMLElement) {
  await act(async () => {
    button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  await act(async () => {});
}

function activeTabLabel(): string {
  const nav = container.querySelector('nav[aria-label="主导航"]');
  const active = nav?.querySelector('button[aria-current="page"]');
  return active?.textContent ?? '';
}

async function switchTab(label: string) {
  const nav = container.querySelector('nav[aria-label="主导航"]');
  const button = [...(nav?.querySelectorAll('button') ?? [])].find((b) =>
    b.textContent?.includes(label),
  );
  expect(button, `未找到「${label}」标签`).toBeTruthy();
  await click(button as HTMLButtonElement);
}

async function mountFilesTab() {
  await act(async () => {
    root.render(<MobileApp />);
  });
  await switchTab('文件');
  await act(async () => {});
}

/** 入队 + 直接推进到目标状态（跳过调度器，模拟传输事件后的 store） */
async function putTransfer(
  id: string,
  patch: Partial<StoredTransferItem> = {},
) {
  await act(async () => {
    useTransferStore.getState().addItem({
      id,
      kind: 'download',
      sessionId: 's1',
      fileName: 'a.txt',
      localPath: '/local/a.txt',
      remotePath: '/srv/a.txt',
      written: 12,
      total: 12,
      statusText: '传输中',
      createdAt: 1,
      ...patch,
    });
  });
  await act(async () => {
    useTransferStore.getState().updateItem(id, patch);
  });
}

beforeEach(() => {
  mocks.invoke.mockReset().mockResolvedValue(undefined);
  mocks.pickUpload.mockReset().mockResolvedValue(null);
  mocks.uploadFile.mockReset();
  mocks.sftpListDir.mockReset();
  mocks.sftpListDir.mockResolvedValue([DIR, FILE]);
  mocks.sftpHomeDir.mockReset();
  mocks.sftpHomeDir.mockResolvedValue('/usr/home/u');
  mocks.sftpRename.mockClear();
  mocks.sftpCreateFile.mockClear();
  mocks.sftpWriteFile.mockClear();
  mocks.sftpPasteEntry.mockClear();
  useFileClipboardStore.getState().clear();
  mocks.saveSettings.mockClear();
  mocks.writeText.mockClear();
  mocks.save.mockReset().mockResolvedValue('content://phone/report');
  mocks.enqueueTransfer.mockClear();
  mocks.linuxControl.mockReset().mockResolvedValue({ state: 'missing' });
  useLinuxStore.setState({ runtime: undefined });
  useMobileSessions.setState({ fileView: undefined });
  // 目录记忆落在 localStorage：用例之间必须清空，否则上一条用例的导航会变成下一条的起点。
  localStorage.clear();
  resetBackHandlers();
  useSessionStore.setState({
    sessions: { s1: SESSION },
    activeSessionId: 's1',
  });
  useTransferStore.setState({ items: {}, order: [], open: false });
  setRememberedPath('/home/user');
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  vi.restoreAllMocks();
  container.remove();
  resetBackHandlers();
});

it('替换工作区时保留文件编辑器，设置始终可进，隐藏的文件页不抢返回', async () => {
  const list = vi.spyOn(localPlugins, 'listPluginUi').mockResolvedValue([]);
  await act(async () => root.render(<PluginUiProvider mobile><MobileApp /></PluginUiProvider>));
  await switchTab('文件');
  await click(findButton('a.txt'));
  const editor = container.querySelector('[data-editor-path]');
  expect(editor).not.toBeNull();
  list.mockResolvedValue([{
    pluginName: '面板', pluginId: 'test.layout', revision: 'r1',
    contribution: {
      id: 'work', slot: 'app.workspace.body', mode: 'replace', label: '替代视图',
      inline: { kind: 'text', text: '插件工作区' },
    },
  }]);
  await act(async () => localPlugins.publishPluginList([]));
  expect(container.textContent).toContain('插件工作区');
  expect(editor!.isConnected).toBe(false);
  await switchTab('设置');
  expect(activeTabLabel()).toContain('设置');
  expect(findByLabel('恢复内置布局 · 主工作区').closest('[hidden]')).not.toBeNull();
  await switchTab('文件');
  act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
  expect(activeTabLabel()).toContain('终端');
  await act(async () => requestMobileTab('files'));
  expect(activeTabLabel()).toContain('文件');
  expect(container.querySelector('[data-editor-path]')).toBe(editor);
  await click(findByLabel('使用插件布局 · 主工作区'));
  expect(editor!.isConnected).toBe(false);
  list.mockResolvedValue([]);
  await act(async () => localPlugins.publishPluginList([]));
  expect(container.querySelector('[data-editor-path]')).toBe(editor);
  expect(container.querySelector('[data-plugin-layout-toggle]')).toBeNull();
});

it('新建文件遇到同名时在面板中提示，改名重试仍只调用独占创建', async () => {
  mocks.sftpCreateFile.mockRejectedValueOnce(new Error('已存在同名文件'));
  await mountFilesTab();
  await click(findButton('新建'));
  const newFile = [...document.body.querySelectorAll('button')].find(
    (button) => button.textContent?.trim() === '新建文件',
  )!;
  await click(newFile);
  const input = document.body.querySelector<HTMLInputElement>('input[placeholder="文件名称"]')!;
  const submit = async (name: string) => {
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, name);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click(findBodyButton('创建'));
  };
  await submit('a.txt');
  expect(document.body.querySelector('[role="alert"]')?.textContent).toContain('已存在同名文件');
  expect(mocks.sftpCreateFile).toHaveBeenCalledWith('s1', '/home/user/a.txt');
  const listsBefore = mocks.sftpListDir.mock.calls.length;
  await submit('notes.txt');
  expect(mocks.sftpCreateFile).toHaveBeenLastCalledWith('s1', '/home/user/notes.txt');
  expect(mocks.sftpWriteFile).not.toHaveBeenCalled();
  expect(mocks.sftpListDir.mock.calls.length).toBeGreaterThan(listsBefore);
});

/**
 * 目录记忆：每切一次目录不能再整份保存设置（序列化 + fsync +
 * 广播设置变更），记忆落在本机 localStorage；旧设置里的记忆仍作兜底。
 */
describe('目录记忆走本机存储而不是整份保存设置', () => {
  async function goUp() {
    await act(async () => {
      window.__marcelHandleBack?.();
    });
    await act(async () => {});
  }

  it('切目录不触发设置保存，记忆写进 localStorage', async () => {
    await mountFilesTab();
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home/user');

    await goUp();
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home');

    expect(mocks.saveSettings).not.toHaveBeenCalled();
    const stored = JSON.parse(
      localStorage.getItem(FILE_MANAGER_PATH_MEMORY_STORAGE_KEY) ?? '{}',
    );
    expect(stored.byConnection['cfg-1']).toBe('/home');
  });

  it('重新进入文件页时，本机记忆优先于旧设置里的目录', async () => {
    await mountFilesTab();
    await goUp();
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home');

    act(() => root.unmount());
    root = createRoot(container);
    mocks.sftpListDir.mockClear();
    await mountFilesTab();

    // 设置里记的仍是 /home/user，但本机记忆是 /home。
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home');
  });

  it('本机没有记录时，沿用旧设置里该连接的目录', async () => {
    await mountFilesTab();
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home/user');
    expect(localStorage.getItem(FILE_MANAGER_PATH_MEMORY_STORAGE_KEY)).not.toBeNull();
    expect(mocks.saveSettings).not.toHaveBeenCalled();
  });
});

/**
 * 起始目录读不了（serv00 这类共享主机的普通用户没有 `/` 的读权限，或记住的目录已被删）
 * 时改去家目录，而不是停在一条 Permission denied 上。
 */
describe('起始目录读不了时改去家目录', () => {
  const denied = { kind: 'Ssh', message: 'SSH error: 读取目录失败: Permission denied' };

  it('起始目录被拒：自动进入家目录并正常列出，不留错误条', async () => {
    mocks.sftpListDir.mockImplementation(async (_s: string, path: string) => {
      if (path === '/home/user') throw denied;
      return [DIR, FILE];
    });
    await mountFilesTab();
    await act(async () => {});

    expect(mocks.sftpHomeDir).toHaveBeenCalledWith('s1');
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/usr/home/u');
    expect(container.textContent).not.toContain('加载失败');
    const stored = JSON.parse(
      localStorage.getItem(FILE_MANAGER_PATH_MEMORY_STORAGE_KEY) ?? '{}',
    );
    expect(stored.byConnection['cfg-1']).toBe('/usr/home/u');
  });

  it.each([
    ['删除', FILE], ['重命名', FILE], ['压缩', DIR], ['解压', { ...FILE, name: 'a.zip' }],
  ] as const)('传输刷新失败回退家目录，不能将已打开的「%s」确认套到同名条目', async (label, entry) => {
    mocks.sftpListDir.mockResolvedValue([entry]);
    await mountFilesTab();
    await click(findByLabel(`${entry.name} 的更多操作`));
    await click(findBodyButton(label));
    const panel = () => document.querySelector('[role="dialog"]:not(.mobile-sheet-exit), [data-compress-dir]');
    expect(panel()).not.toBeNull();
    mocks.sftpListDir.mockRejectedValueOnce(denied);
    await putTransfer('refresh', {
      kind: 'upload', remotePath: '/home/user/b.txt', status: 'done', finishedAt: Date.now(),
    });
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/usr/home/u');
    expect(container.querySelector(`[data-file-name="${entry.name}"]`)).not.toBeNull();
    // 压缩面板也负责取消运行中的任务，不能强制卸载或将源目录改成家目录下的同名项。
    if (label === '压缩') expect(panel()?.getAttribute('data-compress-dir')).toBe('/home/user/docs');
    else expect(panel()).toBeNull();
  });

  it('会话断开后重新进入同一目录，不再展示断开前的删除确认', async () => {
    await mountFilesTab();
    await click(findByLabel(`${FILE.name} 的更多操作`));
    await click(findBodyButton('删除'));
    const dialog = () => document.querySelector('[role="dialog"]:not(.mobile-sheet-exit)');
    expect(dialog()?.textContent).toContain('确认删除');
    await act(async () => { useSessionStore.setState({ sessions: { s1: { ...SESSION, status: 'disconnected' } } }); });
    await act(async () => { useSessionStore.setState({ sessions: { s1: SESSION } }); });
    expect(container.querySelector('[data-file-name="a.txt"]')).not.toBeNull();
    expect(dialog()).toBeNull();
  });

  it('家目录也读不了：显示原始错误，不循环重试', async () => {
    mocks.sftpListDir.mockRejectedValue(denied);
    await mountFilesTab();
    await act(async () => {});

    expect(container.textContent).toContain('加载失败');
    // 起始目录一次 + 家目录一次，之后不再反复尝试。
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(2);
    expect(container.textContent).not.toContain('空目录');
    mocks.sftpListDir.mockResolvedValueOnce([]);
    await click(findByLabel('刷新'));
    expect(container.textContent).toContain('空目录');
  });

  it('取不到家目录（返回的就是失败的目录）：显示原始错误', async () => {
    mocks.sftpHomeDir.mockResolvedValue('/home/user');
    mocks.sftpListDir.mockRejectedValue(denied);
    await mountFilesTab();
    await act(async () => {});

    expect(container.textContent).toContain('加载失败');
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
  });
});

/**
 * 文件页 vs 标签页兜底：返回键的优先级。
 *
 * backHandler 是 LIFO 栈，而 React 同一 commit 里子组件的 useEffect 先于父组件的
 * useEffect 执行。若 App 的「切回终端页」也在 useEffect 里注册，切回文件页那一次
 * 提交就会把它压在文件页「回上一级」之上 —— 第一次返回跳终端页（而不是回上级）。
 */
describe('返回键：文件页优先于标签页兜底', () => {
  it('从终端页切回文件页后，第一次返回是回上一级', async () => {
    await mountFilesTab();
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home/user');
    expect(activeTabLabel()).toContain('文件');

    let consumed = false;
    await act(async () => {
      consumed = window.__marcelHandleBack?.() ?? false;
    });
    await act(async () => {});

    expect(consumed).toBe(true);
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home');
    expect(activeTabLabel()).toContain('文件');
  });

  it('在文件页内导航过一次（handler 重新注册）后仍回上一级', async () => {
    await mountFilesTab();

    const pathButton = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'home',
    );
    expect(pathButton).toBeTruthy();
    await click(pathButton as HTMLButtonElement);
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home');

    await act(async () => {
      window.__marcelHandleBack?.();
    });
    await act(async () => {});

    expect(activeTabLabel()).toContain('文件');
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/');
  });

  it('在根目录（没有上一级）时返回键仍然切回终端页', async () => {
    setRememberedPath(undefined);
    await mountFilesTab();
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/');

    await act(async () => {
      window.__marcelHandleBack?.();
    });
    await act(async () => {});

    expect(activeTabLabel()).toContain('终端');
  });
});

/**
 * 传输成功后必须就地可见：顶部活动条只认 active/cancelling，条目一到 done
 * 就整条消失，用户既不知道成没成，也拿不到文件落点。
 */
describe('传输完成提示', () => {
  it('下载完成后展示「已下载到」本地路径，并能复制该路径', async () => {
    await mountFilesTab();
    await putTransfer('d1', {
      status: 'done',
      statusText: 'a.txt 下载完成',
      finishedAt: Date.now(),
    });

    expect(container.textContent).toContain('已下载到 /local/a.txt');
    await click(findButton('复制路径'));
    expect(mocks.writeText).toHaveBeenCalledWith('/local/a.txt');
  });

  it('上传完成后展示「已上传到」远端路径', async () => {
    await mountFilesTab();
    await putTransfer('u1', {
      kind: 'upload',
      status: 'done',
      statusText: 'a.txt 上传完成',
      remotePath: '/home/user/a.txt',
      finishedAt: Date.now(),
    });

    expect(container.textContent).toContain('已上传到 /home/user/a.txt');
  });

  it('跨会话和手机文件夹的完成提示能区分保存位置，不展示文档 URI', async () => {
    await mountFilesTab();
    await putTransfer('peer', {
      status: 'done', finishedAt: Date.now(), localPath: '/srv/a.txt',
      peer: { peerId: 's2', peerName: '乙机' },
    });
    expect(container.textContent).toContain('已复制到 乙机 · /srv/a.txt');
    await putTransfer('phone', {
      status: 'done', finishedAt: Date.now(), localPath: 'content://documents/123',
      phoneFolder: '报表',
    });
    expect(container.textContent).toContain('已下载到手机 · 报表 · a.txt');
    expect(container.textContent).not.toContain('content://');
  });

  it('其他会话写入已浏览的目录后，查看位置会刷新并定位，别处写入不刷新', async () => {
    await mountFilesTab();
    mocks.sftpListDir.mockClear();
    const incoming = {
      sessionId: 's2', peer: { peerId: 's1', peerName: '甲机' },
      status: 'done' as const, finishedAt: Date.now(),
    };
    await putTransfer('elsewhere', { ...incoming, localPath: '/elsewhere/b.txt' });
    expect(mocks.sftpListDir).not.toHaveBeenCalled();
    await switchTab('Agent');
    await putTransfer('here', { ...incoming, localPath: '/home/user/b.txt' });
    expect(mocks.sftpListDir).not.toHaveBeenCalled();
    mocks.sftpListDir.mockResolvedValueOnce([{ ...FILE, name: 'b.txt' }]);
    await act(async () => {
      useFileNavStore.getState().push({
        sessionId: 's1', path: '/home/user/b.txt', isDir: false, size: 12, intent: 'reveal',
      });
      requestMobileTab('files');
    });
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
    expect(mocks.sftpListDir).toHaveBeenCalledWith('s1', '/home/user');
    expect(container.querySelector('[data-file-name="b.txt"]')?.getAttribute('aria-current')).toBe('true');
  });

  it('只在本机环境匹配时刷新接收目录，系统文件编辑返回也能看到更新', async () => {
    useSessionStore.setState({ sessions: { s1: { ...SESSION, linuxId: 'target' } } });
    await mountFilesTab();
    mocks.sftpListDir.mockClear();
    for (const linuxId of ['other', 'target']) {
      await putTransfer(linuxId, {
        sessionId: 's2', linux: { linuxId, linuxName: 'Debian' },
        status: 'done', finishedAt: Date.now(), localPath: '/home/user/b.txt',
      });
    }
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(2);
  });

  it('不补播历史完成记录（陈旧条目不提示）', async () => {
    await mountFilesTab();
    await putTransfer('d-old', {
      status: 'done',
      statusText: 'a.txt 下载完成',
      finishedAt: Date.now() - 10 * 60 * 1000,
    });

    expect(container.textContent).not.toContain('已下载到');
  });

  it('失败仍然走错误条，不误报成功', async () => {
    await mountFilesTab();
    await putTransfer('d2', {
      status: 'error',
      statusText: '下载失败：网络中断',
      finishedAt: Date.now(),
    });

    expect(container.textContent).toContain('下载失败：网络中断');
    expect(container.textContent).not.toContain('已下载到');
  });
});

/**
 * 断连态的错误提示：失败常常正是断线那一刻产生的，早退分支
 * （「连接已断开」空状态）不能把错误横幅一起挡掉。
 */
describe('断连时错误可见', () => {
  it('连接断开后仍能看到传输失败原因', async () => {
    await mountFilesTab();

    await act(async () => {
      useSessionStore.setState({
        sessions: { s1: { ...SESSION, status: 'disconnected' } },
      });
    });
    expect(container.textContent).toContain('连接已断开');

    // 「会话已断开，任务已跳过」这类失败只在断连后产生 —— 用 ready 才有的
    // sessionId 去扫 store 是扫不到的，必须按当前会话真实 id 扫
    await putTransfer('d3', {
      status: 'error',
      statusText: '会话已断开，任务已跳过',
      finishedAt: Date.now(),
    });

    expect(container.textContent).toContain('会话已断开，任务已跳过');
  });

  it('失败先到、掉线后到，提示也不会被清掉', async () => {
    await mountFilesTab();
    await putTransfer('d4', {
      status: 'error',
      statusText: '下载失败：网络中断',
      finishedAt: Date.now(),
    });
    expect(container.textContent).toContain('下载失败：网络中断');

    await act(async () => {
      useSessionStore.setState({
        sessions: { s1: { ...SESSION, status: 'disconnected' } },
      });
    });

    expect(container.textContent).toContain('连接已断开');
    expect(container.textContent).toContain('下载失败：网络中断');
  });
});

/**
 * 目录在移动端「点按 = 进入」，永远不会成为 selectedEntry，于是单选操作条里的
 * 压缩 / 重命名对目录是死代码。长按进入的选择模式（单选）必须补上这两个动作。
 */
describe('长按单选的文件和目录操作', () => {
  it('大目录能定位屏外文件，切回保留滚动与选择，长按和全选覆盖整个目录', async () => {
    mocks.sftpListDir.mockResolvedValue(Array.from({ length: 2000 }, (_, i) => ({
      ...FILE, name: 'log-' + i + '.txt',
    })));
    await mountFilesTab();
    const list = container.querySelector<HTMLElement>('.mono-file-list')!;
    const scroller = list.parentElement!;
    expect(list.querySelectorAll('[data-file-name]').length).toBeLessThan(100);
    expect(list.textContent).not.toContain('log-1500.txt');
    await act(async () => {
      useFileNavStore.getState().push({
        sessionId: 's1', path: '/home/user/log-1500.txt', isDir: false, size: 12, intent: 'reveal',
      });
    });
    const target = list.querySelector<HTMLElement>('[data-file-name="log-1500.txt"]')!;
    expect(target.getAttribute('aria-current')).toBe('true');
    expect(target.getAttribute('aria-posinset')).toBe('1501');
    expect(target.getAttribute('aria-setsize')).toBe('2000');
    expect(container.textContent).not.toContain('已选');
    const top = scroller.scrollTop;
    expect(top).toBeGreaterThan(0);
    await longPress({ ...FILE, name: 'log-1500.txt' });
    expect(container.textContent).toContain('已选 1 个');
    await switchTab('终端');
    expect(list.querySelectorAll('[data-file-name]')).toHaveLength(0);
    await switchTab('文件');
    expect(scroller.scrollTop).toBe(top);
    expect(list.textContent).toContain('log-1500.txt');
    expect(container.textContent).toContain('已选 1 个');
    await click(findButton('全选'));
    expect(container.textContent).toContain('已选 2000 个');
    act(() => {
      scroller.scrollTop = 0;
      scroller.dispatchEvent(new Event('scroll'));
    });
    await click(findButton('log-0.txt'));
    expect(container.textContent).toContain('已选 1999 个');
  });

  async function longPress(entry: SftpFileEntry) {
    const row = [...container.querySelectorAll('button')].find((b) =>
      b.textContent?.includes(entry.name),
    );
    expect(row, `未找到「${entry.name}」行`).toBeTruthy();
    await act(async () => {
      row!.dispatchEvent(
        new MouseEvent('contextmenu', { bubbles: true, cancelable: true }),
      );
    });
    await act(async () => {});
  }

  async function openFilePlugin(entry: SftpFileEntry, fromMenu = false) {
    vi.spyOn(localPlugins, 'listPluginUi').mockResolvedValue([{
      pluginId: 'test.files', pluginName: '文件助手', revision: 'r4',
      hostOperations: ['files.upload', 'files.download', 'files.preview', 'files.rename', 'files.list'],
      contribution: {
        id: 'send', slot: 'files.menu', label: '文件处理',
        view: { kind: 'stack', children: [
          { kind: 'host', operation: 'files.upload', label: '发送' },
          { kind: 'host', operation: 'files.download', label: '取回' },
          { kind: 'host', operation: 'files.preview', label: '查看内容' },
          { kind: 'host', operation: 'files.rename', label: '改名', input: '新名称.txt' },
          { kind: 'host', operation: 'files.list', label: '列目录' },
        ] },
      },
    }]);
    await act(async () => root.render(<PluginUiProvider mobile><MobileApp /></PluginUiProvider>));
    await switchTab('文件');
    if (fromMenu) {
      await click(findByLabel(entry.name + ' 的更多操作'));
    } else {
      await longPress(entry);
    }
    await act(async () => {
      findBodyButton('文件处理').click();
      await import('./MobilePluginShell');
    });
    expect(container.textContent).not.toContain('已选 1 个');
  }

  it('手机行尾菜单上传使用系统文档名和手选文件夹，插件看不到手机 URI', async () => {
    mocks.pickUpload.mockResolvedValue('content://private/42');
    await openFilePlugin(DIR, true);
    await click(findBodyButton('申请上传文件'));
    expect(document.querySelector('[data-plugin-host-prompt]')?.textContent).toContain('docs');
    expect(mocks.pickUpload).not.toHaveBeenCalled();
    await click(findBodyButton('允许一次'));
    expect(mocks.pickUpload).toHaveBeenCalledOnce();
    expect(mocks.uploadFile).toHaveBeenCalledWith('content://private/42', 'x', '/home/user/docs/x', expect.any(Function));
    mocks.sftpListDir.mockClear();
    await act(async () => mocks.uploadFile.mock.calls[0][3]());
    expect(mocks.sftpListDir).toHaveBeenCalledWith('s1', '/home/user');
    expect(document.body.textContent).not.toContain('content://private');
    expect(document.body.textContent).toContain('上传已加入传输中心');
  });

  it.each(['允许', '重连', '撤权', '取消'])('手机长按改名只提交确认过的文件和新名称，确认时%s', async (result) => {
    mocks.invoke.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_files_prepare') return {
        host: 'host', username: 'user', port: 22, stamp: 'private-stamp', protected: true,
      };
      if (cmd === 'plugin_ui_check_host' && result === '撤权') {
        throw { kind: 'PluginConflict', message: '插件已更改' };
      }
      if (cmd === 'plugin_files_operation') return '已重命名';
    });
    await openFilePlugin(FILE);
    await click(findBodyButton('重命名远程项目'));
    const request = mocks.invoke.mock.calls.find(([cmd]) => cmd === 'plugin_files_prepare')?.[1].request;
    expect(request).toMatchObject({
      id: 'test.files', revision: 'r4', entry: 'send', sessionId: 's1', path: '/home/user/a.txt',
      input: '新名称.txt', operation: 'files.rename', isDirectory: false, size: 12,
    });
    const prompt = document.querySelector('[data-plugin-host-prompt]')?.textContent;
    expect(prompt).toContain('/home/user/a.txt');
    expect(prompt).toContain('新名称.txt');
    expect(prompt).toContain('受保护路径');
    expect(prompt).not.toContain('private-stamp');
    const sent = () => mocks.invoke.mock.calls.filter(([cmd]) => cmd === 'plugin_files_operation');
    expect(sent()).toHaveLength(0);
    mocks.sftpListDir.mockClear();
    if (result === '重连') {
      await act(async () => {
        useSessionStore.setState({ sessions: { s1: { ...SESSION, connectionEpoch: 2 } } });
      });
    } else {
      await click(findBodyButton(result === '取消' ? '取消' : '允许一次'));
    }
    if (result === '允许') {
      expect(sent()).toEqual([['plugin_files_operation', { request, stamp: 'private-stamp' }]]);
      expect(mocks.sftpListDir).toHaveBeenCalledWith('s1', '/home/user');
      expect(document.body.textContent).toContain('已重命名');
    } else expect(sent()).toHaveLength(0);
    expect(mocks.sftpRename).not.toHaveBeenCalled();
  });

  it('目录上的插件不能直接打开或下载整棵目录', async () => {
    await openFilePlugin(DIR);
    for (const label of ['申请下载文件', '打开文件预览']) {
      await click(findBodyButton(label));
      expect(document.querySelector('[data-plugin-host-prompt]')).toBeNull();
      expect(document.body.textContent).toContain('请选择普通文件');
    }
    expect(mocks.save).not.toHaveBeenCalled();
    expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
    expect(container.querySelector('[data-editor-path]')).toBeNull();
  });

  it.each(['允许', '切页', '重连', '返回', '撤权', '取消'])('手机长按文件经插件下载，选择保存位置后%s', async (result) => {
    let finish!: (path: string | null) => void;
    mocks.save.mockReturnValue(new Promise<string | null>((done) => { finish = done; }));
    await openFilePlugin(FILE);
    await click(findBodyButton('申请下载文件'));
    expect(mocks.save).not.toHaveBeenCalled();
    await click(findBodyButton('允许一次'));
    expect(mocks.save).toHaveBeenCalledWith({ title: '下载', defaultPath: FILE.name });
    if (result === '切页') await switchTab('终端');
    if (result === '返回') await act(async () => {
      expect(window.__marcelHandleBack?.()).toBe(true);
    });
    if (result === '重连') await act(async () => {
      useSessionStore.setState({ sessions: { s1: { ...SESSION, connectionEpoch: 2 } } });
    });
    if (result === '撤权') mocks.invoke.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_ui_check_host') throw { kind: 'PluginConflict', message: '插件已更改' };
    });
    await act(async () => finish(result === '取消' ? null : 'content://private/89'));
    if (result === '允许') {
      expect(mocks.enqueueTransfer).toHaveBeenCalledOnce();
      expect(mocks.enqueueTransfer.mock.calls[0][0]).toMatchObject({
        sessionId: 's1', fileName: FILE.name, remotePath: '/home/user/a.txt', localPath: 'content://private/89',
      });
      expect(document.body.textContent).toContain('下载已加入传输中心');
    } else {
      expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
    }
    expect(document.body.textContent).not.toContain('content://private');
  });

  it('手机插件文本预览交由原编辑器处理，不向插件提供文件内容', async () => {
    await openFilePlugin(FILE);
    await click(findBodyButton('打开文件预览'));
    expect(container.querySelector('[data-editor-path]')).toBeNull();
    await click(findBodyButton('允许一次'));
    expect(container.querySelector('[data-editor-path]')?.getAttribute('data-editor-path')).toBe('/home/user/a.txt');
    expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
    expect(mocks.sftpWriteFile).not.toHaveBeenCalled();
  });

  it('长按与行尾菜单共用单项插件，打开信息卡不下载文件，多选时收回入口', async () => {
    const owner = { pluginId: 'example.files', pluginName: '文件助手', revision: 'r1' };
    vi.spyOn(localPlugins, 'listPluginUi').mockResolvedValue([
      { ...owner, contribution: {
        id: 'inspect', slot: 'files.menu', key: 'txt', label: '传输助手',
        view: { kind: 'text', text: '已选 {{context.size}} 字节' },
      } },
      { ...owner, contribution: {
        id: 'estimate', slot: 'files.preview', key: 'txt', mode: 'wrap', label: '大小',
        inline: { kind: 'stack', children: [
          { kind: 'content' },
          { kind: 'text', text: '传输估算 {{context.extension}} {{context.size}}' },
        ] },
      } },
    ]);
    await act(async () => root.render(<PluginUiProvider mobile><MobileApp /></PluginUiProvider>));
    await switchTab('文件');
    expect(container.textContent).not.toContain('传输估算');
    await longPress(FILE);
    expect(findByLabel('插件操作')).toBeTruthy();
    await longPress(DIR);
    expect(container.querySelector('[aria-label="插件操作"]')).toBeNull();
    await longPress(DIR);
    await click(findByLabel('插件操作'));
    expect(container.textContent).not.toContain('已选 1 个');
    expect(document.body.textContent).toContain('传输估算 txt 12');
    expect(document.body.textContent).toContain('.txt · 12 B');
    await act(async () => {
      findBodyButton('传输助手').click();
      await import('./MobilePluginShell');
    });
    expect(document.body.textContent).toContain('已选 12 字节');
    expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
    expect(mocks.sftpWriteFile).not.toHaveBeenCalled();
  });

  it.each(['/home/user', '/'])('在 %s 长按目录后侧滑先退出选择模式', async (path) => {
    setRememberedPath(path);
    await mountFilesTab();
    await longPress(DIR);
    expect(container.textContent).toContain('已选 1 个');

    await act(async () => {
      window.__marcelBackStart?.(0, 100, 0);
      expect(getBackDiagnostics().topHadPreview).toBe(false);
      window.__marcelBackCancel?.();
    });
    expect(container.textContent).toContain('已选 1 个');

    await act(async () => {
      window.__marcelBackStart?.(0, 100, 0);
      window.__marcelBackProgress?.(0.8, 0, 100, 200);
      expect(window.__marcelHandleBack?.()).toBe(true);
    });
    expect(container.textContent).not.toContain('已选');
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', path);
    expect(activeTabLabel()).toContain('文件');

    await act(async () => {
      expect(window.__marcelHandleBack?.()).toBe(true);
    });
    if (path === '/') {
      expect(activeTabLabel()).toContain('终端');
    } else {
      expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home');
    }
  });

  it('退出选择并打开重命名时，返回先关闭重命名面板', async () => {
    await mountFilesTab();
    await longPress(DIR);
    await click(findButton('重命名'));
    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog?.textContent).toContain('重命名');

    await act(async () => {
      expect(window.__marcelHandleBack?.()).toBe(true);
    });
    expect(dialog?.classList.contains('mobile-sheet-exit')).toBe(true);
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home/user');
  });

  it('长按 Debian 文件能看到下载和外部打开，取消下载不传输', async () => {
    mocks.linuxControl.mockResolvedValue({ state: 'ready' });
    useSessionStore.setState({ sessions: { s1: { ...SESSION, linuxId: 'guest' } } });
    mocks.save.mockResolvedValueOnce(null);
    await mountFilesTab();
    await longPress(FILE);
    expect(findButton('复制到…')).toBeTruthy();
    expect(findButton('用其他应用打开')).toBeTruthy();
    await click(findButton('下载'));
    expect(mocks.save).toHaveBeenCalledTimes(1);
    expect(mocks.save).toHaveBeenCalledWith({ title: '下载', defaultPath: FILE.name });
    expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
    expect(container.textContent).not.toContain('已选 1 个');
    expect(container.textContent).not.toContain('失败');
  });

  it('长按目录 → 单选操作条给出「压缩」，打开的是该目录', async () => {
    await mountFilesTab();
    await longPress(DIR);

    expect(container.textContent).toContain('已选 1 个');
    expect(container.textContent).not.toContain('下载');
    await click(findButton('压缩'));

    expect(
      container.querySelector('[data-compress-dir]')?.getAttribute(
        'data-compress-dir',
      ),
    ).toBe('/home/user/docs');
    // 压缩面板接管后选择模式收尾，避免操作条和面板叠着
    expect(container.textContent).not.toContain('已选 1 个');
  });

  it('长按目录 → 重命名按目录路径调用 sftpRename', async () => {
    await mountFilesTab();
    await longPress(DIR);

    await click(findButton('重命名'));
    const input = document.body.querySelector(
      'input[type="text"]',
    ) as HTMLInputElement | null;
    expect(input?.value).toBe('docs');

    const setter = Object.getOwnPropertyDescriptor(
      window.HTMLInputElement.prototype,
      'value',
    )!.set!;
    await act(async () => {
      setter.call(input, 'docs2');
      input!.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click(findBodyButton('确定'));

    expect(mocks.sftpRename).toHaveBeenCalledWith(
      's1',
      '/home/user/docs',
      '/home/user/docs2',
    );
  });

  it('选中多个条目时不提供单项动作（压缩只对单个目录）', async () => {
    await mountFilesTab();
    await longPress(DIR);
    await click(findButton('全选'));

    expect(container.textContent).toContain('已选 2 个');
    expect(container.textContent).not.toContain('下载');
    expect(
      [...container.querySelectorAll('button')].some(
        (b) => b.textContent === '压缩',
      ),
    ).toBe(false);
    expect(
      [...container.querySelectorAll('button')].some(
        (b) => b.textContent === '重命名',
      ),
    ).toBe(false);
  });
});

/**
 * 上传 / 下载是调度器里两条独立 lane，桌面两端可并行；
 * 用一个总布尔禁用会把另一条道白白堵死。
 */
describe('浏览其他会话的文件', () => {
  it('在终端切换会话不重绘已浏览的目录，再进入时仍能操作原来的文件', async () => {
    const readName = vi.fn(() => 'a.txt');
    mocks.sftpListDir.mockResolvedValue([
      {
        ...FILE,
        get name() {
          return readName();
        },
      },
    ]);
    useSessionStore.setState({
      sessions: { s1: SESSION, s2: { ...SESSION, id: 's2', configId: 'cfg-2' } },
    });
    await mountFilesTab();
    expect(readName).toHaveBeenCalled();
    await switchTab('终端');
    await act(async () => activateMobileSession('s2', 'terminal'));
    readName.mockClear();
    await act(async () => activateMobileSession('s1', 'terminal'));
    expect(readName).not.toHaveBeenCalled();

    await switchTab('文件');
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
    await click(findButton('a.txt'));
    expect(container.querySelector('[data-editor-path="/home/user/a.txt"]')).toBeTruthy();
  });

  it('终端还在服务器时，外部打开和下载都使用从「位置」浏览的 Debian 文件', async () => {
    mocks.linuxControl.mockResolvedValue({
      state: 'ready', environments: [{ id: 'guest', name: 'Debian', phase: 'running' }],
    });
    useSessionStore.setState({
      sessions: { s1: SESSION, local: { ...SESSION, id: 'local', configId: 'linux:guest', linuxId: 'guest', connectionId: 'Debian' } },
    });
    await mountFilesTab();
    await click(findByLabel('切换文件位置'));
    const guest = [...document.body.querySelectorAll('button')].find(
      (button) => button.textContent === 'Debian' && !button.closest('.hidden'),
    );
    expect(guest).toBeTruthy();
    await click(guest!);
    expect(useMobileSessions.getState().fileView).toEqual({ owner: 's1', target: 'local' });
    const more = [...container.querySelectorAll<HTMLButtonElement>('button[aria-label="a.txt 的更多操作"]')]
      .find((button) => !button.closest('.hidden'));
    expect(more).toBeTruthy();
    await click(more!);
    await click(findBodyButton('用其他应用打开'));
    expect(mocks.linuxControl).toHaveBeenCalledWith({ action: 'viewFile', id: 'guest', path: '/root/a.txt' });
    expect(mocks.save).not.toHaveBeenCalled();
    expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
    await click(more!);
    await click(findBodyButton('下载'));
    expect(mocks.enqueueTransfer).toHaveBeenCalledWith(
      expect.objectContaining({ sessionId: 'local', remotePath: '/root/a.txt' }), undefined,
    );
    expect(useSessionStore.getState().activeSessionId).toBe('s1');
    await click(findButton('返回当前会话'));
  });

  it('组件失联且只有一个 SSH 会话时，从位置仍能管理已有手机授权', async () => {
    mocks.linuxControl.mockResolvedValue({ state: 'unreachable', hasPhoneFolders: true });
    await mountFilesTab();
    await click(findByLabel('切换文件位置'));
    await click(findBodyButton('管理手机文件夹'));
    expect(document.body.textContent).toContain('仍可移除手机文件夹授权');
    expect(document.body.textContent).not.toContain('添加手机文件夹');
    expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
  });

  it('切换位置只切文件，原来的终端与目录保持不变', async () => {
    localStorage.setItem(FILE_MANAGER_PATH_MEMORY_STORAGE_KEY, JSON.stringify({byConnection:{'cfg-2':'/srv'}}));
    useSessionStore.setState({
      sessions: {s1: SESSION, s2: {...SESSION, id: 's2', configId: 'cfg-2', connectionId: '另一台机器'}},
    });
    await mountFilesTab();
    await click(findByLabel('切换文件位置'));
    const row = [...document.body.querySelectorAll('button')].find(
      (button) => button.textContent === '另一台机器' && !button.closest('.hidden'),
    );
    expect(row).toBeTruthy();
    await click(row!);
    expect(useSessionStore.getState().activeSessionId).toBe('s1');
    expect(mocks.sftpListDir).toHaveBeenCalledWith('s2', '/srv');
    await switchTab('终端');
    await switchTab('文件');
    await click(findButton('返回当前会话'));
    expect(useMobileSessions.getState().fileView).toBeUndefined();
    expect(useSessionStore.getState().activeSessionId).toBe('s1');
    expect(container.querySelector('[aria-label="切换文件位置"]')).toBeTruthy();
    expect(container.textContent).toContain('user');
  });
});

describe('手机文件列表排序插件', () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it('定位点文件时撤下旧焦点，显示点文件后只高亮实际目标', async () => {
    mocks.sftpListDir.mockResolvedValue([FILE, { ...FILE, name: '.private' }]);
    await mountFilesTab();
    const reveal = (name: string) => act(async () => {
      useFileNavStore.getState().push({ sessionId: 's1', path: `/home/user/${name}`, isDir: false, size: 12, intent: 'reveal' });
    });
    const focused = () => container.querySelector<HTMLElement>('[data-file-name][aria-current="true"]');
    await reveal(FILE.name);
    expect(focused()?.dataset.fileName).toBe(FILE.name);
    await reveal('.private');
    expect(container.querySelector('[data-file-name=".private"]')).toBeNull();
    expect(focused()).toBeNull();
    await click(findByLabel('显示点文件'));
    expect(focused()?.dataset.fileName).toBe('.private');
    expect(focused()?.classList.contains('jump-flash')).toBe(false);
  });

  it('同一位置重排期间撤下旧行，排好后恢复原滚动位置，切目录不继承', async () => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    let finish!: () => void;
    const order = vi.fn().mockResolvedValue({ keys: DEFAULT_FILE_ORDER });
    mocks.invoke.mockImplementation(async (command, args) => {
      if (command === 'plugin_module_call' && args.id === 'marcel.files.order') return order();
    });
    mocks.sftpListDir.mockResolvedValue([DIR, ...Array.from({ length: 200 }, (_, i) => ({ ...FILE, name: `file-${i}` }))]);
    await mountFilesTab();
    const scroller = container.querySelector('.mono-file-list')!.parentElement!;
    const scroll = (top: number) => act(() => {
      scroller.scrollTop = top;
      scroller.dispatchEvent(new Event('scroll'));
    });
    scroll(6600);
    expect(scroller.querySelector('[data-file-name="file-99"]')).not.toBeNull();
    order.mockImplementationOnce(() => new Promise((resolve) => {
      finish = () => resolve({ keys: [{ field: 'name', descending: true }] });
    }));
    await click(findByLabel('刷新'));
    expect(scroller.querySelector('[data-file-name]')).toBeNull();
    // 模拟真实布局在列表折叠时回到顶部的滚动事件。
    scroll(0);
    await act(async () => finish());
    expect(scroller.scrollTop).toBe(6600);
    expect(scroller.querySelector('[data-file-name="file-99"]')?.getAttribute('aria-posinset')).toBe('101');
    scroll(200 * 66);
    await click(findButton(DIR.name));
    expect(scroller.scrollTop).toBe(0);
  });

  it('撤权时不保留旧行或操作面板，重试后使用当前选择，切目录等新列表而不拼旧名称', async () => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    const order = vi.fn().mockResolvedValueOnce({ keys: [{ field: 'modified', descending: true }] })
      .mockRejectedValueOnce({ kind: 'PluginConflict', message: '已撤销文件排序授权' })
      .mockResolvedValue({ keys: DEFAULT_FILE_ORDER });
    mocks.invoke.mockImplementation(async (command, args) => {
      if (command === 'plugin_module_call' && args.id === 'marcel.files.order') return order(args);
    });
    mocks.sftpListDir.mockResolvedValueOnce([
      { ...DIR, mtime: 20 }, { ...FILE, mtime: 50 }, { ...FILE, name: '.hidden', mtime: 100 },
    ]);
    const names = () => [...container.querySelectorAll<HTMLElement>('[data-file-name]')].map((e) => e.dataset.fileName);
    await mountFilesTab();
    expect(names()).toEqual([FILE.name, DIR.name]);
    expect(order).toHaveBeenCalledWith({
      id: 'marcel.files.order', requestId: expect.any(String), arguments: { showHidden: false, count: 2 },
    });
    await click(findByLabel('a.txt 的更多操作'));
    expect(order).toHaveBeenCalledTimes(1);
    await act(async () => localPlugins.publishPluginList());
    expect(container.textContent).toContain('已撤销文件排序授权');
    expect(names()).toEqual([]);
    await click(findButton('重试'));
    expect(names()).toEqual([DIR.name, FILE.name]);
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
    let finish!: () => void;
    mocks.sftpListDir.mockImplementationOnce(() => new Promise((resolve) => {
      finish = () => resolve([{ ...FILE, name: 'inner' }]);
    }));
    await click(findButton(DIR.name));
    expect(names()).toEqual([]);
    expect(container.querySelector('[aria-label="a.txt 的更多操作"]')).toBeNull();
    await act(async () => finish());
    expect(names()).toEqual(['inner']);
    expect(order).toHaveBeenCalledTimes(4);
  });
});

describe('手机文件传输插件', () => {
  const expected = {
    kind: 'fileTransfer', name: '传输助手', pluginId: 'transfer.local', selection: 'selected-1',
    sessionId: 's1', generation: '3', revision: 'revision-1',
  };
  const run = vi.fn();
  const check = vi.fn();
  beforeEach(() => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    run.mockReset().mockResolvedValue({ name: '确认后的名称.txt' });
    check.mockReset().mockResolvedValue(expected);
    mocks.invoke.mockImplementation(async (command, args) => {
      if (command === 'plugin_module_call' && args.id === 'marcel.files.order') return { keys: DEFAULT_FILE_ORDER };
      if (command === 'plugin_check_file_service') return check(args);
      if (command === 'plugin_file_service') return run(args);
    });
  });
  afterEach(() => { vi.unstubAllGlobals(); });

  it('上传只传系统文档名，确认后保留原 SAF URI 和目标目录', async () => {
    mocks.pickUpload.mockResolvedValue('content://documents/private');
    await mountFilesTab();
    await click(findButton('上传'));
    expect(run).not.toHaveBeenCalled();
    await click(findBodyButton('分享文件名'));
    expect(run).toHaveBeenCalledWith({
      expected, requestId: expect.any(String), input: { name: 'x', direction: 'upload' },
    });
    expect(document.body.textContent).not.toContain('content://documents/');
    expect(mocks.uploadFile).not.toHaveBeenCalled();
    await click(findBodyButton('使用新名称'));
    expect(check).toHaveBeenLastCalledWith({ expected, sessionId: 's1', kind: 'fileTransfer' });
    expect(mocks.uploadFile).toHaveBeenCalledWith(
      'content://documents/private', '确认后的名称.txt', '/home/user/确认后的名称.txt', undefined, undefined,
    );
  });

  it.each(['允许', '撤权', '重连'])('下载建议仅作用于默认名，系统保存框返回后%s', async (choice) => {
    let save!: (path: string) => void;
    mocks.save.mockImplementationOnce(() => new Promise((resolve) => { save = resolve; }));
    await mountFilesTab();
    await click(findByLabel('a.txt 的更多操作'));
    await click(findBodyButton('下载'));
    expect(run).not.toHaveBeenCalled();
    await click(findBodyButton('分享文件名'));
    expect(run).toHaveBeenCalledWith({
      expected, requestId: expect.any(String), input: { name: 'a.txt', direction: 'download' },
    });
    expect(mocks.save).not.toHaveBeenCalled();
    await click(findBodyButton('使用新名称'));
    expect(mocks.save).toHaveBeenCalledWith({ title: '下载', defaultPath: '确认后的名称.txt' });
    if (choice === '撤权') check.mockRejectedValueOnce({ kind: 'PluginConflict', message: '授权已撤销' });
    if (choice === '重连') await act(async () => {
      useSessionStore.setState({ sessions: { s1: { ...SESSION, connectionEpoch: 42 } } });
    });
    await act(async () => save('content://phone/document'));
    if (choice === '允许') {
      expect(mocks.enqueueTransfer).toHaveBeenCalledWith(expect.objectContaining({
        remotePath: '/home/user/a.txt', localPath: 'content://phone/document',
        sessionId: 's1', fileName: '确认后的名称.txt',
      }), undefined);
    } else {
      expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
      if (choice === '撤权') expect(document.body.textContent).toContain('授权已撤销');
    }
  });
});

describe('上传 / 下载互不阻塞', () => {
  it('上传进行中时下载入口仍可用（反之亦然）', async () => {
    await mountFilesTab();
    await putTransfer('u-active', {
      kind: 'upload',
      status: 'active',
      statusText: '正在上传 a.txt ...',
    });

    expect(findButton('上传').disabled).toBe(true);

    // 文件行尾「⋯」打开条目操作面板（面板挂在 body 上）
    await click(findByLabel('a.txt 的更多操作'));
    expect(findBodyButton('下载').disabled).toBe(false);
  });

  it('下载进行中时上传按钮仍可用', async () => {
    await mountFilesTab();
    await putTransfer('d-active', {
      kind: 'download',
      status: 'active',
      statusText: '正在下载 a.txt ...',
    });

    expect(findButton('上传').disabled).toBe(false);
  });
});

/**
 * 点按不能改变布局：曾经「点一下选中、再点一下打开」，选中会在列表上方插出一条
 * 操作栏把整张列表顶下去，第二次点按就落在别的文件上。现在点一下就办事，
 * 操作入口收进行尾「⋯」面板。
 */
describe('点按直接打开，不引入位移', () => {
  it.each([
    ['服务器', undefined],
    ['Debian', 'guest'],
  ] as const)('%s 文件在组件就绪时仍叫下载，直接选手机位置', async (_, linuxId) => {
    mocks.linuxControl.mockResolvedValue({ state: 'ready' });
    useSessionStore.setState({ sessions: { s1: { ...SESSION, linuxId } } });
    await mountFilesTab();
    await click(findByLabel('a.txt 的更多操作'));
    expect(findBodyButton('复制到…')).toBeTruthy();
    expect(document.body.textContent?.includes('用其他应用打开')).toBe(!!linuxId);
    const download = findBodyButton('下载');
    expect(download.textContent).toBe('下载');
    await click(download);
    expect(document.body.textContent).not.toContain('复制到哪里');
    expect(mocks.save).toHaveBeenCalledTimes(1);
    expect(mocks.enqueueTransfer).toHaveBeenCalledWith(expect.objectContaining({
      kind: 'download', sessionId: 's1', remotePath: '/home/user/a.txt', localPath: 'content://phone/report',
    }), undefined);
  });

  it('多会话保留复制到其他位置，只有点手机文件才弹系统保存框', async () => {
    useSessionStore.setState({ sessions: { s1: SESSION, s2: { ...SESSION, id: 's2', connectionId: 'peer' } } });
    await mountFilesTab();
    await click(findByLabel('a.txt 的更多操作'));
    expect(findBodyButton('下载').textContent).toBe('下载');
    await click(findBodyButton('复制到…'));
    expect(document.body.textContent).toContain('已连接的服务器');
    expect(mocks.save).not.toHaveBeenCalled();
    await click(findBodyButton('手机文件'));
    expect(mocks.save).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['archive.zip', 20, '无法编辑'],
    ['notes.txt', 10_000_000, '文件过大'],
    ['photo.jpg', 100_000_000, '图片过大'],
  ] as const)('点 Debian 中无法预览的 %s 显示外部打开和下载，未确认前不传输', async (name, size, reason) => {
    useSessionStore.setState({ sessions: { s1: { ...SESSION, linuxId: 'guest' } } });
    mocks.sftpListDir.mockResolvedValue([{ ...FILE, name, size }]);
    await mountFilesTab();
    await click(findButton(name));
    expect(document.body.textContent).toContain(reason);
    expect(document.body.textContent).not.toContain('请使用下载');
    expect(mocks.save).not.toHaveBeenCalled();
    expect(findBodyButton('用其他应用打开')).toBeTruthy();
    await click(findBodyButton('下载'));
    expect(mocks.save).toHaveBeenCalledWith({ title: '下载', defaultPath: name });
  });

  it('旧组件不支持外部打开时提示如何更新，不会自动下载副本', async () => {
    useSessionStore.setState({ sessions: { s1: { ...SESSION, linuxId: 'guest' } } });
    mocks.sftpListDir.mockResolvedValue([{ ...FILE, name: '报告.pdf' }]);
    await mountFilesTab();
    await click(findButton('报告.pdf'));
    mocks.linuxControl.mockRejectedValueOnce({ kind: 'Other', message: '请先覆盖安装新版 Marcel Linux 组件' });
    await click(findBodyButton('用其他应用打开'));
    expect(container.textContent).toContain('请先覆盖安装新版 Marcel Linux 组件');
    expect(mocks.save).not.toHaveBeenCalled();
    expect(mocks.enqueueTransfer).not.toHaveBeenCalled();
  });

  it('点一下文件就打开它，且列表上方不会冒出操作条', async () => {
    await mountFilesTab();
    const before = [...container.querySelectorAll('li')].map((li) => li.textContent);

    const row = [...container.querySelectorAll('li button')].find((b) =>
      b.textContent?.includes('a.txt'),
    );
    await click(row as HTMLButtonElement);

    expect(
      container.querySelector('[data-editor-path]')?.getAttribute('data-editor-path'),
    ).toBe('/home/user/a.txt');
    // 列表内容与顺序原封不动，也没有任何单项操作按钮冒出来
    expect([...container.querySelectorAll('li')].map((li) => li.textContent)).toEqual(
      before,
    );
    for (const label of ['重命名', '压缩', '解压', '删除']) {
      expect(
        [...container.querySelectorAll('button')].some(
          (b) => b.textContent === label,
        ),
      ).toBe(false);
    }
  });

  it('点一下目录就进入', async () => {
    await mountFilesTab();
    const row = [...container.querySelectorAll('li button')].find((b) =>
      b.textContent?.includes('docs'),
    );
    await click(row as HTMLButtonElement);
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('s1', '/home/user/docs');
  });

  it('行尾「⋯」给出该条目的操作：文件有下载、目录有压缩', async () => {
    await mountFilesTab();

    await click(findByLabel('a.txt 的更多操作'));
    expect(findBodyButton('下载')).toBeTruthy();
    expect(
      [...document.body.querySelectorAll('button')].some(
        (b) => b.textContent === '压缩',
      ),
    ).toBe(false);
    await click(findBodyButton('关闭'));

    await click(findByLabel('docs 的更多操作'));
    expect(findBodyButton('压缩')).toBeTruthy();
  });
});

/** 软链接的 is_file 在 lstat 语义下是 false —— 不能因此变成死按钮 */
describe('软链接打开', () => {
  const LINK: SftpFileEntry = {
    name: 'link.txt',
    is_dir: false,
    is_file: false,
    is_symlink: true,
    size: 12,
    mode: 0o777,
  };

  it('软链接用链接图标标出，并可进入「打开」流程', async () => {
    mocks.sftpListDir.mockResolvedValue([LINK]);
    await mountFilesTab();

    expect(container.querySelector('[data-kind="link"]')).toBeTruthy();
    expect(container.textContent).toContain('符号链接');

    const row = [...container.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('link.txt'),
    );
    await click(row as HTMLButtonElement);

    // 文本类软链接 → 打开编辑器（Mock 为空组件），不应静默无反应
    expect(container.textContent).not.toContain('无法打开');
  });

  it('特殊文件（非 is_file 非 is_symlink）给出明确提示', async () => {
    const FIFO: SftpFileEntry = {
      name: 'pipe',
      is_dir: false,
      is_file: false,
      is_symlink: false,
      size: 0,
      mode: 0o644,
    };
    mocks.sftpListDir.mockResolvedValue([FIFO]);
    await mountFilesTab();

    const row = [...container.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('pipe'),
    );
    await click(row as HTMLButtonElement);

    expect(container.textContent).toContain('不是普通文件');
  });
});

describe('复制 / 剪切 + 粘贴', () => {
  it('复制后在当前目录粘贴，重名落地名有提示，复制不清空剪贴板', async () => {
    await mountFilesTab();
    await click(findByLabel('a.txt 的更多操作'));
    await click(findBodyButton('复制'));

    expect(container.textContent).toContain('已复制「a.txt」');
    await click(findButton('粘贴到此处'));

    expect(mocks.sftpPasteEntry).toHaveBeenCalledWith(
      's1',
      '/home/user/a.txt',
      '/home/user',
      false,
    );
    expect(container.textContent).toContain('已另存为：「a (1).txt」');
    expect(useFileClipboardStore.getState().clipboard).not.toBeNull();
  });

  it('剪切粘贴成功后剪贴板作废', async () => {
    mocks.sftpPasteEntry.mockResolvedValueOnce('a.txt');
    await mountFilesTab();
    await click(findByLabel('a.txt 的更多操作'));
    await click(findBodyButton('剪切'));
    await click(findButton('粘贴到此处'));

    expect(mocks.sftpPasteEntry).toHaveBeenCalledWith(
      's1',
      '/home/user/a.txt',
      '/home/user',
      true,
    );
    expect(useFileClipboardStore.getState().clipboard).toBeNull();
  });

  it('剪贴板来自另一台服务器时粘贴按钮置灰', async () => {
    useFileClipboardStore.getState().set({
      sessionId: 'other',
      dir: '/x',
      items: [{ name: 'f', isDir: false }],
      cut: false,
    });
    await mountFilesTab();
    expect(findButton('粘贴到此处').disabled).toBe(true);
    expect(container.textContent).toContain('另一台服务器');
  });
});

// ── 宿主渲染收窄的计数断言 ──────────────────────────────────────────────
// 仅计数当前文件列表真正执行的渲染。连接状态标签只在断开时渲染，不能依赖别的用例留下的调用。
describe('传输进度与宿主重渲染', () => {
  it('进度 tick 不重渲染文件列表（宿主只订阅忙布尔与终态条目本体）', async () => {
    const renders = vi.spyOn(filesUi, 'filesListLoadingMode');
    await mountFilesTab();
    expect(renders).toHaveBeenCalled();

    await putTransfer('progress-tick', {
      status: 'active',
      written: 0,
      total: 100,
      statusText: '传输中',
    });
    const baseline = renders.mock.calls.length;

    for (let i = 1; i <= 20; i++) {
      await act(async () => {
        useTransferStore
          .getState()
          .updateItem('progress-tick', { written: i * 5, statusText: `传输中 ${i}` });
      });
    }
    expect(renders).toHaveBeenCalledTimes(baseline);
  });
});

/**
 * 从 Agent 对话点路径链接过来：用户得能看见结果、也得能回到原来的位置。
 * 编辑器 / 预览关闭、或「返回对话」，都回到对话页（Agent 页一直挂着，阅读位置还在）。
 */
describe('从 Agent 对话跳到文件：能回去', () => {
  const request = (intent: 'auto' | 'reveal') => {
    act(() => {
      useFileNavStore.getState().push({
        sessionId: 's1',
        path: '/home/user/a.txt',
        isDir: false,
        size: 12,
        intent,
        returnTo: 'agent',
      });
      requestMobileTab('files');
    });
  };

  async function startFromAgent(intent: 'auto' | 'reveal') {
    await act(async () => {
      root.render(<MobileApp />);
    });
    await switchTab('Agent');
    await act(async () => {
      request(intent);
    });
    await act(async () => {});
  }

  it('打开编辑器后关闭：直接回到对话页，不停在文件页', async () => {
    await startFromAgent('auto');
    expect(activeTabLabel()).toContain('文件');
    expect(container.querySelector('[data-editor-path="/home/user/a.txt"]')).toBeTruthy();

    await click(container.querySelector('[data-editor-close]') as HTMLElement);
    expect(activeTabLabel()).toContain('Agent');
    expect(container.querySelector('[data-editor-path]')).toBeNull();
  });

  it('只是在文件管理中显示：该行持久高亮、不进入选择模式，并给出「返回对话」', async () => {
    await startFromAgent('reveal');
    expect(activeTabLabel()).toContain('文件');
    const row = container.querySelector('[data-file-name="a.txt"]') as HTMLElement;
    expect(row.getAttribute('aria-current')).toBe('true');
    expect(row.className).toContain('bg-state-selected');
    expect(container.textContent).not.toContain('已选');
    expect(container.textContent).toContain('返回对话');

    await click(findButton('返回对话'));
    expect(activeTabLabel()).toContain('Agent');
    // 离开文件页后，返回条不能留到下次
    await switchTab('文件');
    expect(container.textContent).not.toContain('返回对话');
  });

  it('返回键先回对话（而不是先回上一级目录）', async () => {
    await startFromAgent('reveal');
    await act(async () => {
      window.__marcelHandleBack?.();
    });
    await act(async () => {});
    expect(activeTabLabel()).toContain('Agent');
  });

  it('用户自己换目录后，返回条与高亮都撤掉', async () => {
    await startFromAgent('reveal');
    expect(container.textContent).toContain('返回对话');
    await click(findButton('docs'));
    expect(container.textContent).not.toContain('返回对话');
    expect(container.querySelector('[aria-current="true"]')).toBeNull();
  });

  it('不是从别的页签来的（没有 returnTo）：没有返回条', async () => {
    await act(async () => {
      root.render(<MobileApp />);
    });
    await switchTab('文件');
    await act(async () => {
      useFileNavStore.getState().push({
        sessionId: 's1',
        path: '/home/user/a.txt',
        isDir: false,
        size: 12,
        intent: 'reveal',
      });
    });
    await act(async () => {});
    expect(container.textContent).not.toContain('返回对话');
    expect(container.querySelector('[data-file-name="a.txt"]')?.getAttribute('aria-current')).toBe('true');
  });
});
