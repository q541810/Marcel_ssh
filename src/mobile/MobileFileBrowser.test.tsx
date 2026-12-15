// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import MobileFileBrowser from './MobileFileBrowser';
import MobileLinuxSharing from './MobileLinuxSharing';
import MobilePhoneFolders from './MobilePhoneFolders';
import { useLinuxStore } from '@/stores/linuxStore';
import type { LinuxEnvironment } from '@/lib/tauri';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const mocks = vi.hoisted(() => ({
  sftpListDir: vi.fn(),
  sftpHomeDir: vi.fn(),
  phoneFolders: vi.fn(),
  linuxControl: vi.fn(),
}));
vi.mock('@/lib/tauri', () => mocks);
vi.mock('@/lib/mobileBridge', () => ({
  withForegroundKeepAlive: (_: boolean, run: () => unknown) => run(),
}));
vi.mock('./ui/MobileSheet', () => ({
  default: ({
    title,
    open,
    children,
    footer,
  }: {
    title: string;
    open: boolean;
    children: ReactNode;
    footer: ReactNode;
  }) =>
    open ? (
      <section>
        <h2>{title}</h2>
        {children}
        {footer}
      </section>
    ) : null,
}));

const folder = { id: 'grant', name: '项目', writable: true, available: true };
const guest: LinuxEnvironment = { id: 'env', name: '开发', phase: 'stopped' };
const phone = { kind: 'phone' as const, folder };
const file = {
  id: 'opaque%20id',
  name: '报告.txt',
  directory: false,
  size: 60,
};
const dir = { id: 'another:provider/id', name: '子目录', directory: true };
const peer = {
  kind: 'peer' as const,
  peer: { peerId: 'other', peerName: '工作机' },
};
const runtime = {
  state: 'ready' as const,
  capabilities: ['sharedDocuments', 'phoneMount'],
  environments: [guest],
};
const pick = vi.fn();
const close = vi.fn();
const base = { sessionId: 'main', onPick: pick, onClose: close };

let target: HTMLDivElement;
let root: Root;

async function render(element: ReactNode) {
  await act(async () => {
    root.render(element);
  });
}
function button(label: string) {
  const result = [...target.querySelectorAll('button')].find(
    (b) => b.textContent?.includes(label) || b.ariaLabel === label,
  );
  expect(result, label).toBeTruthy();
  return result!;
}
async function click(label: string) {
  await act(async () => {
    button(label).click();
  });
}

beforeEach(() => {
  vi.resetAllMocks();
  useLinuxStore.setState({ runtime, busy: false, error: undefined });
  mocks.linuxControl.mockResolvedValue(runtime);
  target = document.createElement('div');
  document.body.appendChild(target);
  root = createRoot(target);
});
afterEach(() => {
  act(() => root.unmount());
  target.remove();
});

