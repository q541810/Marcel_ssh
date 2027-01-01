// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { PluginUiProvider } from '@/components/plugins/PluginUiProvider';
import * as localPlugins from '@/lib/localPlugins';
import { useSessionStore } from '@/stores/sessionStore';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
(globalThis as Record<string, unknown>).ResizeObserver = class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  open: vi.fn(),
  uploadFile: vi.fn(),
  sftpListDir: vi.fn(),
  sftpHomeDir: vi.fn(),
  sftpRemove: vi.fn(),
  sftpMkdir: vi.fn(),
  sftpCreateFile: vi.fn(),
  sftpWriteFile: vi.fn(),
  sendCdToTerminal: vi.fn(),
}));

vi.mock('@/components/terminal/TerminalInstanceManager', () => ({
  terminalInstanceManager: { get: vi.fn(() => undefined) },
}));
// jsdom 没有真实布局。给文件面板足够宽度，确保这些动作都走可见的目录树。
vi.mock('@/hooks/useContainerWidth', () => ({ useContainerWidth: () => 900 }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke: mocks.invoke,
}));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: mocks.open, save: vi.fn() }));
vi.mock('@tauri-apps/plugin-fs', () => ({ stat: vi.fn() }));
vi.mock('@/lib/tauri', () => ({
  sftpListDir: mocks.sftpListDir,
  sftpHomeDir: mocks.sftpHomeDir,
  sftpMkdir: mocks.sftpMkdir,
  sftpRemove: mocks.sftpRemove,
  sftpRemoveViaShell: vi.fn(),
  sftpRename: vi.fn(),
  sftpReadFile: vi.fn(),
  sftpCreateFile: mocks.sftpCreateFile,
  sftpWriteFile: mocks.sftpWriteFile,
  sftpExtractArchive: vi.fn(),
}));
vi.mock('@/lib/fileShellActions', () => ({
  sendCdToTerminal: mocks.sendCdToTerminal,
}));
vi.mock('@/hooks/useSftpUpload', () => ({
  useSftpUpload: () => ({ uploadFile: mocks.uploadFile, pickFolder: vi.fn(), uploadFolder: vi.fn() }),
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
      workspaceLayout: { agentOpen: true },
    },
    loaded: true,
    update: vi.fn(async () => {}),
  };
  return {
    useSettingsStore: Object.assign(
      (selector: (s: typeof stub) => unknown) => selector(stub),
      { getState: () => stub },
    ),
  };
});

const FileManagerPanel = (await import('@/components/sftp/FileManagerPanel')).default;

const dir = (name: string) => ({
  name,
  is_dir: true,
  is_file: false,
  is_symlink: false,
  size: 0,
  mode: 0o755,
});

let container: HTMLDivElement;
let root: Root;

async function mount() {
  await act(async () => {
    root.render(<FileManagerPanel sessionId="sess-1" connectionKey="conn-1" />);
  });
  await act(async () => {});
}

const treeRow = (path: string) =>
  container.querySelector<HTMLElement>(`[role="treeitem"][data-tree-path="${path}"]`)!;

async function retryTreeRow(path: string) {
  const retry = Array.from(treeRow(path).querySelectorAll('button')).find((b) => b.textContent === '重试')!;
  await act(async () => { retry.click(); });
}

async function enterPath(path: string) {
  await act(async () => { container.querySelector<HTMLElement>('[title="点击编辑路径"]')!.click(); });
  const input = container.querySelector<HTMLInputElement>('input[type="text"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, path);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => {
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  });
}

async function rightClick(path: string) {
  await act(async () => {
    treeRow(path).dispatchEvent(
      new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 30, clientY: 40 }),
    );
  });
}

const menuLabels = () =>
  Array.from(document.body.querySelectorAll('[role="menu"] button')).map((b) => b.textContent);

async function clickMenu(label: string) {
  const btn = Array.from(document.body.querySelectorAll<HTMLElement>('[role="menu"] button')).find(
    (b) => b.textContent === label,
  )!;
  await act(async () => {
    btn.click();
  });
}

