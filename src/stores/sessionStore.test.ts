import { beforeEach, describe, expect, it, vi } from 'vitest';

import { useSessionStore } from '@/stores/sessionStore';
import { registerTerminalSessionView } from '@/lib/terminalSessionView';
import * as tauri from '@/lib/tauri';
import type { ConnectionConfig } from '@/lib/types';

const { sshConnect, connectWithSavedPassword, connectWithSavedPassphrase } =
  vi.hoisted(() => ({
    sshConnect: vi.fn(),
    connectWithSavedPassword: vi.fn(),
    connectWithSavedPassphrase: vi.fn(),
  }));

vi.mock('@/lib/tauri', () => ({
  sshConnect,
  connectWithSavedPassword,
  connectWithSavedPassphrase,
  sshDisconnect: vi.fn().mockResolvedValue(undefined),
  linuxConnect: vi.fn(),
  sshReconnect: vi.fn(),
  detectRemoteOs: vi.fn().mockResolvedValue('linux'),
  forgetRemoteOs: vi.fn(),
  // 连接成功后会拉一次会话快照做对齐，成功路径需要它
  sshListSessions: vi.fn().mockResolvedValue([]),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(),
}));

function makeConfig(): ConnectionConfig {
  return {
    host: 'example.test',
    port: 22,
    username: 'root',
    authMethod: { type: 'Password', password: 'secret' },
  };
}

function connected(sessionId: string): tauri.ConnectedSshSession {
  return { sessionId, target: { username: 'root', host: 'example.test', port: 22 } };
}

