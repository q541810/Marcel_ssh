// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import * as ipc from '@/lib/tauri';
import { useConnectionStore } from '@/stores/connectionStore';
import { useLinuxStore } from '@/stores/linuxStore';
import { useSessionStore } from '@/stores/sessionStore';
import MobileConnectionList from './MobileConnectionList';
import { MobileLinuxSheet } from './MobileLinuxManager';
import { readLinuxPositions, useLinuxPositions } from './mobileConnectionOrder';
import { useMobileSessions } from './mobileSessions';

vi.mock('@/lib/tauri', () => ({
  getConnections: vi.fn(),
  linuxControl: vi.fn(),
  linuxPackage: vi.fn(),
  listKeys: vi.fn(async () => []),
}));
vi.mock('@/hooks/useSessionLifecycle', () => ({
  useSessionLifecycle: () => ({ onConnected: vi.fn(async () => {}) }),
}));
vi.mock('@/stores/memoryStore', () => ({
  useMemoryStore: Object.assign(() => new Map(), { getState: () => ({ watchHostCounts: vi.fn() }) }),
}));

const env: ipc.LinuxEnvironment = { id: 'a', name: 'Debian', phase: 'running' };
const ready: ipc.LinuxRuntime = { state: 'ready', environments: [env] };
const connectLinux = vi.fn(async () => 'session');
let node: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.clearAllMocks();
  localStorage.clear();
  useLinuxPositions.setState([], true);
  useLinuxStore.setState({ ...useLinuxStore.getInitialState(), runtime: ready }, true);
  useConnectionStore.setState(useConnectionStore.getInitialState(), true);
  useSessionStore.setState({ ...useSessionStore.getInitialState(), connectLinux }, true);
  useMobileSessions.setState(useMobileSessions.getInitialState(), true);
  vi.mocked(ipc.linuxControl).mockResolvedValue(ready);
  vi.mocked(ipc.linuxPackage).mockResolvedValue({ phase: 'idle' });
  vi.mocked(ipc.getConnections).mockResolvedValue([
    {
      id: 'host',
      name: '测试机',
      group: '开发',
      username: 'test',
      host: 'example.test',
      port: 22,
      authMethod: 'Password',
    },
  ]);
  node = document.createElement('div');
  document.body.appendChild(node);
  root = createRoot(node);
});
afterEach(() => {
  act(() => root.unmount());
  node.remove();
  vi.unstubAllGlobals();
});
async function render() {
  await act(async () =>
    root.render(
      <>
        <MobileConnectionList />
        <MobileLinuxSheet />
      </>,
    ),
  );
}
async function click(label: string) {
  const matches = Array.from(document.querySelectorAll('button')).filter((button) =>
    (button.getAttribute('aria-label') || button.textContent || '').startsWith(label),
  );
  const button = matches.find((b) => b.textContent === label) ?? matches[matches.length - 1];
  expect(button, label).toBeDefined();
  await act(async () => button.click());
}

it('没有环境时不占用连接页，组件下载进度可从新建菜单查看', async () => {
  vi.mocked(ipc.getConnections).mockResolvedValue([]);
  useLinuxStore.setState({
    runtime: { state: 'missing' },
    apk: { phase: 'downloading', downloaded: 5, total: 10 },
  });
  await render();
  expect(node.textContent).toContain('暂无已保存的连接');
  expect(node.textContent).not.toMatch(/Linux|运行组件|未分组|选择已保存的 SSH 连接/);
  await click('新建');
  expect(document.body.textContent).toContain('下载运行组件 · 50%');
});

it('通过卡片的管理操作选组，和 SSH 共用一组、同一计数与折叠开关', async () => {
  await render();
  expect(node.querySelector('header')?.textContent).toBe('连接新建');
  expect(node.querySelectorAll('ul')).toHaveLength(2);
  expect(node.textContent).toContain('未分组(1)Debian本机 Linux · 运行中');
  await click('折叠 开发');
  expect(node.querySelector('[aria-label="展开 开发"]')).not.toBeNull();
  await click('管理 Debian');
  expect(document.body.textContent).not.toContain('卸载运行组件');
  await click('分组');
  await click('开发');
  await click('保存');
  expect(useLinuxStore.getState().sheet).toBe(false);
  expect(node.querySelectorAll('ul')).toHaveLength(1);
  expect(node.textContent).toContain('开发(2)');
  expect(node.querySelector('[aria-label="折叠 开发"]')).not.toBeNull();
  expect(node.querySelector('ul')?.textContent).toMatch(/测试机.*Debian/);
  expect(readLinuxPositions()).toEqual([{ id: 'a', group: '开发' }]);
  expect(ipc.linuxControl).toHaveBeenCalledWith({ action: 'status' });
  expect(connectLinux).not.toHaveBeenCalled();
  await click('折叠 开发');
  expect(node.querySelector('[aria-label="展开 开发"]')).not.toBeNull();
});

