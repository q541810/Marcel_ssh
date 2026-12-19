// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  availableLinux,
  defaultLinux,
  linuxReconnectIssue,
  localOrigins,
  useLinuxStore,
  watchLinux,
} from './linuxStore';
import { useSessionStore } from './sessionStore';
import { linuxControl, linuxPackage, type LinuxRuntime, type LinuxPackage } from '@/lib/tauri';

const handlers = vi.hoisted(() => new Map<string, (data: unknown) => void>());
vi.mock('@/lib/tauriEvent', () => ({
  subscribeTauriEvent: (name: string, handler: (data: unknown) => void) => {
    handlers.set(name, handler);
    return () => handlers.delete(name);
  },
}));
vi.mock('@/lib/tauri', () => ({
  linuxControl: vi.fn(),
  linuxPackage: vi.fn(),
}));
const ready: LinuxRuntime = {
  state: 'ready',
  defaultId: 'guest',
  environments: [
    { id: 'guest', name: 'Debian', phase: 'running' },
    { id: 'other', name: '开发', phase: 'interrupted' },
  ],
};
const linux = {
  id: 'local',
  linuxId: 'guest',
  configId: 'linux:guest',
  connectionId: 'Debian',
  status: 'connected' as const,
  createdAt: '',
};
const ssh = {
  id: 'remote',
  configId: 'ssh',
  connectionId: 'Debian',
  status: 'connected' as const,
  createdAt: '',
};
const api = useLinuxStore.getState();
let stop: (() => void) | undefined;

beforeEach(() => {
  vi.resetAllMocks();
  useSessionStore.setState(useSessionStore.getInitialState(), true);
  useLinuxStore.setState(useLinuxStore.getInitialState(), true);
  vi.mocked(linuxControl).mockResolvedValue(ready);
  vi.mocked(linuxPackage).mockResolvedValue({ phase: 'idle' });
});
afterEach(() => {
  stop?.();
  stop = undefined;
  useSessionStore.setState(useSessionStore.getInitialState(), true);
  vi.useRealTimers();
  expect(handlers.size).toBe(0);
});

it('仅已明确不可用的 Linux 标签改为管理入口，断线或暂时查不到状态仍能重连', () => {
  const offline = { ...linux, status: 'disconnected' as const };
  expect(linuxReconnectIssue(offline, ready)).toBeUndefined();
  expect(linuxReconnectIssue(offline, { state: 'unreachable', canActivate: true })).toBeUndefined();
  expect(linuxReconnectIssue(offline)).toBeUndefined();
  expect(linuxReconnectIssue({ status: 'error' }, { state: 'missing' })).toBeUndefined();
  expect(linuxReconnectIssue(offline, { state: 'missing' })).toContain('已卸载');
  expect(
    linuxReconnectIssue(offline, {
      ...ready,
      environments: [{ id: 'new', name: 'Debian', phase: 'running' }],
    }),
  ).toContain('已移除');
  expect(
    linuxReconnectIssue(offline, {
      ...ready,
      environments: [{ id: 'guest', name: 'Debian', phase: 'backingUp' }],
    }),
  ).toContain('暂时不可用');
});