beforeEach(() => {
  localStorage.clear();
  const session = { id: 'sess-1', status: 'connected' as const, connectionId: 'user@host:22', createdAt: '2026-01-01' };
  useSessionStore.setState({ sessions: {
    'sess-1': session, 'private-session': { ...session, id: 'private-session' },
  } });
  Object.values(mocks).forEach((m) => m.mockReset());
  mocks.sftpListDir.mockImplementation(async (_s: string, path: string) =>
    path === '/' ? [dir('etc'), dir('srv')] : [],
  );
  mocks.sftpHomeDir.mockResolvedValue('/home/u');
  mocks.sendCdToTerminal.mockResolvedValue(undefined);
  mocks.sftpRemove.mockResolvedValue(undefined);
  mocks.sftpMkdir.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  vi.restoreAllMocks();
  container.remove();
  document.body.innerHTML = '';
});

describe('桌面目录树：右键菜单与共享动作', () => {
  async function confirmHost() {
    const prompt = document.querySelector('[data-plugin-host-prompt]')!;
    const allow = [...prompt.querySelectorAll('button')].find((b) => b.textContent === '允许一次')!;
    await act(async () => {
      // 在 portal 确认时按下鼠标不能被文件右键菜单当作点了外面。
      allow.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
      allow.click();
    });
  }

  it.each([
    ['files.list', '读取所选目录列表', ''],
    ['files.mkdir', '新建远程文件夹', '新建'],
    ['files.rename', '重命名远程项目', '新名'],
  ] as const)('目录树 %s 先申请临时授权，再核对实际目标，改动后同步列表和树', async (operation, label, input) => {
    let changed = false;
    mocks.sftpListDir.mockImplementation(async (_session, path) => {
      if (path === '/') return [dir(changed && operation === 'files.rename' ? '新名' : 'etc')];
      return changed && operation === 'files.mkdir' ? [dir('新建')] : [];
    });
    mocks.invoke.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_ui_grant_once') return 'once';
      if (cmd === 'plugin_files_prepare') return {
        host: 'verified', username: 'u', port: 22, stamp: 'nonce', protected: false,
      };
      if (cmd === 'plugin_files_operation') {
        changed = operation !== 'files.list';
        return changed ? '操作成功' : '[{"name":"已同意的文件","size":42}]';
      }
    });
    vi.spyOn(localPlugins, 'listPluginUi').mockResolvedValue([{
      pluginId: 'test.files', pluginName: '文件助手', revision: 'r3',
      requestableOperations: [operation],
      contribution: {
        id: 'dir', slot: 'files.menu', key: 'folder', label: '目录操作',
        view: { kind: 'host', operation, label: '申请', input },
      },
    }]);
    await act(async () => root.render(
      <PluginUiProvider mobile={false}>
        <FileManagerPanel sessionId="sess-1" connectionKey="conn-1" />
      </PluginUiProvider>,
    ));
    await act(async () => { treeRow('/etc').click(); });
    await rightClick('/etc');
    await act(async () => {
      await clickMenu('目录操作插件 · 文件助手');
      await import('@/components/plugins/DesktopPluginShell');
    });
    await act(async () => document.querySelector<HTMLButtonElement>('button[title="' + label + '"]')!.click());
    const calls = (cmd: string) => mocks.invoke.mock.calls.filter(([name]) => name === cmd);
    expect(calls('plugin_files_prepare')).toHaveLength(0);
    await act(async () => {
      [...document.querySelectorAll<HTMLButtonElement>('[data-plugin-host-prompt] button')]
        .find((b) => b.textContent === '允许申请一次')!.click();
    });
    expect(calls('plugin_ui_grant_once')[0][1]).toMatchObject({ operation, scope: 'sess-1' });
    const request = calls('plugin_files_prepare')[0][1].request;
    expect(request).toMatchObject({
      id: 'test.files', entry: 'dir', revision: 'r3', operation, sessionId: 'sess-1',
      path: '/etc', isDirectory: true, input, permit: 'once',
    });
    const prompt = document.querySelector('[data-plugin-host-prompt]')?.textContent;
    expect(prompt).toContain('/etc');
    expect(prompt).toContain('u@verified:22');
    if (input) expect(prompt).toContain(input);
    expect(calls('plugin_files_operation')).toHaveLength(0);
    mocks.sftpListDir.mockClear();
    await confirmHost();
    expect(calls('plugin_files_operation')).toEqual([['plugin_files_operation', { request, stamp: 'nonce' }]]);
    expect(calls('plugin_ui_release')).toEqual([['plugin_ui_release', { permit: 'once' }]]);
    if (operation === 'files.list') {
      expect(mocks.sftpListDir).not.toHaveBeenCalled();
      expect(document.body.textContent).toContain('已同意的文件');
    } else if (operation === 'files.mkdir') {
      expect(mocks.sftpMkdir).not.toHaveBeenCalled();
      expect(mocks.sftpListDir).toHaveBeenCalledWith('sess-1', '/etc');
      expect(treeRow('/etc/新建')).not.toBeNull();
    } else {
      expect(mocks.sftpListDir).toHaveBeenCalledWith('sess-1', '/新名');
      expect(treeRow('/etc')).toBeNull();
      expect(treeRow('/新名')).not.toBeNull();
    }
  });

  it('文件信息卡经确认后才获得单个文件名，传给插件的结果不含路径或服务器', async () => {
    const file = { ...dir('账本.TXT'), is_dir: false, is_file: true, size: 234 };
    mocks.sftpListDir.mockResolvedValue([file]);
    vi.spyOn(localPlugins, 'listPluginUi').mockResolvedValue([{
      pluginId: 'test.files', pluginName: '文件助手', revision: 'r3', hostOperations: ['files.selection'],
      contribution: {
        id: 'pick', slot: 'files.preview', key: 'txt', label: '核对', mode: 'wrap',
        inline: { kind: 'stack', children: [
          { kind: 'content' }, { kind: 'host', operation: 'files.selection', label: '取文件信息' },
          { kind: 'output' },
        ] },
      },
    }]);
    await act(async () => root.render(
      <PluginUiProvider mobile={false}>
        <FileManagerPanel sessionId="private-session" connectionKey="private-host" />
      </PluginUiProvider>,
    ));
    await enterPath('/private/secret');
    const row = container.querySelector<HTMLElement>('[data-file-name="账本.TXT"]')!;
    await act(async () => {
      row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
    });
    const card = document.querySelector('[data-sftp-plugin-preview]')!;
    expect(card.textContent).not.toContain('账本');
    await act(async () => card.querySelector<HTMLButtonElement>('button[title="获取所选文件信息"]')!.click());
    expect(document.querySelector('[data-plugin-host-prompt]')?.textContent).toContain('账本.TXT');
    expect(card.textContent).not.toContain('账本');
    await confirmHost();
    expect(mocks.invoke).toHaveBeenCalledWith('plugin_ui_check_host', {
      id: 'test.files', revision: 'r3', entry: 'pick', operation: 'files.selection',
    });
    expect(card.isConnected).toBe(true);
    expect(JSON.parse(card.querySelector('[role="status"]')!.textContent!)).toEqual({
      name: '账本.TXT', extension: 'txt', isDirectory: false, size: 234,
    });
    expect(JSON.stringify(mocks.invoke.mock.calls)).not.toContain('private');
  });

  it.each([false, true])('目录树插件只上传到手选目录，系统选择期间切目录 = %s', async (navigate) => {
    let send!: (file: string) => void;
    mocks.open.mockReturnValue(new Promise<string>((done) => { send = done; }));
    vi.spyOn(localPlugins, 'listPluginUi').mockResolvedValue([{
      pluginId: 'test.files', pluginName: '文件助手', revision: 'r3', hostOperations: ['files.upload'],
      contribution: {
        id: 'send', slot: 'files.menu', key: 'folder', label: '传送',
        view: { kind: 'host', operation: 'files.upload', label: '发往这里' },
      },
    }]);
    await act(async () => root.render(
      <PluginUiProvider mobile={false}>
        <FileManagerPanel sessionId="sess-1" connectionKey="conn-1" />
      </PluginUiProvider>,
    ));
    await rightClick('/etc');
    await act(async () => {
      await clickMenu('传送插件 · 文件助手');
      await import('@/components/plugins/DesktopPluginShell');
    });
    await act(async () => document.querySelector<HTMLButtonElement>('button[title="申请上传文件"]')!.click());
    expect(mocks.open).not.toHaveBeenCalled();
    expect(document.querySelector('[data-plugin-host-prompt]')?.textContent).toContain('etc');
    await confirmHost();
    expect(mocks.open).toHaveBeenCalledOnce();
    if (navigate) await enterPath('/srv');
    await act(async () => send('C:/private/plan.txt'));
    if (navigate) {
      expect(mocks.uploadFile).not.toHaveBeenCalled();
    } else {
      expect(mocks.uploadFile).toHaveBeenCalledWith('C:/private/plan.txt', 'plan.txt', '/etc/plan.txt', expect.any(Function));
      expect(mocks.invoke.mock.calls.filter(([name]) => name === 'plugin_ui_check_host').length).toBeGreaterThan(1);
      expect(document.body.textContent).toContain('上传已加入传输中心');
    }
    expect(document.body.textContent).not.toContain('C:/private');
  });

  it('按单项类型开放文件和目录操作，信息卡只使用大小与扩展名，停用后原菜单可用', async () => {
    const owner = { pluginId: 'example.files', pluginName: '文件助手', revision: 'r1' };
    const list = vi.spyOn(localPlugins, 'listPluginUi').mockResolvedValue([
      { ...owner, contribution: {
        id: 'folder', slot: 'files.menu', key: 'folder', label: '目录操作',
        view: { kind: 'text', text: '目录 {{context.isDirectory}}' },
      } },
      { ...owner, contribution: {
        id: 'zip', slot: 'files.menu', key: 'zip', label: '传输助手',
        view: { kind: 'text', text: '待传 {{context.size}} 字节' },
      } },
      { ...owner, contribution: {
        id: 'estimate', slot: 'files.preview', key: 'zip', label: '传输估算', mode: 'wrap',
        inline: { kind: 'stack', children: [
          { kind: 'content' },
          { kind: 'button', label: '计算用时', action: 'estimate' },
        ] },
      } },
    ]);
    const run = vi.spyOn(localPlugins, 'runPluginUi').mockResolvedValue({ output: '一秒', memoryBytes: 0, elapsedMs: 1 });
    const archive = { ...dir('private.ZIP'), is_dir: false, is_file: true, size: 1024 };
    mocks.sftpListDir.mockResolvedValue([dir('etc'), archive, { ...archive, name: 'second.zip', size: 99 }]);
    await act(async () => {
      root.render(
        <PluginUiProvider mobile={false}>
          <FileManagerPanel sessionId="private-session" connectionKey="private-host" />
        </PluginUiProvider>,
      );
    });
    await rightClick('/etc');
    expect(menuLabels().join('')).toContain('目录操作插件 · 文件助手');
    expect(menuLabels().join('')).not.toContain('传输助手');
    const archiveRow = container.querySelector<HTMLElement>('[data-file-name="private.ZIP"]')!;
    await act(async () => {
      archiveRow.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
    });
    const menu = document.querySelector<HTMLElement>('[data-sftp-plugin-preview]')!.parentElement!;
    expect(menu.textContent).toContain('.zip · 1.0 KB');
    expect(menu.textContent).toContain('传输助手');
    expect(menu.textContent).not.toContain('目录操作');
    expect(run).not.toHaveBeenCalled();
    const clickAction = async (label: string) => {
      const button = [...menu.querySelectorAll('button')].find((b) => b.textContent?.includes(label))!;
      await act(async () => button.click());
    };
    await clickAction('计算用时');
    expect(run).toHaveBeenCalledOnce();
    expect(JSON.parse(run.mock.calls[0][2])).toEqual({
      context: { extension: 'zip', isDirectory: false, size: 1024 }, values: {},
    });
    expect(menu.textContent).toContain('一秒');
    const second = container.querySelector<HTMLElement>('[data-file-name="second.zip"]')!;
    await act(async () => {
      second.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
    });
    expect(menu.textContent).toContain('.zip · 99 B');
    expect(menu.textContent).not.toContain('一秒');
    list.mockResolvedValue([]);
    await act(async () => localPlugins.publishPluginList([]));
    expect(menu.textContent).not.toContain('传输助手');
    expect(menu.querySelector('[data-sftp-plugin-preview]')).toBeNull();
    expect(menu.textContent).toContain('解压');
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(menu.isConnected).toBe(false);
    expect(mocks.sftpRemove).not.toHaveBeenCalled();
    expect(mocks.sftpWriteFile).not.toHaveBeenCalled();
  });

  it('树和右表首次进入同一路径只列一次；主动刷新会重新请求', async () => {
    await mount();
    expect(mocks.sftpListDir.mock.calls).toEqual([['sess-1', '/']]);
    await act(async () => { treeRow('/etc').click(); });
    expect(mocks.sftpListDir.mock.calls).toEqual([['sess-1', '/'], ['sess-1', '/etc']]);
    await act(async () => { container.querySelector<HTMLElement>('[title="刷新"]')!.click(); });
    expect(mocks.sftpListDir.mock.calls.filter((c) => c[1] === '/etc')).toHaveLength(2);
  });

  it.each(['/etc', '/etc/'])('当前目录 %s 刷新失败后，从树连续重试，成功时一次请求恢复树和右表', async (path) => {
    await mount();
    await enterPath(path);
    mocks.sftpListDir.mockRejectedValueOnce(new Error('临时断线'));
    await act(async () => { container.querySelector<HTMLElement>('[title="刷新"]')!.click(); });
    expect(container.textContent).toContain('加载失败：临时断线');
    mocks.sftpListDir.mockRejectedValueOnce(new Error('连接中'));
    await retryTreeRow('/etc');
    expect(container.textContent).toContain('加载失败：连接中');
    mocks.sftpListDir.mockClear().mockResolvedValueOnce([dir('restored')]);
    await retryTreeRow('/etc');
    expect(mocks.sftpListDir.mock.calls).toEqual([['sess-1', path]]);
    expect(treeRow('/etc/restored')).not.toBeNull();
    expect(container.querySelector('[data-file-name="restored"]')).not.toBeNull();
    expect(container.textContent).not.toContain('加载失败');
    expect(treeRow('/etc').textContent).not.toContain('重试');
  });

  it('重试中切到其他目录，旧结果只恢复对应树节点，不覆盖新目录右表', async () => {
    await mount();
    mocks.sftpListDir.mockRejectedValueOnce(new Error('临时断线'));
    await act(async () => { treeRow('/etc').click(); });
    let finish!: (items: ReturnType<typeof dir>[]) => void;
    mocks.sftpListDir.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await retryTreeRow('/etc');
    mocks.sftpListDir.mockResolvedValueOnce([dir('current')]);
    await act(async () => { treeRow('/srv').click(); });
    await act(async () => { finish([dir('restored')]); });
    expect(treeRow('/etc/restored')).not.toBeNull();
    expect(container.querySelector('[data-file-name="current"]')).not.toBeNull();
    expect(container.querySelector('[data-file-name="restored"]')).toBeNull();
  });

  it('路径栏相对目录不复用同名绝对路径的读取，两处返回各自内容', async () => {
    await mount();
    mocks.sftpListDir.mockImplementation(async (_id, path) => [dir(path === 'etc' ? 'relative' : 'absolute')]);
    await enterPath('etc');
    expect(mocks.sftpListDir).toHaveBeenCalledWith('sess-1', 'etc');
    expect(container.querySelector('[data-file-name="relative"]')).not.toBeNull();
    expect(treeRow('/etc/relative')).toBeNull();
  });

  it('树重试绝对路径时，不刷新路径栏里同名的相对路径', async () => {
    await mount();
    mocks.sftpListDir.mockImplementation(async (_id, path) => {
      throw new Error(path === 'etc' ? '必须使用绝对路径' : '临时断线');
    });
    await enterPath('etc');
    expect(container.textContent).toContain('必须使用绝对路径');
    mocks.sftpListDir.mockClear().mockResolvedValueOnce([dir('absolute')]);
    await retryTreeRow('/etc');
    expect(mocks.sftpListDir.mock.calls).toEqual([['sess-1', '/etc']]);
    expect(treeRow('/etc/absolute')).not.toBeNull();
    expect(container.textContent).toContain('必须使用绝对路径');
    expect(container.querySelector('[data-file-name="absolute"]')).toBeNull();
  });

  it('读取时切换显示隐藏文件不会重发，右表与树按最新设置展示同一份结果', async () => {
    await mount();
    let finish!: (items: ReturnType<typeof dir>[]) => void;
    mocks.sftpListDir.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await act(async () => { treeRow('/etc').click(); });
    await act(async () => { container.querySelector<HTMLElement>('[title="显示隐藏文件"]')!.click(); });
    await act(async () => { finish([dir('.new')]); });
    expect(mocks.sftpListDir.mock.calls.filter((c) => c[1] === '/etc')).toHaveLength(1);
    expect(treeRow('/etc/.new')).not.toBeNull();
    expect(container.querySelector('[data-file-name=".new"]')).not.toBeNull();
  });

  it('删除父目录后同名子目录重新读取，不接收旧目录迟到的内容', async () => {
    await mount();
    mocks.sftpListDir.mockResolvedValueOnce([dir('child')]);
    await act(async () => { treeRow('/etc').querySelector('button')!.click(); });
    let finish!: (items: ReturnType<typeof dir>[]) => void;
    mocks.sftpListDir.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await act(async () => { treeRow('/etc/child').querySelector('button')!.click(); });
    await rightClick('/etc');
    await clickMenu('删除');
    const confirm = Array.from(document.body.querySelectorAll('button')).find((b) => b.textContent === '确认删除')!;
    // 父目录刷新时服务端已重新创建同名目录。
    await act(async () => { confirm.click(); });
    mocks.sftpListDir.mockResolvedValueOnce([dir('child')]);
    await act(async () => { treeRow('/etc').click(); });
    mocks.sftpListDir.mockResolvedValueOnce([dir('new')]);
    await act(async () => { treeRow('/etc/child').click(); });
    await act(async () => { finish([dir('old')]); });
    expect(mocks.sftpListDir.mock.calls.filter((c) => c[1] === '/etc/child')).toHaveLength(2);
    expect(treeRow('/etc/child/new')).not.toBeNull();
    expect(treeRow('/etc/child/old')).toBeNull();
    expect(container.querySelector('[data-file-name="new"]')).not.toBeNull();
  });

  it('展开节点时进入可共用在途请求；后发刷新先完成，迟到的旧内容不能覆盖树或右表', async () => {
    await mount();
    let finish!: (items: ReturnType<typeof dir>[]) => void;
    mocks.sftpListDir.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await act(async () => { treeRow('/etc').querySelector('button')!.click(); });
    await act(async () => { treeRow('/etc').click(); });
    expect(mocks.sftpListDir.mock.calls.filter((c) => c[1] === '/etc')).toHaveLength(1);
    // 工具栏刷新此时禁用，新建文件夹成功仍会主动刷新。
    await act(async () => { container.querySelector<HTMLElement>('[title="新建文件夹"]')!.click(); });
    const input = container.querySelector<HTMLInputElement>('[placeholder="新文件夹名称"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'new');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    mocks.sftpListDir.mockResolvedValueOnce([dir('new')]);
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    await act(async () => { finish([dir('old')]); });
    expect(treeRow('/etc/new')).not.toBeNull();
    expect(treeRow('/etc/old')).toBeNull();
    expect(container.querySelector('[data-file-name="new"]')).not.toBeNull();
    expect(container.querySelector('[data-file-name="old"]')).toBeNull();
  });

  it('目录节点右键：弹出菜单，不导航，行有高亮', async () => {
    await mount();
    await rightClick('/etc');
    // 菜单项与顺序固定（无剪贴板时没有「粘贴到此文件夹」）
    expect(menuLabels()).toEqual(['复制路径', '在终端中打开', '新建文件夹', '重命名', '删除']);
    expect(treeRow('/etc').className).toContain('bg-state-mid');
    // 右键没有导航：列表仍然是 `/`
    expect(mocks.sftpListDir.mock.calls.filter((c) => c[1] === '/etc')).toHaveLength(0);
  });

  it('根目录菜单没有重命名 / 删除', async () => {
    await mount();
    await rightClick('/');
    expect(menuLabels()).not.toContain('重命名');
    expect(menuLabels()).not.toContain('删除');
    expect(menuLabels()).toEqual(['复制路径', '在终端中打开', '新建文件夹']);
  });

  it('在终端中打开：往本会话终端发 cd 到该节点', async () => {
    await mount();
    await rightClick('/srv');
    await clickMenu('在终端中打开');
    expect(mocks.sendCdToTerminal).toHaveBeenCalledWith('sess-1', '/srv');
  });

  it('删除：先确认，确认后按绝对路径删除并刷新父目录', async () => {
    await mount();
    await rightClick('/etc');
    await clickMenu('删除');
    expect(mocks.sftpRemove).not.toHaveBeenCalled();
    const confirm = Array.from(document.body.querySelectorAll('button')).find(
      (b) => b.textContent === '确认删除',
    )!;
    const listsBefore = mocks.sftpListDir.mock.calls.length;
    await act(async () => {
      confirm.click();
    });
    expect(mocks.sftpRemove).toHaveBeenCalledWith('sess-1', '/etc', true);
    // 父目录 `/`（当前目录）被重新列出
    expect(mocks.sftpListDir.mock.calls.length).toBeGreaterThan(listsBefore);
  });

  it('新建文件夹：建在被点的节点下，而不是当前目录', async () => {
    await mount();
    await rightClick('/srv');
    await clickMenu('新建文件夹');
    const input = document.body.querySelector<HTMLInputElement>('input[placeholder="新文件夹名称"]')!;
    expect(container.textContent).toContain('在 /srv 下');
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(input, 'logs');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(mocks.sftpMkdir).toHaveBeenCalledWith('sess-1', '/srv/logs');
  });

  it.each([false, true])('新建文件只走独占创建，冲突=%s', async (conflict) => {
    if (conflict) mocks.sftpCreateFile.mockRejectedValueOnce(new Error('已存在同名文件'));
    await mount();
    await act(async () => container.querySelector<HTMLButtonElement>('button[title="新建文件"]')!.click());
    const input = container.querySelector<HTMLInputElement>('input[placeholder="新文件名称"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'notes.txt');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const listsBefore = mocks.sftpListDir.mock.calls.length;
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(mocks.sftpCreateFile).toHaveBeenCalledWith('sess-1', '/notes.txt');
    expect(mocks.sftpWriteFile).not.toHaveBeenCalled();
    if (conflict) {
      expect(container.textContent).toContain('已存在同名文件');
    } else {
      expect(mocks.sftpListDir.mock.calls.length).toBeGreaterThan(listsBefore);
    }
  });

  it('顶部有主目录快捷项', async () => {
    await mount();
    const home = container.querySelector('[data-row-key="home:/home/u"]');
    expect(home?.textContent).toContain('主目录');
  });
});