describe('位置选择和读写边界', () => {
  it('浏览 Debian 时点外部打开只查看选定文件，不会复制到当前服务器', async () => {
    mocks.sftpListDir.mockResolvedValue([
      { name: '报告.pdf', is_file: true, is_dir: false, is_symlink: false, size: 66, mode: 0o644 },
    ]);
    await render(<MobileFileBrowser {...base} location={{ kind: 'linux', env: guest }} mode="open" />);
    await click('用其他应用打开');
    expect(mocks.linuxControl).toHaveBeenCalledWith({ action: 'viewFile', id: guest.id, path: '/root/报告.pdf' });
    expect(pick).not.toHaveBeenCalled();
    expect(mocks.phoneFolders).not.toHaveBeenCalled();
  });
  it('手机目录按不透明的子文档 ID 导航，打开和上传是两个动作', async () => {
    mocks.phoneFolders
      .mockResolvedValueOnce({ entries: [dir], writable: true })
      .mockResolvedValueOnce({ entries: [file], writable: true })
      .mockResolvedValueOnce({})
      .mockResolvedValueOnce({ uri: 'content://chosen', name: file.name });
    await render(<MobileFileBrowser {...base} location={phone} mode="open" />);
    await click('子目录');
    expect(mocks.phoneFolders).toHaveBeenLastCalledWith({
      op: 'children',
      id: folder.id,
      entry: dir.id,
    });
    await click('打开');
    expect(mocks.phoneFolders).toHaveBeenLastCalledWith({
      op: 'view',
      id: folder.id,
      entry: file.id,
    });
    expect(pick).not.toHaveBeenCalled();
    await click('报告.txt');
    expect(mocks.phoneFolders).toHaveBeenLastCalledWith({
      op: 'select',
      id: folder.id,
      entry: file.id,
    });
    expect(pick).toHaveBeenCalledWith({
      phoneFolder: folder.name,
      name: file.name,
      path: 'content://chosen',
    });
    expect(mocks.sftpListDir).not.toHaveBeenCalled();
  });

  it('只读目录和同名文件不会偷偷覆盖，切换到可写目录后由系统返回实际名称', async () => {
    mocks.phoneFolders
      .mockResolvedValueOnce({ entries: [dir], writable: false })
      .mockResolvedValueOnce({
        entries: [file, { ...dir, id: 'nested' }],
        writable: true,
      })
      .mockResolvedValueOnce({ entries: [], writable: true })
      .mockResolvedValueOnce({ name: '报告 (1).txt', uri: 'content://saved' });
    await render(
      <MobileFileBrowser {...base} location={phone} mode="save" defaultName={file.name} />,
    );
    expect(button('保存到这里').disabled).toBe(true);
    expect(target.textContent).toContain('只读');
    await click('子目录');
    expect(button('保存到这里').disabled).toBe(true);
    expect(target.textContent).toContain('同名');
    await click('子目录');
    await click('保存到这里');
    expect(mocks.phoneFolders).toHaveBeenLastCalledWith({
      op: 'create',
      id: folder.id,
      entry: 'nested',
      name: file.name,
    });
    expect(pick).toHaveBeenCalledWith({
      phoneFolder: folder.name,
      name: '报告 (1).txt',
      path: 'content://saved',
    });
  });

  it('服务器根目录无权读取时回到该会话自己的家目录', async () => {
    mocks.sftpListDir
      .mockRejectedValueOnce({ kind: 'Ssh', message: '无权限' })
      .mockResolvedValueOnce([]);
    mocks.sftpHomeDir.mockResolvedValue('/home/user');
    await render(
      <MobileFileBrowser {...base} mode="save" defaultName={file.name} location={peer} />,
    );
    expect(mocks.sftpHomeDir).toHaveBeenCalledWith('other');
    expect(mocks.sftpListDir).toHaveBeenLastCalledWith('other', '/home/user');
    await click('保存到这里');
    expect(pick).toHaveBeenCalledWith({
      ...peer.peer,
      path: '/home/user/报告.txt',
      name: file.name,
    });
  });

  it('添加自定义共享时只列目录，默认只读，明确保存后才应用', async () => {
    mocks.sftpListDir
      .mockResolvedValueOnce([
        { name: '项目', is_dir: true },
        { name: '秘密.txt', is_file: true },
      ])
      .mockResolvedValueOnce([]);
    useLinuxStore.setState({
      runtime: {
        ...runtime,
        environments: [{ ...guest, sharing: { enabled: true, folders: [] } }],
      },
    });
    await render(<MobileLinuxSharing id="env" onClose={close} />);
    expect(mocks.sftpListDir).not.toHaveBeenCalled();
    await click('添加其他文件夹');
    expect(target.textContent).not.toContain('秘密.txt');
    await click('项目');
    await click('选择这个文件夹');
    expect(mocks.linuxControl).not.toHaveBeenCalled();
    await click('保存');
    expect(mocks.linuxControl).toHaveBeenCalledWith({
      action: 'shareFolder',
      id: 'env',
      name: '项目',
      path: '/root/项目',
      mode: 'read',
    });
  });

  it('共享只显示实际目录，挂载点和链接不会被选中，状态刷新不重读列表', async () => {
    const env = { ...guest, mountPaths: ['/mnt/phone'] };
    mocks.sftpListDir.mockResolvedValue([
      { name: 'phone', is_dir: true },
      { name: '普通', is_dir: true },
      { name: '链接', is_dir: true, is_symlink: true },
    ]);
    const props = {
      ...base,
      initialPath: '/mnt',
      mode: 'directory' as const,
      onDirectory: vi.fn(),
    };
    await render(<MobileFileBrowser {...props} location={{ kind: 'linux', env }} />);
    await render(<MobileFileBrowser {...props} location={{ kind: 'linux', env: { ...env } }} />);
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
    expect(target.textContent).toContain('普通');
    expect(target.textContent).not.toContain('链接');
    expect(target.textContent).not.toContain('phone');
  });

  it('移除子目录入口时提醒用户父目录仍然可读', async () => {
    useLinuxStore.setState({
      runtime: {
        ...runtime,
        environments: [
          {
            ...guest,
            sharing: {
              enabled: true,
              folders: [
                { name: '全部资料', path: '/root', writable: false },
                { name: '项目', path: '/root/项目', writable: false },
              ],
            },
          },
        ],
      },
    });
    await render(<MobileLinuxSharing id="env" initialPath="/root/项目" onClose={close} />);
    await click('不显示');
    expect(target.textContent).toContain('通过「全部资料」仍可查看');
  });

  it('运行中不能切换挂载，停止时只更改选定环境', async () => {
    useLinuxStore.setState({
      runtime: { ...runtime, environments: [{ ...guest, phase: 'running' }] },
    });
    await render(<MobileLinuxSharing id="env" onClose={close} />);
    expect(button('挂载手机互传目录').disabled).toBe(true);
    await act(async () => {
      useLinuxStore.setState({ runtime });
    });
    await click('挂载手机互传目录');
    expect(mocks.linuxControl).toHaveBeenCalledWith({
      action: 'phoneMount',
      id: 'env',
      enabled: true,
    });
  });

  it('组件卸载后保留撤销入口，不能添加或打开目录', async () => {
    mocks.phoneFolders
      .mockResolvedValueOnce({ folders: [folder] })
      .mockResolvedValueOnce({})
      .mockResolvedValueOnce({ folders: [] });
    await render(<MobilePhoneFolders revokeOnly onClose={close} />);
    expect(target.textContent).not.toContain('添加手机文件夹');
    await click('移除 项目');
    expect(mocks.phoneFolders).toHaveBeenCalledTimes(1);
    await click('移除授权');
    expect(mocks.phoneFolders).toHaveBeenNthCalledWith(2, {
      op: 'forget',
      id: 'grant',
    });
    expect(target.textContent).toContain('手机里的文件仍然保留');
  });
});