describe('Android 本机 Linux 生命周期', () => {
  it('版本不兼容、签名异常和准备中的环境不进入可选目标，也不擅自切换默认环境', () => {
    for (const state of [
      'missing',
      'untrusted',
      'unsupported',
      'runtimeUpdate',
      'hostUpdate',
    ] as const) {
      expect(availableLinux({ ...ready, state })).toEqual([]);
      expect(defaultLinux({ ...ready, state })).toBeUndefined();
    }
    const restoring: LinuxRuntime = {
      ...ready,
      environments: [{ id: 'guest', name: '旧版', phase: 'restoring' }, ready.environments![1]],
    };
    expect(defaultLinux(restoring)).toBeUndefined();
    expect(availableLinux(restoring).map((e) => e.id)).toEqual(['other']);
    expect(defaultLinux(ready)?.id).toBe('guest');
  });
  it('未安装时只取本机状态，系统安装广播会让界面自动就绪，卸载后收回入口', async () => {
    vi.mocked(linuxControl).mockResolvedValueOnce({ state: 'missing' });
    stop = watchLinux();
    await vi.waitFor(() => expect(useLinuxStore.getState().runtime?.state).toBe('missing'));
    expect(linuxPackage).not.toHaveBeenCalled();
    window.dispatchEvent(new Event('mobile:linux-package-changed'));
    await vi.waitFor(() => expect(defaultLinux(useLinuxStore.getState().runtime)?.id).toBe('guest'));
    expect(linuxPackage).toHaveBeenCalledWith('status', undefined);
    vi.mocked(linuxControl).mockResolvedValueOnce({ state: 'missing' });
    window.dispatchEvent(new Event('mobile:linux-package-changed'));
    await vi.waitFor(() => expect(useLinuxStore.getState().runtime?.state).toBe('missing'));
    expect(linuxPackage).toHaveBeenCalledTimes(1);
  });
  it('旧查询晚于手动停止返回，不把环境和服务恢复成运行中', async () => {
    let resolve!: (value: LinuxRuntime) => void;
    vi.mocked(linuxControl)
      .mockReturnValueOnce(
        new Promise((done) => {
          resolve = done;
        }),
      )
      .mockResolvedValueOnce({
        ...ready,
        environments: [{ id: 'guest', name: 'Debian', phase: 'stopped' }],
      });
    useLinuxStore.setState({ runtime: ready, services: { guest: ['http://127.0.0.1:3000'] } });
    const pending = api.refresh();
    await api.control({ action: 'stop', id: 'guest' });
    resolve(ready);
    await pending;
    expect(useLinuxStore.getState().runtime?.environments?.[0].phase).toBe('stopped');
    expect(useLinuxStore.getState().services).toEqual({});
  });
  it('状态查询不覆盖刚收到的安装进度', async () => {
    let resolve!: (value: LinuxPackage) => void;
    vi.mocked(linuxControl).mockResolvedValueOnce({ state: 'missing' });
    stop = watchLinux();
    vi.mocked(linuxPackage).mockReturnValueOnce(
      new Promise((done) => {
        resolve = done;
      }),
    );
    const pending = api.package('status');
    handlers.get('linux-package')!({ phase: 'downloading', downloaded: 12, total: 80 });
    resolve({ phase: 'idle' });
    await pending;
    expect(useLinuxStore.getState().apk.phase).toBe('downloading');
  });
  it('同名的服务器不改名，已打开的所有本地标签一起改', async () => {
    useSessionStore.setState({
      sessions: { local: linux, other: { ...linux, id: 'other' }, remote: ssh },
    });
    await api.control({ action: 'rename', id: 'guest', name: '开发' });
    const sessions = useSessionStore.getState().sessions;
    expect(sessions.local.connectionId).toBe('开发');
    expect(sessions.other.connectionId).toBe('开发');
    expect(sessions.remote).toBe(ssh);
  });
  it('只识别本机终端输出的回环地址，去掉路径和查询值，断开时取消订阅', async () => {
    useSessionStore.setState({ sessions: { local: linux, remote: ssh } });
    stop = watchLinux();
    await vi.waitFor(() => expect(useLinuxStore.getState().runtime).toEqual(ready));
    expect(handlers.has('ssh://output/remote')).toBe(false);
    const output = handlers.get('ssh://output/local')!;
    output('Running at http://local');
    output('host:3000/private?query=sample\n');
    expect(useLinuxStore.getState().services.guest).toEqual(['http://127.0.0.1:3000']);
    useSessionStore.setState({ sessions: { remote: ssh } });
    expect(handlers.has('ssh://output/local')).toBe(false);
  });
  it('拒绝伪装的地址、错误端口和非本机链接', () => {
    expect(
      localOrigins(
        'https://localhost:3000@bad.test http://localhost:0 http://127.0.0.1:65536 http://localhost:22-test http://example.org:80',
      ),
    ).toEqual([]);
    expect(
      localOrigins('http://0.0.0.0:8000/ http://127.0.0.1:8000/file https://[::]:9443/?q=123'),
    ).toEqual(['http://127.0.0.1:8000', 'https://[::1]:9443']);
  });
  it('服务不可用时清空过期环境，向用户展示可读错误', async () => {
    useLinuxStore.setState({ runtime: ready, services: { guest: ['http://127.0.0.1:3000'] } });
    vi.mocked(linuxControl).mockRejectedValueOnce({ kind: 'Linux', message: '运行组件未响应' });
    await api.refresh();
    expect(useLinuxStore.getState()).toMatchObject({
      runtime: undefined,
      services: {},
      refreshError: '运行组件未响应',
    });
  });
});
