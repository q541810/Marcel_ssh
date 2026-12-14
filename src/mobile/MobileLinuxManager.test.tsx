// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { linuxControl, linuxPackage, type LinuxRuntime } from '@/lib/tauri';
import { useLinuxStore, defaultLinux, availableLinux } from '@/stores/linuxStore';
import { MobileLinuxManager } from './MobileLinuxManager';

vi.mock('@/lib/tauri', () => ({
  linuxControl: vi.fn(),
  linuxPackage: vi.fn(),
}));
vi.mock('./useMobileConnect', () => ({ useMobileConnect: () => ({}) }));
vi.mock('./ui/MobileSheet', () => ({ default: () => null }));

const blocked: LinuxRuntime = {
  state: 'unreachable',
  issue: '系统没有建立到 Marcel Linux 的后台连接。',
  version: '1.0.1',
  busy: true,
  canActivate: true,
};
let node: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.resetAllMocks();
  useLinuxStore.setState(useLinuxStore.getInitialState(), true);
  vi.mocked(linuxControl).mockResolvedValue(blocked);
  vi.mocked(linuxPackage).mockResolvedValue({ phase: 'idle' });
  node = document.createElement('div');
  root = createRoot(node);
});
afterEach(() => {
  act(() => root.unmount());
  vi.unstubAllGlobals();
});

async function render() {
  await act(async () => root.render(<MobileLinuxManager />));
}
async function tap(title: string) {
  const button = Array.from(node.querySelectorAll('button')).find((b) => b.textContent === title);
  expect(button).toBeDefined();
  await act(async () => button?.click());
}

it('无法后台连接时仅展示手动入口，用户点按后再打开组件并刷新环境', async () => {
  await render();
  expect(linuxControl).toHaveBeenCalledTimes(1);
  expect(linuxControl).toHaveBeenCalledWith({ action: 'status' });
  expect(node.textContent).toContain('组件已安装，尚未连接');
  expect(node.textContent).not.toMatch(/下载运行组件|卸载运行组件|创建 Debian 环境/);
  expect(defaultLinux(blocked)).toBeUndefined();
  expect(availableLinux(blocked)).toEqual([]);
  vi.mocked(linuxControl).mockResolvedValue({ state: 'ready', environments: [] });
  await tap('打开并连接');
  expect(linuxControl).toHaveBeenLastCalledWith({ action: 'activate' });
  expect(node.textContent).toContain('创建 Debian 环境');
  expect(node.textContent).not.toContain('打开并连接');
});

it('旧组件仍可使用，按实际支持的功能提示更新以启用共享', async () => {
  const runtime: LinuxRuntime = {
    state: 'ready', version: '1.0.1', capabilities: ['sftp'], environments: [],
  };
  vi.mocked(linuxControl).mockResolvedValue(runtime);
  await render();
  expect(node.textContent).toContain('创建 Debian 环境');
  expect(node.textContent).toContain('更新 Marcel Linux 后');
  expect(node.textContent).toContain('从手机选择 APK');
  act(() => useLinuxStore.setState({ runtime: { ...runtime, capabilities: ['sharedDocuments'] } }));
  expect(node.textContent).not.toContain('更新 Marcel Linux 后');
});

it('取消前台连接仍可重试，重新检查成功后清除失败提示', async () => {
  await render();
  vi.mocked(linuxControl).mockRejectedValueOnce({ kind: 'Other', message: '已取消连接' });
  await tap('打开并连接');
  expect(node.textContent).toContain('已取消连接');
  vi.mocked(linuxControl).mockResolvedValue({ state: 'ready', environments: [] });
  await tap('重新检查');
  expect(linuxControl).toHaveBeenLastCalledWith({ action: 'status' });
  expect(node.textContent).not.toContain('已取消连接');
});

it('旧组件或权限异常时不显示无法使用的前台入口', async () => {
  vi.mocked(linuxControl).mockResolvedValue({
    ...blocked, canActivate: false, issue: '请先覆盖安装组件',
  });
  await render();
  expect(node.textContent).toContain('请先覆盖安装组件');
  expect(node.textContent).not.toContain('打开并连接');
  expect(node.textContent).toContain('重新检查');
});
