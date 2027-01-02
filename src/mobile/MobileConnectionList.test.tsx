// @vitest-environment jsdom
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { MOBILE_SWITCH_TAB_EVENT, reportMobileTab } from '@/lib/mobileTabs';
import type { SavedConnection, Session } from '@/lib/types';
import { useSettingsStore } from '@/stores/settingsStore';
import * as memoryApi from '@/lib/memoryApi';
import { setForcedPlatform } from '@/platform';
import { useMemoryStore } from '@/stores/memoryStore';
import { useFileNavStore } from '@/stores/fileNavStore';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

/** MobileSheet / Modal 用它量高度；jsdom 不实现。 */
(globalThis as Record<string, unknown>).ResizeObserver = class {
  observe() {}
  unobserve() {}
  disconnect() {}
};

const mocks = vi.hoisted(() => ({
  hasPassword: vi.fn(),
  savePassword: vi.fn(),
  hasPassphrase: vi.fn(),
  savePassphrase: vi.fn(),
  listKeys: vi.fn(),
  connect: vi.fn(),
  connectWithSavedPassword: vi.fn(),
  connectWithSavedPassphrase: vi.fn(),
  getActiveSession: vi.fn<() => Session | null>(),
  onConnected: vi.fn().mockResolvedValue(undefined),
  disconnect: vi.fn(),
  prompt: vi.fn(),
  privacy: false,
  connections: [] as SavedConnection[],
  loaded: true,
}));

vi.mock('@/lib/tauri', () => ({
  hasPassword: mocks.hasPassword,
  savePassword: mocks.savePassword,
  hasPassphrase: mocks.hasPassphrase,
  savePassphrase: mocks.savePassphrase,
  listKeys: mocks.listKeys,
  agentListConversationsByConnection: vi.fn(async () => []),
  agentListArchivedConversations: vi.fn(async () => []),
}));

vi.mock('@/stores/connectionStore', () => ({
  useConnectionStore: (selector: (s: Record<string, unknown>) => unknown) =>
    selector({
      connections: mocks.connections,
      loading: false,
      loaded: mocks.loaded,
      error: null,
      fetchConnections: vi.fn(),
      addConnection: vi.fn(),
      removeConnection: vi.fn(),
      applyConnectionOrder: vi.fn(),
    }),
}));

vi.mock('@/stores/sessionStore', () => ({
  useSessionStore: Object.assign(
    (selector: (s: Record<string, unknown>) => unknown) =>
      selector({
        connect: mocks.connect,
        connectWithSavedPassword: mocks.connectWithSavedPassword,
        connectWithSavedPassphrase: mocks.connectWithSavedPassphrase,
        disconnect: mocks.disconnect,
      }),
    // clearOtherSessions 直接走 getState()，不经 hook
    { getState: () => ({ sessions: {}, getActiveSession: mocks.getActiveSession }) },
  ),
}));

vi.mock('@/hooks/useSessionLifecycle', () => ({
  // 真实实现是 async：调用点写的是 `void onConnected(...).catch(...)`，
  // mock 成同步返回 undefined 会让那条 `.catch` 抛 TypeError（掩盖被测行为）。
  useSessionLifecycle: () => ({
    onConnected: mocks.onConnected,
    onDisconnected: vi.fn().mockResolvedValue(undefined),
  }),
}));

vi.mock('@/components/connection/useConnectWithPassword', () => ({
  useConnectWithPassword: () => ({ prompt: mocks.prompt, dismiss: vi.fn(), Prompt: null }),
}));

vi.mock('@/components/connection/useHostKeyMismatch', () => ({
  useHostKeyMismatch: () => ({ prompt: vi.fn(), Modal: null }),
}));

vi.mock('@/hooks/usePrivacyMode', () => ({ usePrivacyMode: () => mocks.privacy }));
vi.mock('@/lib/tauriEvent', () => ({ subscribeTauriEvent: () => () => {} }));
vi.mock('@/lib/memoryApi', () => ({
  memoryOverview: vi.fn(),
  memorySummaries: vi.fn(async () => []),
  memoryCountForConnection: vi.fn(async () => ({ count: 0, pluginAvailable: false })),
}));

// 新建/编辑连接的浮层与此处无关，渲染它只会把密钥库等依赖拖进来。
vi.mock('@/mobile/MobileConnectionForm', () => ({ default: () => null }));

import MobileConnectionList from './MobileConnectionList';

const PW_CONN: SavedConnection = {
  id: 'c1',
  name: '生产机',
  host: '10.0.0.1',
  port: 22,
  username: 'root',
  authMethod: 'Password',
};

/** 老数据里可能没有名字：删除确认要退到脱敏口径的 user@host:port。 */
const NAMELESS_CONN: SavedConnection = { ...PW_CONN, name: '' };

let container: HTMLDivElement;
let root: Root;

