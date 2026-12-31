// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import {
  POSIX_INTERFACES_COMMAND, POSIX_NETWORK_COMMAND, POSIX_PROCESS_COMMAND, POSIX_UNAME_COMMAND,
} from '@/lib/remoteSystem';
import { forgetRemoteOs } from '@/lib/tauri';
import { useSessionStore } from '@/stores/sessionStore';
import { PluginUiRuntime, type PluginPage } from '@/components/plugins/pluginUiRuntime';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import type { UiRegistration } from '@/lib/pluginUi';
import TabBar from './TabBar';
import Terminal from './Terminal';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const pasteFromClipboard = vi.hoisted(() => vi.fn());

// 通过真实标签栏、底栏、面板、sessionStore 和平台探测走到模拟 IPC，不连接任何主机。
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('./TerminalInstanceManager', () => ({
  terminalInstanceManager: {
    getPasteConfirm: () => null, onPasteConfirmChange: () => vi.fn(), setCopyCallback: vi.fn(),
    getIds: () => [], getAll: () => [], has: () => true, get: () => undefined,
    applyAppearance: vi.fn(), wake: vi.fn(async () => {}), showDisconnectBanner: vi.fn(),
    setStdinEnabled: vi.fn(), pasteFromClipboard,
  },
}));
vi.mock('../sftp/FileManagerPanel', () => ({ default: () => null }));
vi.mock('@/hooks/useSessionLifecycle', () => ({ useSessionLifecycle: () => ({}) }));
vi.mock('@/components/connection/useHostKeyMismatch', () => ({ useHostKeyMismatch: () => ({}) }));
vi.mock('@/components/connection/useConnectWithPassword', () => ({ useConnectWithPassword: () => ({}) }));

const processes = vi.fn(async (id: string) => `42 test 0 0 00:10 task-${id} demo`);
const sockets = vi.fn(async (id: string) => `LISTEN 0 1 *:80 *:* users:(("net-${id}",pid=42))`);
const probe = vi.fn(async () => 'Linux');
const action = vi.fn(async (_id: string, _command: string) => '');
const store = useSessionStore.getState();
let root: Root;
let container: HTMLDivElement;

function pending() {
  let resolve!: (output: string) => void;
  let reject!: (err: Error) => void;
  const promise = new Promise<string>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

function element(label: string) {
  const el = Array.from(document.querySelectorAll<HTMLElement>('button, span'))
    .find((item) => item.textContent === label);
  if (!el) throw new Error(`找不到：${label}`);
  return el;
}

async function click(label: string) {
  await act(async () => { element(label).click(); });
}

function openMenu() {
  const row = document.querySelector('tbody tr');
  if (!row) throw new Error('没有数据行');
  act(() => { row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); });
}

async function confirmDialog() {
  openMenu();
  await click('终止进程');
  return element('确认终止');
}

beforeEach(async () => {
  vi.clearAllMocks();
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  localStorage.removeItem('marcel:terminalActiveTab');
  vi.mocked(invoke).mockImplementation(async (method, args) => {
    if (method === 'ssh_list_sessions') return ['a', 'b'];
    if (method === 'ssh_reconnect') return { username: 'demo', host: 'a.test', port: 22 };
    if (method === 'ssh_disconnect') return;
    if (method !== 'ssh_exec') throw new Error(`未模拟的 IPC：${method}`);
    const { command, sessionId } = args as { command: string; sessionId: string };
    switch (command) {
      case POSIX_UNAME_COMMAND: return probe();
      case POSIX_PROCESS_COMMAND: return processes(sessionId);
      case POSIX_NETWORK_COMMAND: return sockets(sessionId);
      case POSIX_INTERFACES_COMMAND: return JSON.stringify([{ ifname: `nic-${sessionId}` }]);
      default: return action(sessionId, command);
    }
  });
  const session = (id: string) => ({
    id, configId: 'shared', connectionId: `host-${id}`, status: 'connecting' as const, createdAt: '2026-01-01',
  });
  useSessionStore.setState({ sessions: { a: session('a'), b: session('b') }, activeSessionId: 'a' });
  store.updateSessionStatus('a', 'connected');
  store.updateSessionStatus('b', 'connected');
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await enablePlugins(false);
});

afterEach(async () => {
  act(() => root.unmount());
  container.remove();
  await store.disconnect('a');
  await store.disconnect('b');
  localStorage.removeItem('marcel:terminalActiveTab');
  vi.unstubAllGlobals();
});

const show = vi.fn<(page: PluginPage) => void>();