describe('sessionStore', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useSessionStore.setState({
      sessions: {},
      activeSessionId: null,
    });
  });

  it('keeps failed quick connection visible with its error message', async () => {
    sshConnect.mockRejectedValueOnce('连接失败: connection refused');

    await expect(useSessionStore.getState().connect(makeConfig())).rejects.toBe(
      '连接失败: connection refused',
    );

    const { activeSessionId, sessions } = useSessionStore.getState();
    expect(activeSessionId).toBeTruthy();
    expect(sessions[activeSessionId!]).toMatchObject({
      connectionId: 'root@example.test:22',
      status: 'error',
      errorMessage: '连接失败: connection refused',
    });
  });

  it('终端面板没挂载时，连接成功替换占位和关闭标签都释放旧实例，断线保留', async () => {
    const release = vi.fn();
    const unregister = registerTerminalSessionView({
      release,
      prepareReconnect: vi.fn(),
      onReconnected: vi.fn(),
      showDisconnectBanner: vi.fn(),
      setStdinEnabled: vi.fn(),
      isAlternateScreen: () => false,
      focus: vi.fn(),
    });
    try {
      sshConnect.mockResolvedValueOnce(connected('real'));
      vi.mocked(tauri.sshListSessions).mockResolvedValueOnce(['real']);
      const opening = useSessionStore.getState().connect(makeConfig());
      const slot = useSessionStore.getState().activeSessionId;
      await opening;
      expect(release.mock.calls).toEqual([[slot]]);
      useSessionStore.getState().updateSessionStatus('real', 'disconnected');
      expect(release).toHaveBeenCalledTimes(1);
      await useSessionStore.getState().disconnect('real');
      expect(release.mock.calls).toEqual([[slot], ['real']]);
    } finally {
      unregister();
    }
  });

  it('连接期间关闭 Linux 标签，晚到的通道直接回收，不抢回另一个标签', async () => {
    let ready!: (session: string) => void;
    vi.mocked(tauri.linuxConnect).mockReturnValueOnce(
      new Promise((resolve) => {
        ready = resolve;
      }),
    );
    const previous = useSessionStore.getState().connectDebugServer();
    const opening = useSessionStore
      .getState()
      .connectLinux({ id: 'debian', name: 'Debian', phase: 'stopped' });
    const slot = useSessionStore.getState().activeSessionId!;
    await useSessionStore.getState().disconnect(slot);
    ready('linux-tab');
    await expect(opening).rejects.toThrow('连接已取消');
    expect(tauri.sshDisconnect).toHaveBeenCalledWith('linux-tab');
    expect(useSessionStore.getState().activeSessionId).toBe(previous);
    expect(Object.keys(useSessionStore.getState().sessions)).toEqual([previous]);
  });

  it('同一个 Debian 可同时打开两次，重连沿用原标签和环境，不查 SSH 凭据', async () => {
    vi.mocked(tauri.linuxConnect)
      .mockResolvedValueOnce('first')
      .mockResolvedValueOnce('second')
      .mockResolvedValueOnce('first');
    vi.mocked(tauri.sshListSessions)
      .mockResolvedValueOnce(['first'])
      .mockResolvedValueOnce(['first', 'second'])
      .mockResolvedValueOnce(['first', 'second']);
    const env = { id: 'a', name: 'Debian', phase: 'running' as const };
    const api = useSessionStore.getState();
    await api.connectLinux(env);
    await api.connectLinux(env);
    api.updateSessionStatus('first', 'disconnected');
    await api.reconnect('first');
    expect(tauri.linuxConnect).toHaveBeenLastCalledWith('a', 'first');
    expect(tauri.sshReconnect).not.toHaveBeenCalled();
    expect(tauri.detectRemoteOs).not.toHaveBeenCalled();
    const { activeSessionId, sessions } = useSessionStore.getState();
    expect(activeSessionId).toBe('second');
    expect(sessions.first).toMatchObject({
      linuxId: 'a',
      configId: 'linux:a',
      remotePlatform: 'linux',
      status: 'connected',
    });
    expect(sessions.first.sshTarget).toBeUndefined();
    await api.disconnect('first');
    await api.disconnect('second');
  });

  it('恢复的本机标签只有主动重连才打开环境，原生通道仍在线时复用它', async () => {
    const restored = {
      id: 'restored', linuxId: 'guest', configId: 'linux:guest', connectionId: 'Debian',
      status: 'disconnected' as const, createdAt: '',
    };
    useSessionStore.setState({ sessions: { restored }, activeSessionId: 'restored' });
    expect(tauri.linuxConnect).not.toHaveBeenCalled();
    vi.mocked(tauri.sshListSessions).mockResolvedValueOnce([]).mockResolvedValueOnce(['restored']);
    vi.mocked(tauri.linuxConnect).mockResolvedValueOnce('restored');
    await useSessionStore.getState().reconnect('restored');
    expect(tauri.linuxConnect).toHaveBeenCalledWith('guest', 'restored');
    expect(useSessionStore.getState().sessions.restored.status).toBe('connected');

    useSessionStore.setState({ sessions: { restored } });
    vi.mocked(tauri.sshListSessions).mockResolvedValueOnce(['restored']).mockResolvedValueOnce(['restored']);
    await useSessionStore.getState().reconnect('restored');
    expect(tauri.linuxConnect).toHaveBeenCalledTimes(1);
    expect(useSessionStore.getState().sessions.restored.status).toBe('connected');
    await useSessionStore.getState().disconnect('restored');
  });

  it('另一个连接先成功，慢连接只能更新自己的标签', async () => {
    let ready!: (session: string) => void;
    vi.mocked(tauri.linuxConnect).mockReturnValueOnce(
      new Promise((resolve) => {
        ready = resolve;
      }),
    );
    vi.mocked(tauri.sshListSessions).mockResolvedValueOnce(['late']);
    const api = useSessionStore.getState();
    const opening = api.connectLinux({ id: 'debian', name: 'Debian', phase: 'running' });
    const slot = useSessionStore.getState().activeSessionId;
    const active = api.connectDebugServer();
    ready('late');
    expect(await opening).toBe('late');
    const result = useSessionStore.getState();
    expect(result.activeSessionId).toBe(active);
    expect(result.sessions.late.openingId).toBe(slot);
    expect(Object.keys(result.sessions)).toEqual(['late', active]);
    await api.disconnect('late');
  });

  it('creates and reuses the local debug server session without SSH', () => {
    const first = useSessionStore.getState().connectDebugServer();
    const stateAfterFirst = useSessionStore.getState();

    expect(first).toMatch(/^debug-session:/);
    expect(stateAfterFirst.sessions[first]).toMatchObject({
      connectionId: 'msfakeserver',
      configId: 'debug:msfakeserver',
      status: 'connected',
    });

    const second = useSessionStore.getState().connectDebugServer();
    expect(second).toBe(first);
    expect(Object.keys(useSessionStore.getState().sessions)).toEqual([first]);
    expect(sshConnect).not.toHaveBeenCalled();
  });

  it('keeps failed saved-password connection visible with its error message', async () => {
    connectWithSavedPassword.mockRejectedValueOnce(new Error('认证失败：用户名或密码/密钥错误'));

    await expect(
      useSessionStore.getState().connectWithSavedPassword('conn-1', 'root@example.test:22'),
    ).rejects.toThrow('认证失败：用户名或密码/密钥错误');

    const { activeSessionId, sessions } = useSessionStore.getState();
    expect(activeSessionId).toBeTruthy();
    expect(sessions[activeSessionId!]).toMatchObject({
      connectionId: 'root@example.test:22',
      status: 'error',
      errorMessage: '认证失败：用户名或密码/密钥错误',
      configId: 'conn-1',
    });
  });

  describe('失败后重试不再攒出一摞同名标签', () => {
    it('重试同一条连接时复用那条失败会话，只留一个标签', async () => {
      sshConnect
        .mockRejectedValueOnce('第一次失败')
        .mockRejectedValueOnce('第二次失败');

      const config = { ...makeConfig(), connectionId: 'conn-1' };
      await expect(useSessionStore.getState().connect(config)).rejects.toBe(
        '第一次失败',
      );
      const firstId = useSessionStore.getState().activeSessionId;

      await expect(useSessionStore.getState().connect(config)).rejects.toBe(
        '第二次失败',
      );
      const { sessions, activeSessionId } = useSessionStore.getState();

      expect(Object.keys(sessions)).toHaveLength(1);
      expect(activeSessionId).toBe(firstId);
      // 复用槽位也要把新的失败原因带上，否则用户看到的是上一次的原因
      expect(sessions[firstId!].errorMessage).toBe('第二次失败');
    });

    it('复用失败槽位时清掉"横幅已显示"标记（否则第二次失败在终端里什么都不显示）', async () => {
      const prepareReconnect = vi.fn();
      const unregister = registerTerminalSessionView({
        release: vi.fn(),
        prepareReconnect,
        onReconnected: vi.fn(),
        showDisconnectBanner: vi.fn(),
        setStdinEnabled: vi.fn(),
        isAlternateScreen: () => false,
        focus: vi.fn(),
      });
      try {
        sshConnect.mockRejectedValue('失败');
        const config = { ...makeConfig(), connectionId: 'conn-1' };

        await expect(useSessionStore.getState().connect(config)).rejects.toBe('失败');
        const firstId = useSessionStore.getState().activeSessionId;
        await expect(useSessionStore.getState().connect(config)).rejects.toBe('失败');

        // 第一次是新建槽位，第二次才是复用；复用必须触发一次 prepareReconnect
        expect(prepareReconnect).toHaveBeenCalledTimes(1);
        expect(prepareReconnect).toHaveBeenCalledWith(firstId);
      } finally {
        unregister();
      }
    });

    it('不同连接的失败各自留一个标签，不会互相顶掉', async () => {
      sshConnect.mockRejectedValue('失败');

      await expect(
        useSessionStore.getState().connect({ ...makeConfig(), connectionId: 'conn-1' }),
      ).rejects.toBe('失败');
      await expect(
        useSessionStore.getState().connect({ ...makeConfig(), connectionId: 'conn-2' }),
      ).rejects.toBe('失败');

      const { sessions } = useSessionStore.getState();
      expect(Object.keys(sessions)).toHaveLength(2);
    });

    it('手动保存凭证的连接（拿到密钥密码后重试）同样复用槽位', async () => {
      connectWithSavedPassphrase
        .mockRejectedValueOnce('密码不对')
        .mockRejectedValueOnce('还是不对');

      await expect(
        useSessionStore
          .getState()
          .connectWithSavedPassphrase('conn-9', 'root@example.test:22'),
      ).rejects.toBe('密码不对');
      const firstId = useSessionStore.getState().activeSessionId;

      await expect(
        useSessionStore
          .getState()
          .connectWithSavedPassphrase('conn-9', 'root@example.test:22'),
      ).rejects.toBe('还是不对');

      const { sessions, activeSessionId } = useSessionStore.getState();
      expect(Object.keys(sessions)).toHaveLength(1);
      expect(activeSessionId).toBe(firstId);
    });

    it('连接成功后自动把远端系统写进会话', async () => {
      sshConnect.mockResolvedValueOnce(connected('session-win'));
      vi.mocked(tauri.sshListSessions).mockResolvedValueOnce(['session-win']);
      vi.mocked(tauri.detectRemoteOs).mockResolvedValueOnce('windows');

      await useSessionStore.getState().connect({
        ...makeConfig(),
        connectionId: 'conn-win',
      });

      await vi.waitFor(() => {
        expect(useSessionStore.getState().sessions['session-win'].remotePlatform).toBe('windows');
      });
    });

    it('连接成功后失败槽位被正式会话取代（不残留）', async () => {
      sshConnect.mockRejectedValueOnce('先失败');
      const config = { ...makeConfig(), connectionId: 'conn-1' };
      await expect(useSessionStore.getState().connect(config)).rejects.toBe('先失败');

      sshConnect.mockResolvedValueOnce(connected('session-real'));
      // 连接成功后会拉一次会话快照做对齐：后端要认得这个新会话
      vi.mocked(tauri.sshListSessions).mockResolvedValueOnce(['session-real']);
      await useSessionStore.getState().connect(config);

      const { sessions, activeSessionId } = useSessionStore.getState();
      expect(Object.keys(sessions)).toEqual(['session-real']);
      expect(activeSessionId).toBe('session-real');
      expect(sessions['session-real'].status).toBe('connected');
    });
  });
});