function render() {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => {
    root.render(<MobileConnectionList />);
  });
}

function buttonByLabel(label: string): HTMLButtonElement {
  const el = Array.from(document.querySelectorAll('button')).find((b) =>
    b.textContent?.includes(label),
  );
  if (!el) throw new Error(`找不到按钮：${label}`);
  return el;
}

async function click(label: string) {
  const el = buttonByLabel(label);
  await act(async () => {
    el.click();
  });
  await act(async () => {});
}

/** 后端「服务器拒绝了这份凭据」的唯一线上形态：kind=KeyAuth + data.code。 */
function keyAuthError(code: string, message = '认证失败：用户名或密码错误') {
  return { kind: 'KeyAuth', message, data: { code } };
}

beforeEach(() => {
  vi.clearAllMocks();
  useFileNavStore.getState().clearNotice();
  useSettingsStore.setState({ settings: useSettingsStore.getInitialState().settings, loaded: true });
  mocks.privacy = false;
  mocks.connections = [PW_CONN];
  mocks.loaded = true;
  mocks.connect.mockResolvedValue('session-1');
  mocks.connectWithSavedPassword.mockResolvedValue('session-1');
  mocks.savePassword.mockResolvedValue(undefined);
  mocks.hasPassword.mockResolvedValue(true);
  mocks.listKeys.mockResolvedValue([]);
});

afterEach(() => {
  setForcedPlatform(null);
  useMemoryStore.getState().setPendingFocus(undefined);
  act(() => root?.unmount());
  container?.remove();
  document.body.innerHTML = '';
});

it('连接卡片只按主机取记忆条数，跨设备删除后入口消失', async () => {
  const counts = vi.mocked(memoryApi.memorySummaries)
    .mockResolvedValueOnce([
      { scope: 'group', key: 'c1', count: 9, newCount: 0 },
      { scope: 'host', key: 'c1', count: 2, newCount: 0 },
    ])
    .mockResolvedValueOnce([]);
  render();
  await act(async () => {});
  const button = () => container.querySelector<HTMLButtonElement>('[aria-label="生产机 的内置记忆（2 条）"]');
  expect(button()).not.toBeNull();
  setForcedPlatform('mobile');
  await act(async () => button()!.click());
  expect(useMemoryStore.getState().pendingFocus).toEqual({ scope: { scope: 'host', key: 'c1' }, builtin: true });
  await act(async () => useMemoryStore.getState().refreshFromBackend());
  expect(button()).toBeNull();
  expect(counts).toHaveBeenCalledTimes(2);
  expect(memoryApi.memoryOverview).not.toHaveBeenCalled();
  expect(useMemoryStore.getState().overview).toBeNull();
});

describe('SSH 连接后打开的页面', () => {
  const switchTab = vi.fn();
  const session: Session = {
    id: 'session-1', configId: PW_CONN.id, connectionId: PW_CONN.name,
    status: 'connected', createdAt: '2026-01-01T00:00:00Z',
  };

  beforeEach(() => {
    mocks.getActiveSession.mockReturnValue(session);
    window.addEventListener(MOBILE_SWITCH_TAB_EVENT, switchTab);
  });

  afterEach(() => {
    window.removeEventListener(MOBILE_SWITCH_TAB_EVENT, switchTab);
    reportMobileTab('terminal');
  });

  function preferAgent() {
    useSettingsStore.setState(({ settings }) => ({
      settings: { ...settings, mobileTabAfterConnect: 'agent' },
    }));
  }

  it('默认留在终端，照常绑定对话', async () => {
    render();
    await click('生产机');
    expect(mocks.onConnected).toHaveBeenCalledWith('c1', session.id);
    expect(switchTab).not.toHaveBeenCalled();
    expect(useFileNavStore.getState().notice).toBeNull();
  });

  it('SSH 成功后先落到助手，选模失败只提示重试，不再跳页或断开', async () => {
    preferAgent();
    let fail!: (error: Error) => void;
    mocks.onConnected.mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }));
    render();
    await click('生产机');
    expect(switchTab).toHaveBeenCalledTimes(1);
    expect(switchTab.mock.calls[0][0].detail.tab).toBe('agent');
    await act(async () => fail(new Error('新建对话选模失败：服务已停用')));

    expect(useFileNavStore.getState().notice?.text).toMatch(/已连接.*打开对话失败.*服务已停用.*重试/);
    expect(mocks.connectWithSavedPassword).toHaveBeenCalledOnce();
    expect(mocks.disconnect).not.toHaveBeenCalled();
    expect(switchTab).toHaveBeenCalledTimes(1);
  });

  it('选择 Agent 后，等待密码输入，连上才切换一次', async () => {
    preferAgent();
    mocks.hasPassword.mockResolvedValue(false);
    render();
    await click('生产机');
    expect(switchTab).not.toHaveBeenCalled();
    await act(async () => mocks.prompt.mock.calls[0][0].onSubmit('pw'));
    expect(mocks.onConnected).toHaveBeenCalledWith('c1', session.id);
    expect(switchTab).toHaveBeenCalledTimes(1);
    expect(switchTab.mock.calls[0][0].detail.tab).toBe('agent');
  });

  it('连接失败时保留终端上的错误提示', async () => {
    preferAgent();
    mocks.connectWithSavedPassword.mockRejectedValue({ kind: 'Ssh', message: '连接超时' });
    render();
    await click('生产机');
    expect(container.textContent).toContain('连接超时');
    expect(switchTab).not.toHaveBeenCalled();
  });

  it('连接期间手动切到文件页，成功后不抢回页面', async () => {
    preferAgent();
    mocks.connectWithSavedPassword.mockImplementationOnce(async () => {
      reportMobileTab('files');
      return session.id;
    });
    render();
    await click('生产机');
    expect(mocks.onConnected).toHaveBeenCalledWith('c1', session.id);
    expect(switchTab).not.toHaveBeenCalled();
  });

  it('连接返回时已断开，不跳到不可用的 Agent 页', async () => {
    preferAgent();
    mocks.getActiveSession.mockReturnValue({ ...session, status: 'disconnected' });
    render();
    await click('生产机');
    expect(switchTab).not.toHaveBeenCalled();
  });
});

