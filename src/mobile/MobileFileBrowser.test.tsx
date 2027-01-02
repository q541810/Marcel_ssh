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
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

// 驱动真实的 virtua，模拟不同高度的文件名和抽屉视口。
function measureSheet() {
  const observers = new Set<SizeObserver>();
  class SizeObserver implements ResizeObserver {
    readonly elements = new Set<HTMLElement>();
    constructor(readonly notify: ResizeObserverCallback) {
      observers.add(this);
    }
    observe(node: HTMLElement) { this.elements.add(node); }
    unobserve(node: HTMLElement) { this.elements.delete(node); }
    disconnect() { observers.delete(this); }
  }
  vi.stubGlobal('ResizeObserver', SizeObserver);
  vi.spyOn(HTMLElement.prototype, 'offsetParent', 'get').mockImplementation(function (this: HTMLElement) {
    return this.parentElement;
  });
  return async (normal = 60) => {
    for (let round = 0; round < 3; round++) {
      await act(async () => {
        for (const observer of observers) {
          const entries = [...observer.elements].map((node) => ({
            target: node,
            contentRect: new DOMRect(0, 0, 380, node.tagName === 'SECTION' ? 480
              : node.textContent?.includes('长文件') ? normal * 2 : normal),
            borderBoxSize: [],
            contentBoxSize: [],
            devicePixelContentBoxSize: [],
          }));
          observer.notify(entries, observer);
        }
      });
    }
  };
}

describe('大目录选择器', () => {
  const files = Array.from({ length: 3000 }, (_, i) => ({
    id: `grant:${i}%2Fdoc`,
    name: `item-${i}${i === 1 ? '-长文件' : ''}.txt`,
    directory: false,
    size: 1024,
  }));

  it('只挂载视口附近的行，重测换行和字号，滚动后保留焦点并按原文档 ID 选择', async () => {
    const measure = measureSheet();
    mocks.phoneFolders.mockResolvedValueOnce({ entries: [...files], writable: true })
      .mockResolvedValueOnce({ uri: 'content://chosen', name: 'selected' });
    await render(<MobileFileBrowser {...base} location={phone} mode="open" />);
    await measure();
    expect(target.querySelectorAll('button').length).toBeLessThan(150);
    const rowTop = (index: number) => parseFloat(button(files[index].name).parentElement!.parentElement!.style.top);
    expect(rowTop(2) - rowTop(1)).toBe(120);
    await measure(72);
    expect(rowTop(2) - rowTop(1)).toBe(144);
    const focused = button(files[4].name);
    act(() => focused.focus());
    const viewport = target.querySelector('section')!;
    viewport.scrollBy = (options: ScrollToOptions | number = {}, y?: number) => {
      viewport.scrollTop += typeof options === 'number' ? y ?? 0 : options.top ?? 0;
    };
    await act(async () => {
      viewport.scrollTop = 80000;
      viewport.dispatchEvent(new Event('scroll'));
    });
    await measure(72);
    expect(document.activeElement).toBe(focused);
    const next = button(files[5].name);
    act(() => focused.blur());
    expect(next.isConnected).toBe(true);
    expect(target.querySelectorAll('button').length).toBeLessThan(150);
    const rendered = target.textContent!;
    const selected = files.find((item, i) => i > 500 && i < 2800 && rendered.includes(item.name))!;
    expect(button(selected.name).parentElement?.classList.contains('pointer-events-auto')).toBe(true);
    await click(selected.name);
    expect(mocks.phoneFolders).toHaveBeenLastCalledWith({ op: 'select', id: folder.id, entry: selected.id });
  });

  it('保存时对屏外和隐藏文件都检查同名，切换可见性不会重新列目录', async () => {
    const measure = measureSheet();
    mocks.phoneFolders.mockResolvedValueOnce({
      entries: [...files, { ...file, name: '.hidden' }], writable: true,
    });
    await render(<MobileFileBrowser {...base} location={phone} mode="save" defaultName={files[2000].name} />);
    await measure();
    expect(target.textContent).not.toContain(files[2000].name);
    expect(button('保存到这里').disabled).toBe(true);
    const input = target.querySelector('input')!;
    function type(name: string) {
      act(() => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, name);
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
    }
    type('new.txt');
    expect(button('保存到这里').disabled).toBe(false);
    type('.hidden');
    expect(button('保存到这里').disabled).toBe(true);
    await click('显示点文件');
    await measure();
    expect(target.textContent).toContain('.hidden');
    expect(mocks.phoneFolders).toHaveBeenCalledTimes(1);
  });
});

