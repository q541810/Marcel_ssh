// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useConnectionStore } from '@/stores/connectionStore';
import type { SshTarget } from '@/lib/types';
import TabBar from '@/components/terminal/TabBar';
import MobileSessionHeader from '@/mobile/MobileSessionHeader';
import { MonoBanner } from './MonoWorkspace';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('@/hooks/useSessionLifecycle', () => ({ useSessionLifecycle: () => ({}) }));
vi.mock('@/components/connection/useHostKeyMismatch', () => ({ useHostKeyMismatch: () => ({}) }));
vi.mock('@/components/connection/useConnectWithPassword', () => ({ useConnectWithPassword: () => ({}) }));

const original = { name: '原主机', username: 'demo', host: '192.0.2.1', port: 2022 };
const edited = { name: '新主机', username: 'admin', host: '192.0.2.2', port: 2222 };
const store = useSessionStore.getState();
const settings = useSettingsStore.getState().settings;
let container: HTMLDivElement;
let root: Root;

function save(target: typeof original) {
  useConnectionStore.setState({
    connections: [{ id: 'c', authMethod: 'Password', remotePlatform: 'linux', ...target }],
  });
}

function setPrivacy(privacyMode: boolean) {
  useSettingsStore.setState({
    settings: { ...settings, privacyMode, workspaceLayout: { ...settings.workspaceLayout, showHostInfo: true } },
  });
}

function TerminalHeaders() {
  const session = useSessionStore((s) => s.sessions.live);
  return (
    <>
      <TabBar />
      {session?.status === 'connected' && <MonoBanner session={session} />}
      <MobileSessionHeader session={session} onReconnect={vi.fn()} onDisconnect={vi.fn()} />
    </>
  );
}

function expectTarget(name: string, address: string) {
  expect(container.querySelector('.mono-tabs')?.textContent).toContain(name);
  for (const selector of ['.mono-banner', '.mono-phone-head']) {
    const text = container.querySelector(selector)?.textContent;
    expect(text).toContain(name);
    expect(text).toContain(address);
  }
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(invoke).mockImplementation(async (method) => {
    if (method === 'ssh_list_sessions') return ['live'];
    if (method === 'ssh_exec') return 'Linux';
    if (method === 'ssh_disconnect') return;
    throw new Error(`未模拟的 IPC：${method}`);
  });
  save(original);
  setPrivacy(false);
  container = document.createElement('div');
  root = createRoot(container);
});

afterEach(async () => {
  act(() => root.unmount());
  await store.disconnect('live');
  useConnectionStore.setState({ connections: [] });
  useSettingsStore.setState({ settings });
});

describe('终端主机信息只跟随当前 SSH 会话', () => {
  it.each(['ssh_connect', 'ssh_connect_with_saved_password', 'ssh_connect_with_saved_passphrase'])(
    '%s 握手时编辑保存项，在线时切换隐私和删除记录，双端都保留实际目标',
    async (command) => {
      vi.mocked(invoke).mockResolvedValueOnce({ sessionId: 'live', target: original });
      const opening = command === 'ssh_connect'
        ? store.connect({ ...original, connectionId: 'c', authMethod: { type: 'Password', password: 'test' } })
        : command === 'ssh_connect_with_saved_password'
          ? store.connectWithSavedPassword('c', '过时的标签')
          : store.connectWithSavedPassphrase('c', '过时的标签');
      save(edited);
      expect(await opening).toBe('live');
      expect(invoke).toHaveBeenCalledWith(command, expect.anything());
      await act(async () => root.render(<TerminalHeaders />));
      expectTarget('原主机', 'demo@192.0.2.1:2022');
      expect(container.textContent).not.toContain('新主机');
      act(() => setPrivacy(true));
      expectTarget('原主机', 'demo@***:****');
      expect(container.textContent).not.toContain('192.0.2.');
      act(() => save({ ...original, name: '仅改名' }));
      expectTarget('仅改名', 'demo@***:****');
      act(() => save({ ...original, name: '新账号', username: 'admin' }));
      expectTarget('原主机', 'demo@***:****');
      act(() => {
        useConnectionStore.setState({ connections: [] });
        setPrivacy(false);
      });
      expectTarget('原主机', 'demo@192.0.2.1:2022');
    },
  );

  it('重连失败保留旧目标，重试时先到的 connected 不提前开放输入，成功后换成后端确认的目标', async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ sessionId: 'live', target: original });
    await store.connectWithSavedPassword('c', '旧标签');
    const status = vi.mocked(listen).mock.calls.find(([event]) => event === 'ssh://status/live')![1];
    store.updateSessionStatus('live', 'disconnected');
    save(edited);
    vi.mocked(invoke).mockRejectedValueOnce({ kind: 'Ssh', message: '连接超时' });
    await expect(store.reconnect('live')).rejects.toMatchObject({ message: '连接超时' });
    expect(store.getActiveSession()).toMatchObject({ status: 'error', sshTarget: original });
    let finish!: (target: SshTarget) => void;
    vi.mocked(invoke).mockReturnValueOnce(new Promise<SshTarget>((resolve) => { finish = resolve; }));
    const retry = store.reconnect('live');
    status({ event: 'ssh://status/live', id: 1, payload: 'connected' });
    expect(store.getActiveSession()).toMatchObject({ status: 'connecting', sshTarget: original });
    save(original);
    finish(edited);
    await retry;
    await act(async () => root.render(<TerminalHeaders />));
    expectTarget('新主机', 'admin@192.0.2.2:2222');
    expect(store.getActiveSession()?.connectionId).toBe('admin@192.0.2.2:2222');
  });
});