/**
 * 启动首帧 store 里的 `connections: []` 只是占位，不代表用户没有连接。
 * 没读回过后端真值前画「暂无已保存的连接」，用户会先看到空态再看到真实列表。
 */
describe('启动加载态与空态', () => {
  it('尚未读回过后端真值：转圈，不闪「暂无已保存的连接」', () => {
    mocks.connections = [];
    mocks.loaded = false;

    render();

    const text = document.body.textContent ?? '';
    expect(text).toContain('加载连接列表');
    expect(text).not.toContain('暂无已保存的连接');
    // 转圈延后现身：数据很快回来时用户根本看不到它
    expect(document.querySelector('.load-indicator-delayed')).not.toBeNull();
  });

  it('读回后确实没有连接：才画空态，且不再转圈', () => {
    mocks.connections = [];
    mocks.loaded = true;

    render();

    const text = document.body.textContent ?? '';
    expect(text).toContain('暂无已保存的连接');
    expect(text).not.toContain('加载连接列表');
  });

  it('尚未读回但列表已有内容（如调试服务器）：直接显示列表，不转圈', () => {
    mocks.loaded = false;

    render();

    const text = document.body.textContent ?? '';
    expect(text).toContain('生产机');
    expect(text).not.toContain('加载连接列表');
    expect(text).not.toContain('暂无已保存的连接');
  });
});

/**
 * 与桌面同一套判据、同一套复问：密钥链里那份密码被服务器拒了就重新追问（并覆盖它），
 * 其他原因照实显示红条。两边必须对称，否则同一个 bug 只修了一半。
 */
describe('已保存密码被拒后重新追问', () => {
  it('服务器拒绝密码时重新弹出密码框，并说明这次是"换一份"', async () => {
    mocks.connectWithSavedPassword.mockRejectedValue(keyAuthError('rejected'));

    render();
    await click('生产机');

    expect(mocks.connectWithSavedPassword).toHaveBeenCalledTimes(1);
    expect(mocks.prompt).toHaveBeenCalledTimes(1);
    const asked = mocks.prompt.mock.calls[0][0] as { title: string; description: string };
    expect(asked.title).toBe('SSH 密码');
    expect(asked.description).toContain('上次保存的密码被服务器拒绝');
    expect(asked.description).toContain('root@10.0.0.1:22');
    // 浮层已经把原因说清了，红条不再重复同一句话
    expect(document.body.textContent ?? '').not.toContain('认证失败：用户名或密码错误');
  });

  it('复问时输入的新密码会覆盖密钥链里那份错的，并用它去连', async () => {
    mocks.connectWithSavedPassword.mockRejectedValue(keyAuthError('rejected'));

    render();
    await click('生产机');
    const asked = mocks.prompt.mock.calls[0][0] as {
      onSubmit: (password: string) => Promise<void>;
    };

    await act(async () => {
      await asked.onSubmit('正确的密码');
    });

    expect(mocks.savePassword).toHaveBeenCalledWith('c1', '正确的密码');
    expect(mocks.connect).toHaveBeenCalledTimes(1);
    expect(mocks.connect.mock.calls[0][0]).toMatchObject({
      username: 'root',
      authMethod: { type: 'Password', password: '正确的密码' },
    });
  });

  it('别的原因（网络不通等）不追问密码，照实显示红条', async () => {
    mocks.connectWithSavedPassword.mockRejectedValue({
      kind: 'Ssh',
      message: 'SSH error: 连接失败: Network is unreachable',
    });

    render();
    await click('生产机');

    expect(mocks.prompt).not.toHaveBeenCalled();
    expect(document.body.textContent ?? '').toContain('Network is unreachable');
  });

  it('密码框文案过隐私模式口径', async () => {
    mocks.privacy = true;
    mocks.connectWithSavedPassword.mockRejectedValue(keyAuthError('rejected'));

    render();
    await click('生产机');

    const asked = mocks.prompt.mock.calls[0][0] as { description: string };
    expect(asked.description).toContain('root@***:****');
    expect(asked.description).not.toContain('10.0.0.1');
  });
});