describe('手机自绘文件浏览器排序', () => {
  it('手机授权目录保留毫秒精度，未知时间排最后，修改时间不交给插件', async () => {
    const invoke = vi.fn().mockResolvedValue({ keys: [{ field: 'modified', descending: true }] });
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
    mocks.phoneFolders.mockResolvedValueOnce({
      entries: [
        { ...file, id: 'missing', name: 'a.txt' },
        { ...file, id: 'older', name: 'b.txt', mtime: 1700000000001 },
        { ...file, id: 'newer', name: 'c.txt', mtime: 1700000000002 },
      ],
      writable: true,
    });
    await render(<MobileFileBrowser {...base} location={phone} mode="open" />);
    expect(target.textContent).toMatch(/c\.txt[\s\S]*b\.txt[\s\S]*a\.txt/);
    expect(invoke).toHaveBeenCalledWith('plugin_module_call', {
      id: 'marcel.files.order', requestId: expect.any(String), arguments: { count: 3, showHidden: false },
    }, undefined);
    expect(mocks.phoneFolders).toHaveBeenCalledTimes(1);
  });

  it('仅分享可见条目数，排序或切换点文件时不重读目录且仍按原始文档 ID 选择', async () => {
    const invoke = vi.fn().mockResolvedValue({ keys: [{ field: 'name', descending: true }] });
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
    const first = { ...file, name: 'file10' };
    const second = { ...dir, name: 'file2' };
    mocks.phoneFolders.mockResolvedValueOnce({
      entries: [second, first, { ...file, name: '.private', id: 'hidden' }], writable: true,
    }).mockResolvedValueOnce({ uri: 'content://chosen', name: first.name });
    await render(<MobileFileBrowser {...base} location={phone} mode="open" />);
    expect(target.textContent!.indexOf('file10')).toBeLessThan(target.textContent!.indexOf('file2'));
    expect(invoke).toHaveBeenCalledWith('plugin_module_call', {
      id: 'marcel.files.order', requestId: expect.any(String), arguments: { count: 2, showHidden: false },
    }, undefined);
    await click('显示点文件');
    expect(invoke).toHaveBeenLastCalledWith('plugin_module_call', {
      id: 'marcel.files.order', requestId: expect.any(String), arguments: { count: 3, showHidden: true },
    }, undefined);
    expect(mocks.phoneFolders).toHaveBeenCalledTimes(1);
    await click('file10');
    expect(mocks.phoneFolders).toHaveBeenLastCalledWith({ op: 'select', id: folder.id, entry: first.id });
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it('目录模式在排除链接、挂载点和文件后才计数，失败不能确认，重试不重复列出文件', async () => {
    const invoke = vi.fn().mockResolvedValueOnce({ keys: [{ field: 'invalid', descending: false }] })
      .mockResolvedValue({ keys: [{ field: 'name', descending: false }] });
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke });
    const env = { ...guest, mountPaths: ['/root/mount'] };
    const baseDir = { is_dir: true, is_file: false, is_symlink: false, size: 0, mode: 0o755 };
    mocks.sftpListDir.mockResolvedValue([
      { ...baseDir, name: 'yes' }, { ...baseDir, name: '.' }, { ...baseDir, name: '..' },
      { ...baseDir, name: 'mount' }, { ...baseDir, name: 'link', is_symlink: true },
      { ...baseDir, name: 'file', is_dir: false, is_file: true },
    ]);
    const directory = <MobileFileBrowser {...base} location={{ kind: 'linux', env }} mode="directory" onDirectory={pick} />;
    await render(directory);
    expect(invoke).toHaveBeenCalledWith('plugin_module_call', {
      id: 'marcel.files.order', requestId: expect.any(String), arguments: { count: 1, showHidden: false },
    }, undefined);
    expect(button('选择这个文件夹').disabled).toBe(true);
    expect(target.textContent).not.toContain('yes');
    await click('重试');
    await render(<MobileFileBrowser {...base} location={{ kind: 'linux', env: { ...env } }} mode="directory" onDirectory={pick} />);
    expect(button('选择这个文件夹').disabled).toBe(false);
    expect(button('yes')).toBeTruthy();
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(mocks.sftpListDir).toHaveBeenCalledTimes(1);
  });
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
