// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiRegistration } from '@/lib/pluginUi';
import type { Session, SftpFileEntry } from '@/lib/types';
import { useSftpPluginHost } from './useSftpPluginHost';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const mocks = vi.hoisted(() => ({ invoke: vi.fn(), sessions: {} as Record<string, Session> }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke: mocks.invoke,
}));
vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: { getState: () => ({ settings: { privacyMode: true } }) },
}));
vi.mock('@/stores/sessionStore', () => ({
  useSessionStore: Object.assign(
    (selector: (state: typeof mocks) => unknown) => selector(mocks), { getState: () => mocks },
  ),
}));

const address = { host: 'private-host', port: 2222, username: 'u' };
const session: Session = {
  id: 's1', connectionId: 'u@private-host:2222', status: 'connected',
  connectionEpoch: 4, createdAt: 'today', sshTarget: address,
};
const file: SftpFileEntry = {
  name: 'a.png', is_file: true, is_dir: false, is_symlink: false, size: 12, mode: 0o644,
};
const folder = { ...file, name: 'docs', is_dir: true, is_file: false };
const entry: UiRegistration = {
  pluginId: 'test.files', pluginName: '文件助手', revision: 'r3',
  contribution: { id: 'item', slot: 'files.menu', label: '操作' },
};
type Options = Parameters<typeof useSftpPluginHost>[0];
let root: Root;
let current: ReturnType<typeof useSftpPluginHost>;
let options: Options;

function Panel(props: Options) {
  current = useSftpPluginHost(props);
  return null;
}
function mount(patch: Partial<Options> = {}) {
  options = { ...options, ...patch };
  act(() => root.render(<Panel {...options} />));
}

beforeEach(() => {
  root = createRoot(document.createElement('div'));
  mocks.sessions = { s1: session };
  mocks.invoke.mockReset().mockImplementation(async (cmd) => {
    if (cmd === 'plugin_files_prepare') return { ...address, stamp: 'ticket', protected: false };
    if (cmd === 'plugin_files_operation') return '已重命名';
    if (cmd === 'plugin_cancel') return true;
  });
  options = {
    sessionId: 's1', currentPath: '/home', loadedPath: '/home', entries: [file, folder],
    previewFile: null, editorOpen: false, openFile: vi.fn(), updatePreview: vi.fn(),
    uploadFile: vi.fn(), startDownload: vi.fn(), onUploaded: vi.fn(),
  };
});
afterEach(() => act(() => root.unmount()));

describe('文件操作只沿用当前手选项、对端和一次确认', () => {
  it('只开放当前类型可用的操作，拒绝链接、设备、根目录改名及本机/调试会话', () => {
    mount();
    expect(current.forFolder({ name: '/', path: '/', isDir: true })?.actions['files.rename']).toBeUndefined();
    expect(current.forEntry(file)?.actions['files.list']).toBeUndefined();
    expect(current.forEntry(file)?.actions['files.mkdir']).toBeUndefined();
    expect(current.forEntry({ ...folder, name: 'secret\nfolder' })?.actions['files.list']).toBeUndefined();
    for (const item of [
      { ...file, is_file: false }, { ...folder, is_symlink: true },
      { ...file, is_dir: true, mode: 0o140777 }, { ...folder, mode: 0o060660 },
    ]) {
      expect(current.forEntry(item)?.actions['files.rename']).toBeUndefined();
      expect(current.forEntry(item)?.actions['files.list']).toBeUndefined();
    }
    for (const active of [
      { ...session, id: 'debug-session:mock' }, { ...session, linuxId: 'local' },
      { ...session, sshTarget: { ...address, port: 0 } },
    ]) {
      mocks.sessions = { [active.id]: active };
      mount({ sessionId: active.id });
      const host = current.forEntry(folder)!;
      expect(host.actions['files.list']).toBeUndefined();
      expect(host.actions['files.mkdir']).toBeUndefined();
      expect(host.actions['files.rename']).toBeUndefined();
      expect(host.actions['files.selection']).toBeDefined();
    }
    expect(mocks.invoke).not.toHaveBeenCalled();
  });

  it('目录树项固定在点击时的路径，重新利用同一菜单对象不会改变目标', async () => {
    mount();
    const selection = { name: 'one', path: '/one', isDir: true };
    const host = current.forFolder(selection)!;
    selection.path = '/two';
    selection.name = 'two';
    await host.prepare!('files.list', new AbortController().signal, entry);
    expect(mocks.invoke.mock.calls[0][1].request.path).toBe('/one');
    mount({ currentPath: '/other', loadedPath: '/other' });
    expect(() => host.guard?.('files.list')).toThrow('文件位置已变化');
  });

  it('文件列表未载入或大小变化时不能把之前的选择套到新对象', async () => {
    mount({ loadedPath: '/old' });
    const host = current.forEntry(file)!;
    expect(() => host.guard?.('files.rename')).toThrow('所选项目已变化');
    mount({ loadedPath: '/home', entries: [{ ...file, size: 99 }] });
    await expect(host.prepare!('files.rename', new AbortController().signal, entry, undefined, 'x'))
      .rejects.toThrow('所选项目已变化');
    expect(mocks.invoke).not.toHaveBeenCalled();
  });

  it('预览改名核对实际地址，隐藏隐私信息，不能换名称、换授权或重复提交', async () => {
    const previewFile = { name: file.name, path: '/outside/a.png', size: file.size };
    mount({ previewFile });
    const host = current.forPreview!;
    const submission = {
      input: 'b.png', permit: 'granted', signal: new AbortController().signal, entry, verify: vi.fn(),
    };
    const prepare = () => host.prepare!('files.rename', submission.signal, entry, 'granted', 'b.png');
    mocks.invoke.mockResolvedValueOnce({ ...address, host: 'other', stamp: 'different' });
    await expect(prepare()).rejects.toThrow('重新确认');
    const action = (await prepare())!;
    expect(action.target).not.toContain(address.host);
    expect(action.target).not.toContain('2222');
    await expect(action.perform({ ...submission, input: 'another.png' })).rejects.toThrow('重新确认');
    await expect(action.perform({ ...submission, permit: 'other' })).rejects.toThrow('重新确认');
    await expect(action.perform(submission)).resolves.toBe('已重命名');
    expect(options.updatePreview).toHaveBeenCalledWith({ name: 'b.png', path: '/outside/b.png', size: file.size });
    expect(options.onUploaded).toHaveBeenCalledWith('/outside');
    await expect(action.perform(submission)).rejects.toThrow('所选项目已变化');
    expect(mocks.invoke.mock.calls.filter(([cmd]) => cmd === 'plugin_files_operation')).toHaveLength(1);
  });

  it('取消已发出的列目录请求，晚到的结果不交回表单', async () => {
    mount();
    const host = current.forEntry(folder)!;
    const controller = new AbortController();
    const action = (await host.prepare!('files.list', controller.signal, entry))!;
    let finish!: (json: string) => void;
    mocks.invoke.mockReturnValueOnce(new Promise<string>((resolve) => { finish = resolve; }));
    const result = action.perform({ input: '', signal: controller.signal, entry, verify: vi.fn() });
    const { requestId } = mocks.invoke.mock.calls[0][1].request;
    controller.abort();
    expect(mocks.invoke).toHaveBeenCalledWith('plugin_cancel', { requestId });
    finish('[{"name":"hidden"}]');
    await expect(result).rejects.toThrow('操作已取消');
    expect(options.onUploaded).not.toHaveBeenCalled();
  });
});