/**
 * 删除确认框里的连接称谓：有名字用名字，没名字退到 `formatConnLabel`——
 * 以前是裸插值 `${username}@${host}`，隐私模式下照样把真实主机打在浮层上。
 */
describe('删除确认框走隐私模式口径', () => {
  async function openDeleteConfirm() {
    // 删除按钮只有图标，名字在 aria-label 上（连接没名字时是 "删除 "）
    const el = document.querySelector<HTMLButtonElement>('[aria-label^="删除"]');
    if (!el) throw new Error('找不到删除按钮');
    await act(async () => {
      el.click();
    });
    await act(async () => {});
  }

  it('没有名字的连接在隐私模式下显示 root@***:****', async () => {
    mocks.privacy = true;
    mocks.connections = [NAMELESS_CONN];

    render();
    await openDeleteConfirm();

    const text = document.body.textContent ?? '';
    expect(text).toContain('删除连接「root@***:****」');
    expect(text).not.toContain('10.0.0.1');
  });

  it('没有名字的连接在非隐私模式下显示 user@host:port', async () => {
    mocks.connections = [NAMELESS_CONN];

    render();
    await openDeleteConfirm();

    expect(document.body.textContent ?? '').toContain('删除连接「root@10.0.0.1:22」');
  });

  it('只允许删除内置记忆，零条时仍提示先处理另存的插件记忆', async () => {
    vi.mocked(memoryApi.memoryCountForConnection).mockResolvedValueOnce({ count: 0, pluginAvailable: true });
    render();
    await openDeleteConfirm();
    expect(document.body.textContent).toContain('插件记忆会单独保留');
    expect(document.body.textContent).not.toContain('同时删除这台机器的');
  });

  it('未安装记忆插件时只提示内置记忆的条数，不默认勾选', async () => {
    vi.mocked(memoryApi.memoryCountForConnection).mockResolvedValueOnce({ count: 2, pluginAvailable: false });
    render();
    await openDeleteConfirm();
    expect(document.body.textContent).toContain('同时删除这台机器的 2 条内置记忆');
    expect(document.querySelector<HTMLInputElement>('[role="dialog"] input[type=checkbox]')?.checked).toBe(false);
    expect(document.body.textContent).not.toContain('插件记忆会单独保留');
  });

  it('有名字时仍用名字（脱敏只碰主机口径，不动用户起的名字）', async () => {
    mocks.privacy = true;

    render();
    await openDeleteConfirm();

    expect(document.body.textContent ?? '').toContain('删除连接「生产机」');
  });
});

/**
 * 密钥链写入失败必须出声（与桌面 ConnectionList 对称）。
 *
 * 保存失败**不拦连接**（既有取舍），但用户不能被留在"连上了"的表象里——那份密码
 * 根本没记住，下次连接与重连还会再要一次。以前这里静默吞掉。
 */
describe('密钥链写入失败要出声', () => {
  it('密码没能保存：连接照常进行，红条说明这次没记住', async () => {
    mocks.hasPassword.mockResolvedValue(false);
    mocks.savePassword.mockRejectedValue({
      kind: 'Config',
      message: '保存密码到密钥链失败：access denied',
    });

    render();
    await click('生产机');
    const asked = mocks.prompt.mock.calls[0][0] as {
      onSubmit: (password: string) => Promise<void>;
    };
    await act(async () => {
      await asked.onSubmit('pw');
    });

    expect(mocks.connect).toHaveBeenCalledTimes(1);
    const text = document.body.textContent ?? '';
    expect(text).toContain('access denied');
    expect(text).toContain('下次连接');
  });

  it('保存成功时不出红条（不能无端吓人）', async () => {
    mocks.hasPassword.mockResolvedValue(false);

    render();
    await click('生产机');
    const asked = mocks.prompt.mock.calls[0][0] as {
      onSubmit: (password: string) => Promise<void>;
    };
    await act(async () => {
      await asked.onSubmit('pw');
    });

    expect(mocks.savePassword).toHaveBeenCalledWith('c1', 'pw');
    expect(document.body.textContent ?? '').not.toContain('没能保存到本设备');
  });
});