async function enablePlugins(enabled: boolean) {
  const entries: UiRegistration[] = ['terminal.tab', 'terminal.toolbar', 'terminal.menu'].map((slot) => ({
    pluginId: 'example.notes', pluginName: '记事本', revision: 'r1',
    contribution: { slot, id: slot, label: slot, view: { kind: 'text', text: '终端笔记' } },
  }));
  const registry = buildUiRegistry(enabled ? entries : [], 'windows');
  await act(async () => {
    root.render(
      <PluginUiRuntime.Provider value={{ registry, show, mobile: false, reload: vi.fn() }}>
        <TabBar /><Terminal />
      </PluginUiRuntime.Provider>,
    );
  });
}

describe('桌面终端插件入口', () => {
  function rightClick(shiftKey = false) {
    const surface = container.querySelector('.mono-screen')!;
    act(() => {
      (surface.firstElementChild ?? surface).dispatchEvent(
        new MouseEvent('contextmenu', { bubbles: true, cancelable: true, shiftKey }),
      );
    });
  }

  it('启用后只接管普通右键，查看插件不会触发原有粘贴或获得终端内容', async () => {
    const directPaste = vi.fn();
    const xterm = document.createElement('div');
    container.querySelector('.mono-screen')!.append(xterm);
    xterm.addEventListener('contextmenu', directPaste);
    rightClick();
    expect(directPaste).toHaveBeenCalledTimes(1);
    expect(document.querySelector('[role="menu"]')).toBeNull();
    await enablePlugins(true);
    expect(container.querySelector('.mono-tabs')?.textContent).toContain('terminal.tab');
    expect(container.querySelector('.mono-bottom')?.textContent).toContain('terminal.toolbar');
    rightClick();
    expect(directPaste).toHaveBeenCalledTimes(1);
    expect(document.querySelector('[role="menu"]')?.textContent).toContain('terminal.menu插件 · 记事本');
    await click('插件 · 记事本');
    expect(show).toHaveBeenCalledOnce();
    expect(show.mock.calls[0][0].context).toEqual({});
    expect(show.mock.calls[0][0].entry.contribution.slot).toBe('terminal.menu');
    expect(pasteFromClipboard).not.toHaveBeenCalled();
    expect(document.querySelector('[role="menu"]')).toBeNull();
    rightClick(true);
    expect(directPaste).toHaveBeenCalledTimes(2);
    rightClick();
    await click('Shift + 右键直接粘贴');
    expect(pasteFromClipboard).toHaveBeenCalledWith('a', expect.any(Function));
    await enablePlugins(false);
    rightClick();
    expect(directPaste).toHaveBeenCalledTimes(3);
  });

  it('切换和撤权都收回旧菜单，渲染前点到旧粘贴也不能发给新会话', async () => {
    await enablePlugins(true);
    rightClick();
    const paste = element('Shift + 右键直接粘贴');
    await act(async () => {
      store.setActiveSession('b');
      paste.click();
    });
    expect(pasteFromClipboard).not.toHaveBeenCalled();
    expect(document.querySelector('[role="menu"]')).toBeNull();
    rightClick();
    expect(document.querySelector('[role="menu"]')).toBeTruthy();
    await enablePlugins(false);
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect(container.textContent).not.toContain('terminal.tab');
  });

  it('Esc 只关闭菜单，粘贴后焦点交回终端，不抢已经切到其它控件的焦点', async () => {
    await enablePlugins(true);
    const input = document.createElement('textarea');
    container.querySelector('.mono-screen')!.append(input);
    const send = vi.fn();
    input.addEventListener('keydown', send);
    input.focus();
    rightClick();
    expect(document.activeElement).toBe(document.querySelector('[role="menu"]'));
    act(() => {
      document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(send).not.toHaveBeenCalled();
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect(document.activeElement).toBe(input);
    rightClick();
    const paste = element('Shift + 右键直接粘贴').closest('button')!;
    paste.focus();
    act(() => paste.click());
    expect(document.activeElement).toBe(input);
    rightClick();
    const other = container.querySelector<HTMLButtonElement>('.mono-bottom button')!;
    other.focus();
    await enablePlugins(false);
    expect(document.activeElement).toBe(other);
  });
});

describe('终端系统面板：行、操作和异步结果只属于当前连接', () => {
  it('新标签先返回时只保留新行；同一连接重复收到 connected 不打断确认或刷新', async () => {
    const first = pending();
    processes.mockReturnValueOnce(first.promise);
    await click('进程管理');
    await click('host-b');
    await act(async () => { first.resolve('42 test 0 0 00:10 late-a demo'); });
    expect(container.textContent).toContain('task-b');
    expect(container.textContent).not.toContain('late-a');
    const confirm = await confirmDialog();
    act(() => store.updateSessionStatus('b', 'connected'));
    expect(element('确认终止')).toBe(confirm);
    await click('确认终止');
    expect(action).toHaveBeenCalledTimes(1);
    expect(action).toHaveBeenCalledWith('b', expect.stringContaining('42'));
    expect(processes.mock.calls).toEqual([['a'], ['b'], ['b']]);
  });

  it('切换即撤下旧确认，目标加载失败时不保留可操作行；渲染前的确认也失效', async () => {
    await click('进程管理');
    const confirm = await confirmDialog();
    processes.mockRejectedValueOnce(new Error('暂不可用'));
    await act(async () => {
      store.setActiveSession('b');
      confirm.click();
    });
    expect(action).not.toHaveBeenCalled();
    expect(document.body.textContent).not.toContain('确认终止');
    expect(document.body.textContent).not.toContain('task-a');
    expect(container.textContent).toContain('暂不可用');
    expect(container.querySelector('tbody tr')).toBeNull();
  });

  it('同一批更新中断开再连上，原 id、创建时间和 PID 都没变也要换快照', async () => {
    await click('进程管理');
    const confirm = await confirmDialog();
    processes.mockResolvedValueOnce('42 test 0 0 00:10 fresh demo');
    await act(async () => {
      store.updateSessionStatus('a', 'disconnected');
      store.updateSessionStatus('a', 'connected');
      confirm.click();
    });
    expect(action).not.toHaveBeenCalled();
    expect(document.body.textContent).not.toContain('确认终止');
    expect(container.textContent).toContain('fresh');
    expect(probe).toHaveBeenCalledTimes(2);
    expect(processes).toHaveBeenCalledTimes(2);
  });

  it.each(['成功', '失败'])('原地重连后旧探测%s，旧确认不能下发也不能挤掉新缓存', async (outcome) => {
    await click('进程管理');
    await confirmDialog();
    forgetRemoteOs('a');
    const old = pending();
    probe.mockReturnValueOnce(old.promise);
    await click('确认终止');
    await act(async () => { await store.reconnect('a'); });
    await act(async () => {
      if (outcome === '成功') old.resolve('Linux');
      else old.reject(new Error('旧探测失败'));
    });
    expect(action).not.toHaveBeenCalled();
    expect(container.textContent).not.toContain('旧探测失败');
    await click('刷新');
    expect(probe).toHaveBeenCalledTimes(3);
    expect(container.textContent).toContain('task-a');
  });

  it('确认后等平台探测时切换标签，探测成功也不再提交旧动作', async () => {
    await click('进程管理');
    await confirmDialog();
    forgetRemoteOs('a');
    const old = pending();
    probe.mockReturnValueOnce(old.promise);
    await click('确认终止');
    await click('host-b');
    await act(async () => { old.resolve('Linux'); });
    expect(action).not.toHaveBeenCalled();
    expect(container.textContent).toContain('task-b');
  });

  it('已提交的同会话动作在刷新后才完成，不应触发额外加载', async () => {
    await click('进程管理');
    await confirmDialog();
    const old = pending();
    action.mockReturnValueOnce(old.promise);
    await click('确认终止');
    await click('刷新');
    await act(async () => { old.resolve(''); });
    expect(action).toHaveBeenCalledTimes(1);
    expect(processes).toHaveBeenCalledTimes(2);
  });

  it('旧网络请求失败时保留当前加载状态和后续结果', async () => {
    const old = pending();
    const current = pending();
    sockets.mockReturnValueOnce(old.promise).mockReturnValueOnce(current.promise);
    await click('网络');
    await click('host-b');
    await act(async () => { old.reject(new Error('旧网络请求失败')); });
    expect(container.textContent).toContain('刷新中...');
    expect(container.textContent).not.toContain('旧网络请求失败');
    await act(async () => { current.resolve('LISTEN 0 1 *:80 *:* users:(("fresh",pid=42))'); });
    expect(container.textContent).toContain('fresh');
  });

  it('网络迟到结果、网卡和复制菜单按连接隔离，旧请求不能覆盖重连结果', async () => {
    const old = pending();
    sockets.mockReturnValueOnce(old.promise);
    await click('网络');
    await act(async () => { await store.reconnect('a'); });
    await act(async () => { old.resolve('LISTEN 0 1 *:80 *:* users:(("late",pid=42))'); });
    expect(container.textContent).toContain('net-a');
    expect(container.textContent).not.toContain('late');
    openMenu();
    expect(document.body.textContent).toContain('复制连接信息');
    await click('host-b');
    expect(document.body.textContent).not.toContain('复制连接信息');
    expect(container.textContent).toContain('net-b');
    await click('网卡');
    expect(container.textContent).toContain('nic-b');
    expect(container.textContent).not.toContain('nic-a');
  });
});
