// @vitest-environment jsdom
/**
 * fileNav 的「递交」部分：桌面能不能把文件管理器请出来、手机记下从哪来。
 * 动作清单 / 机器解析等纯逻辑在 fileLink.test.ts。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  mobile: false,
  sftpListDir: vi.fn(),
  tab: 'agent' as string,
}));

vi.mock('@tauri-apps/plugin-fs', () => ({ exists: vi.fn(async () => true), stat: vi.fn(async () => ({})) }));
vi.mock('@/lib/tauri', () => ({
  sftpHomeDir: vi.fn(async () => '/home/u'),
  sftpListDir: mocks.sftpListDir,
  revealLocalPath: vi.fn(async () => {}),
}));
vi.mock('@/lib/fileShellActions', () => ({ sendCdToTerminal: vi.fn(async () => {}) }));
vi.mock('@/lib/copyText', () => ({ copyText: vi.fn(async () => {}) }));
vi.mock('@/platform', () => ({
  collectPlatformHints: () => ({}),
  isMobilePlatform: () => mocks.mobile,
}));
vi.mock('@/stores/sessionConversationBindingManager', () => ({
  sessionConversationBindingManager: { findOccupyingSession: () => null },
}));

import { canShowFileManager, cdInTerminal, runDefaultFileAction, runFileAction } from '@/stores/fileNav';
import { sendCdToTerminal } from '@/lib/fileShellActions';
import { registerTerminalSessionView } from '@/lib/terminalSessionView';
import { registerBottomPanelHost, OPEN_BOTTOM_TAB_EVENT } from '@/lib/bottomPanelNav';
import { OPEN_AGENT_PANEL_EVENT } from '@/lib/agentPanelNav';
import { reportMobileTab, MOBILE_SWITCH_TAB_EVENT, type MobileTabId } from '@/lib/mobileTabs';
import { useSettingsStore } from '@/stores/settingsStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useLinuxStore } from '@/stores/linuxStore';
import { useConnectionStore } from '@/stores/connectionStore';
import { useFileNavStore } from '@/stores/fileNavStore';
import { parseFileLink, type FileRef } from '@/lib/fileLink';

const REF: FileRef = { side: 'remote', host: 'web', path: '/srv/app/a.md' };

function setLayout(patch: Record<string, unknown>) {
  const settings = useSettingsStore.getState().settings;
  useSettingsStore.setState({
    settings: { ...settings, workspaceLayout: { ...settings.workspaceLayout, ...patch } },
  });
}

const events: string[] = [];
const listeners: Array<[string, EventListener]> = [];
function record(name: string) {
  const fn: EventListener = (e) => events.push(`${name}:${JSON.stringify((e as CustomEvent).detail ?? null)}`);
  window.addEventListener(name, fn);
  listeners.push([name, fn]);
}

beforeEach(() => {
  mocks.mobile = false;
  events.length = 0;
  mocks.sftpListDir.mockReset();
  mocks.sftpListDir.mockResolvedValue([{ name: 'a.md', is_dir: false, size: 5 }]);
  useConnectionStore.setState({ connections: [{ id: 'c1', name: 'web' }] as never });
  useSessionStore.setState({
    sessions: { s1: { id: 's1', configId: 'c1', connectionId: 'c1', status: 'connected', createdAt: '2026-01-01' } as never },
    activeSessionId: null,
  });
  useFileNavStore.setState({ pending: {}, notice: null });
  setLayout({ agentOpen: true, agentPrimary: false });
  record(OPEN_BOTTOM_TAB_EVENT);
  record(OPEN_AGENT_PANEL_EVENT);
  record(MOBILE_SWITCH_TAB_EVENT);
});

afterEach(() => {
  for (const [name, fn] of listeners.splice(0)) window.removeEventListener(name, fn);
  reportMobileTab('terminal');
});

it('终端在全屏程序里时不发送 cd，退出全屏后发送并聚焦对应会话', async () => {
  const focus = vi.fn();
  const isAlternateScreen = vi.fn((id: string) => id === 's1');
  const unregister = registerTerminalSessionView({
    release: vi.fn(),
    prepareReconnect: vi.fn(),
    onReconnected: vi.fn(),
    showDisconnectBanner: vi.fn(),
    setStdinEnabled: vi.fn(),
    isAlternateScreen,
    focus,
  });
  try {
    expect(await cdInTerminal('s1', '/srv/app')).toContain('终端正在运行全屏程序');
    expect(sendCdToTerminal).not.toHaveBeenCalled();
    expect(focus).not.toHaveBeenCalled();

    isAlternateScreen.mockReturnValue(false);
    expect(await cdInTerminal('s1', '/srv/app')).toBeNull();
    expect(sendCdToTerminal).toHaveBeenCalledWith('s1', '/srv/app');
    expect(focus).toHaveBeenCalledWith('s1');
  } finally {
    unregister();
  }
});

describe('canShowFileManager（桌面）', () => {
  it('底栏没挂载、也没有被收起的终端栏可请：不可用（菜单据此藏起文件管理项）', () => {
    expect(canShowFileManager()).toBe(false);
  });

  it('底栏挂着：可用；卸载后又不可用', () => {
    const unregister = registerBottomPanelHost();
    expect(canShowFileManager()).toBe(true);
    unregister();
    expect(canShowFileManager()).toBe(false);
  });

  it('Agent 占主区域且终端栏被收起：可用（递交时会先把那一栏请出来）', () => {
    setLayout({ agentPrimary: true, agentOpen: false });
    expect(canShowFileManager()).toBe(true);
    setLayout({ agentPrimary: true, agentOpen: true });
    expect(canShowFileManager()).toBe(false);
  });

  it('手机：文件页永远在', () => {
    mocks.mobile = true;
    expect(canShowFileManager()).toBe(true);
  });
});

describe('runFileAction 递交到文件管理器', () => {
  it('手机仅有一个 Debian 时点击桌面本机路径，提示回原设备且不连接、不切换会话', async () => {
    mocks.mobile = true;
    useLinuxStore.setState({
      runtime: { state: 'ready', environments: [{ id: 'guest', name: 'Debian', phase: 'stopped' }] },
    });
    useSessionStore.setState({ activeSessionId: 's1' });
    const connect = vi.spyOn(useSessionStore.getState(), 'connectLinux').mockRejectedValue(new Error('不应连接'));
    try {
      await runDefaultFileAction(parseFileLink('local:///C:/Users/me/a.md')!);
      expect(connect).not.toHaveBeenCalled();
      expect(useFileNavStore.getState().notice?.text).toContain('原设备');
      expect(useFileNavStore.getState().chooseLinux).toBeUndefined();
      expect(useSessionStore.getState().activeSessionId).toBe('s1');
      expect(mocks.sftpListDir).not.toHaveBeenCalled();
      expect(events).toEqual([]);
    } finally {
      connect.mockRestore();
      useLinuxStore.setState(useLinuxStore.getInitialState(), true);
    }
  });

  it('桌面底栏在场：切会话、请求切到文件管理标签、待办进信箱；不必请出右侧栏', async () => {
    const unregister = registerBottomPanelHost();
    await runFileAction('reveal', REF);
    unregister();
    expect(useSessionStore.getState().activeSessionId).toBe('s1');
    expect(events.some((e) => e.startsWith(OPEN_BOTTOM_TAB_EVENT) && e.includes('file-manager'))).toBe(true);
    expect(events.some((e) => e.startsWith(OPEN_AGENT_PANEL_EVENT))).toBe(false);
    expect(useFileNavStore.getState().pending.s1).toMatchObject({ path: '/srv/app/a.md', intent: 'reveal', returnTo: null });
  });

  it('Agent 占主区域且终端栏收着：先请出终端栏，再请求文件管理标签', async () => {
    setLayout({ agentPrimary: true, agentOpen: false });
    await runFileAction('reveal', REF);
    const open = events.findIndex((e) => e.startsWith(OPEN_AGENT_PANEL_EVENT));
    const tab = events.findIndex((e) => e.startsWith(OPEN_BOTTOM_TAB_EVENT));
    expect(open).toBeGreaterThanOrEqual(0);
    expect(tab).toBeGreaterThan(open);
  });

  it('没有任何办法把文件管理器亮出来时：给一句提示，不静默无事发生，也不留待办', async () => {
    await runFileAction('reveal', REF);
    expect(useFileNavStore.getState().notice?.text).toContain('文件管理');
    expect(useFileNavStore.getState().pending.s1).toBeUndefined();
    expect(events).toEqual([]);
  });

  it('手机：记下用户从哪个页签来，再切到文件页', async () => {
    mocks.mobile = true;
    reportMobileTab('agent' satisfies MobileTabId);
    await runFileAction('open', REF);
    expect(useFileNavStore.getState().pending.s1).toMatchObject({ returnTo: 'agent', intent: 'auto' });
    expect(events.some((e) => e.startsWith(MOBILE_SWITCH_TAB_EVENT) && e.includes('files'))).toBe(true);
  });

  it('手机：本来就在文件页发起的，不记返回（没有地方可回）', async () => {
    mocks.mobile = true;
    reportMobileTab('files');
    await runFileAction('reveal', REF);
    expect(useFileNavStore.getState().pending.s1?.returnTo).toBeNull();
  });

  it('「在终端中进入所在目录」不借文件管理器，文件管理器不可用时仍能执行（不被拦）', async () => {
    await runFileAction('cd', REF);
    expect(useFileNavStore.getState().notice?.text ?? '').not.toContain('文件管理');
  });
});

describe('runFileAction 先跳后确认（点下去不能停顿）', () => {
  /** 一个手动放行的 sftpListDir：模拟「确认路径」这一步还在等网络。 */
  function slowListing() {
    let release!: (entries: unknown[]) => void;
    mocks.sftpListDir.mockImplementationOnce(() => new Promise((resolve) => { release = resolve; }));
    return (entries: unknown[]) => release(entries);
  }
  const flush = () => new Promise((r) => setTimeout(r, 0));

  it('确认路径还没回来时，界面已经跳了：切会话、切标签、待办已在信箱里', async () => {
    const unregister = registerBottomPanelHost();
    const release = slowListing();
    const running = runFileAction('editor', REF);
    await flush();
    expect(useSessionStore.getState().activeSessionId).toBe('s1');
    expect(events.some((e) => e.startsWith(OPEN_BOTTOM_TAB_EVENT) && e.includes('file-manager'))).toBe(true);
    expect(useFileNavStore.getState().pending.s1).toMatchObject({ path: '/srv/app/a.md', intent: 'reveal' });
    release([{ name: 'a.md', is_dir: false, size: 5 }]);
    await running;
    unregister();
  });

  it('确认回来后补发「打开」，带上真实大小；不再重复切标签把用户拽回来', async () => {
    const unregister = registerBottomPanelHost();
    const release = slowListing();
    const running = runFileAction('editor', REF);
    await flush();
    const tabEvents = events.filter((e) => e.startsWith(OPEN_BOTTOM_TAB_EVENT)).length;
    release([{ name: 'a.md', is_dir: false, size: 4096 }]);
    await running;
    unregister();
    expect(useFileNavStore.getState().pending.s1).toMatchObject({ intent: 'editor', size: 4096, isDir: false });
    expect(events.filter((e) => e.startsWith(OPEN_BOTTOM_TAB_EVENT)).length).toBe(tabEvents);
  });

  it('路径不存在：已经带用户过去了，再补一句「不存在」，不会再去打开', async () => {
    const unregister = registerBottomPanelHost();
    mocks.sftpListDir.mockResolvedValue([]);
    await runFileAction('editor', REF);
    unregister();
    expect(useFileNavStore.getState().notice?.text).toContain('不存在');
    expect(useFileNavStore.getState().pending.s1).toMatchObject({ intent: 'reveal' });
  });

  it('确认下来是目录：只定位，不补发打开', async () => {
    const unregister = registerBottomPanelHost();
    mocks.sftpListDir.mockResolvedValue([{ name: 'a.md', is_dir: true, size: 0 }]);
    await runFileAction('open', REF);
    unregister();
    expect(useFileNavStore.getState().pending.s1).toMatchObject({ intent: 'reveal' });
  });

  it('手机：补发的「打开」仍记得用户最初是从哪个页签来的', async () => {
    mocks.mobile = true;
    reportMobileTab('agent' satisfies MobileTabId);
    const release = slowListing();
    const running = runFileAction('editor', REF);
    await flush();
    // 文件页已经亮出来了，当前页签变成 files；补发时不能把 files 当成来源
    reportMobileTab('files');
    release([{ name: 'a.md', is_dir: false, size: 5 }]);
    await running;
    expect(useFileNavStore.getState().pending.s1).toMatchObject({ intent: 'editor', returnTo: 'agent' });
  });

  it('确认期间用户又点了另一个链接：前一次的后续作废，不抢走新的那次', async () => {
    const unregister = registerBottomPanelHost();
    const release = slowListing();
    const first = runFileAction('editor', REF);
    await flush();
    const other: FileRef = { side: 'remote', host: 'web', path: '/srv/app/b.md' };
    mocks.sftpListDir.mockResolvedValueOnce([{ name: 'b.md', is_dir: false, size: 7 }]);
    await runFileAction('editor', other);
    release([{ name: 'a.md', is_dir: false, size: 5 }]);
    await first;
    unregister();
    expect(useFileNavStore.getState().pending.s1).toMatchObject({ path: '/srv/app/b.md', intent: 'editor', size: 7 });
  });
});