it('管理时环境进入停止流程，原面板显示进度且不能删除环境', async () => {
  await render();
  await click('管理 Debian');
  act(() => useLinuxStore.setState({
    runtime: { ...ready, environments: [{ ...env, phase: 'stopping' }] },
  }));
  const panel = document.querySelector('[role="dialog"]');
  expect(panel?.textContent).toContain('正在停止');
  expect(panel?.textContent).not.toMatch(/删除环境|停止环境|卸载运行组件/);
  expect(ipc.linuxControl).toHaveBeenCalledTimes(1);
});

it('新建直接选组，只把分组关联到组件返回的环境 ID', async () => {
  const empty: ipc.LinuxRuntime = { state: 'ready', environments: [] };
  useLinuxStore.setState({ runtime: empty });
  vi.mocked(ipc.linuxControl)
    .mockResolvedValueOnce(empty)
    .mockResolvedValue({ ...ready, changedId: env.id });
  await render();
  await click('新建');
  await click('本机 Linux');
  await click('创建 Debian 环境');
  await click('开发');
  await click('创建环境');
  expect(ipc.linuxControl).toHaveBeenLastCalledWith({ action: 'create', name: '' });
  expect(node.textContent).toContain('开发(2)');
  expect(readLinuxPositions()).toEqual([{ id: env.id, group: '开发' }]);
});

it('只有本机环境时点击正常打开，已有会话时进入该环境的会话选择', async () => {
  vi.mocked(ipc.getConnections).mockResolvedValue([]);
  await render();
  expect(node.textContent).not.toContain('暂无已保存的连接');
  await click('Debian');
  expect(connectLinux).toHaveBeenCalledWith(env);
  act(() =>
    useSessionStore.setState({
      sessions: {
        tab: {
          id: 'tab',
          configId: 'linux:a',
          linuxId: 'a',
          connectionId: 'Debian',
          status: 'connected',
          createdAt: '',
        },
      },
    }),
  );
  expect(node.textContent).toContain('已打开 1');
  await click('Debian');
  expect(connectLinux).toHaveBeenCalledTimes(1);
  expect(useMobileSessions.getState().panel).toEqual({ connection: 'linux:a' });
});

it('组件失联仍显示保存卡片，用户点击后才激活组件和打开 Linux', async () => {
  // A previous successful handshake is enough to render the saved entry after a restart.
  await useLinuxStore.getState().refresh();
  expect(JSON.parse(localStorage.getItem('marcel-mobile-linux-environments')!)).toEqual([
    { id: env.id, name: env.name, phase: 'stopped' },
  ]);
  const unavailable: ipc.LinuxRuntime = { state: 'unreachable', canActivate: true };
  vi.mocked(ipc.linuxControl).mockImplementation(async (request) =>
    request.action === 'activate' ? ready : unavailable,
  );
  await useLinuxStore.getState().refresh();
  await render();
  expect(node.textContent).toContain('Debian本机 Linux · 组件未连接');
  expect(connectLinux).not.toHaveBeenCalled();
  expect(ipc.linuxControl).not.toHaveBeenCalledWith({ action: 'activate' });

  await click('Debian');
  expect(ipc.linuxControl).toHaveBeenCalledWith({ action: 'activate' });
  expect(connectLinux).toHaveBeenCalledWith(env);
});

it('停止的环境仍有入口，点原卡片复用离线标签而不是再开一条', async () => {
  const stopped = { ...ready, environments: [{ ...env, phase: 'stopped' as const }] };
  useLinuxStore.setState({ runtime: stopped });
  vi.mocked(ipc.linuxControl).mockResolvedValue(stopped);
  useSessionStore.setState({
    sessions: {
      old: { id: 'old', configId: 'linux:a', linuxId: 'a', connectionId: 'Debian', status: 'disconnected', createdAt: '' },
    },
  });
  await render();
  expect(node.textContent).toContain('本机 Linux · 已停止 · 点击启动');
  await click('Debian');
  expect(useSessionStore.getState().activeSessionId).toBe('old');
  expect(useMobileSessions.getState().reconnectId).toBe('old');
  expect(connectLinux).not.toHaveBeenCalled();
});

it('确认环境删除后不再显示之前保存的卡片', async () => {
  await useLinuxStore.getState().refresh();
  vi.mocked(ipc.linuxControl).mockResolvedValue({ state: 'ready', environments: [] });
  await useLinuxStore.getState().refresh();
  await render();
  expect(node.textContent).not.toContain('Debian本机 Linux');
  expect(useLinuxStore.getState().rememberedEnvironments).toEqual([]);
});

it('旧版首次升级还没有环境缓存时也能从连接列表找回入口', async () => {
  const unavailable: ipc.LinuxRuntime = { state: 'unreachable', canActivate: true };
  useLinuxStore.setState({ runtime: unavailable });
  vi.mocked(ipc.linuxControl).mockImplementation(async (request) =>
    request.action === 'activate' ? ready : unavailable,
  );
  await render();
  expect(node.textContent).toContain('组件未连接，点击恢复环境列表');
  expect(ipc.linuxControl).not.toHaveBeenCalledWith({ action: 'activate' });
  await click('本机 Linux');
  expect(ipc.linuxControl).toHaveBeenCalledWith({ action: 'activate' });
  expect(node.textContent).toContain('Debian本机 Linux · 运行中');
  expect(connectLinux).not.toHaveBeenCalled();
});
