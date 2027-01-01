// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PluginUiProvider } from '@/components/plugins/PluginUiProvider';
import { resetBackHandlers } from '@/lib/backHandler';
import { publishPluginList } from '@/lib/localPlugins';
import { hostOperationLabels as labels, type HostOperation } from '@/lib/pluginHost';
import type { UiRegistration } from '@/lib/pluginUi';
import { registerTerminalSessionView } from '@/lib/terminalSessionView';
import MobileTerminalPluginMenu from '@/mobile/MobileTerminalPluginMenu';
import { useSessionStore } from '@/stores/sessionStore';
import TerminalPluginMenu from './TerminalPluginMenu';
import TerminalPluginToolbar from './TerminalPluginToolbar';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const invoke = vi.hoisted(() => vi.fn());
const writeText = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ writeText }));
vi.mock('./TerminalInstanceManager', () => ({ terminalInstanceManager: { pasteFromClipboard: vi.fn() } }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(),
  invoke,
  Channel: class { onmessage?: (value: unknown) => void },
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

let root: Root;
let container: HTMLDivElement;
let release: () => void;
let text: string;
let data: UiRegistration[];
let settle: ((value: string) => void) | undefined;
let reject: ((reason: unknown) => void) | undefined;
const session = {
  id: 's1', connectionId: 'host', connectionEpoch: 1, createdAt: '2026-01-01',
  status: 'connected' as const, sshTarget: { username: 'root', host: 'office', port: 22 },
};
const review = {
  approvalId: 'approve-once', host: 'office', username: 'root', port: 22,
  disposition: 'ForceApproval', reason: '需要审批的测试命令',
};

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  text = '选中的一段文字';
  release = registerTerminalSessionView({
    selection: (id) => id === session.id ? text : '另一台机器',
    release: vi.fn(), prepareReconnect: vi.fn(), onReconnected: vi.fn(), showDisconnectBanner: vi.fn(),
    setStdinEnabled: vi.fn(), isAlternateScreen: () => false, focus: vi.fn(),
  });
  useSessionStore.setState({
    sessions: { s1: { ...session }, s2: { ...session, id: 's2' } }, activeSessionId: session.id,
  });
  settle = undefined;
  reject = undefined;
  invoke.mockImplementation(async (name, args) => {
    if (name === 'plugin_ui_list') return data;
    if (name === 'plugin_ui_check_host') return;
    if (name === 'plugin_terminal_prepare') {
      if (args.request.command === 'blocked') throw { kind: 'Other', message: '命令已被规则拒绝' };
      const pending = new Promise<string>((resolve, fail) => { settle = resolve; reject = fail; });
      queueMicrotask(() => args.review.onmessage({ ...review, fields: args.request.fields }));
      return pending;
    }
    if (name === 'plugin_terminal_execute') return settle?.(data[0]?.hostOperations?.includes('terminal.inspect')
      ? '{"exitCode":0,"values":{"load":0.75}}' : '命令执行成功');
    if (name === 'plugin_cancel') {
      reject?.({ kind: 'Cancelled', message: '已取消' });
      return true;
    }
    throw new Error('不应直接向终端发送按键或命令');
  });
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  release();
  resetBackHandlers();
  vi.unstubAllGlobals();
});

async function open(operation: HostOperation, mobile: boolean, input = 'printf hello') {
  data = [{
    pluginId: 'demo.shell', pluginName: '终端助手', revision: 'r1',
    hostOperations: [operation],
    contribution: {
      slot: 'terminal.toolbar', id: 'plugin', label: '测试',
      inline: { kind: 'stack', children: [
        { kind: 'host', operation, input, label: '测试' },
        { kind: 'output' },
      ] },
    },
  }];
  if (mobile) await import('@/mobile/ui/MobileSheet');
  await act(async () => root.render(
    <PluginUiProvider mobile={mobile}><TerminalPluginToolbar /></PluginUiProvider>,
  ));
  const action = container.querySelector<HTMLButtonElement>('button[title="' + labels[operation] + '"]')!;
  expect(action.disabled).toBe(false);
  await act(async () => action.click());
}

function dialog() {
  return document.querySelector<HTMLElement>('[data-plugin-host-prompt] [role="dialog"]')!;
}

function button(label: string) {
  const item = [...dialog().querySelectorAll('button')].find((b) => b.textContent === label);
  if (!item) throw new Error('未找到按钮 ' + label);
  return item;
}

function editCommand(value: string) {
  const editor = dialog().querySelector('textarea')!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(editor, value);
    editor.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

const calls = (name: string) => invoke.mock.calls.filter(([method]) => method === name);

describe.each([false, true])('插件终端宿主操作 · mobile=%s', (mobile) => {
  it('菜单关闭后页面仍能发起确认，连接改变时页面和待批请求同时收回', async () => {
    data = [{
      pluginId: 'demo.shell', pluginName: '终端助手', revision: 'r1',
      hostOperations: ['terminal.execute'],
      contribution: {
        slot: 'terminal.menu', id: 'menu', label: '从菜单检查',
        view: { kind: 'host', operation: 'terminal.execute', label: '检查', input: 'date' },
      },
    }];
    const surface = { current: container };
    if (mobile) await import('@/mobile/MobilePluginShell');
    else await import('@/components/plugins/DesktopPluginShell');
    await act(async () => root.render(
      <PluginUiProvider mobile={mobile}>
        {mobile ? <MobileTerminalPluginMenu connected /> : <TerminalPluginMenu surface={surface} session={session} />}
      </PluginUiProvider>,
    ));
    await act(async () => {
      if (mobile) container.querySelector<HTMLButtonElement>('[aria-label="更多终端操作"]')!.click();
      else container.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
    });
    const item = [...document.querySelectorAll('button')].find((b) => b.textContent?.includes('从菜单检查'));
    await act(async () => item!.click());
    const action = document.querySelector<HTMLButtonElement>('button[title="' + labels['terminal.execute'] + '"]')!;
    expect(action.disabled).toBe(false);
    await act(async () => action.click());
    expect(dialog().textContent).toContain('date');
    expect(calls('plugin_terminal_prepare')[0][1].request).toMatchObject({ sessionId: 's1', entry: 'menu' });
    await act(async () => useSessionStore.setState({ activeSessionId: 's2' }));
    expect(dialog()).toBeNull();
    expect(action.isConnected).toBe(false);
    expect(calls('plugin_cancel')).toHaveLength(1);
    expect(calls('plugin_terminal_execute')).toHaveLength(0);
  });

  it('确认选区只展示真实文字，选区变更不交给插件', async () => {
    await open('terminal.selection', mobile, '伪造的授权说明');
    expect(dialog().textContent).toContain(text);
    expect(dialog().textContent).not.toContain('伪造的授权说明');
    text = '换选后的文本';
    await act(async () => button('允许一次').click());
    expect(container.textContent).toContain('选区已改变');
    expect(container.textContent).not.toContain(text);
  });

  it('允许一次只交付所选文字，不读取其他连接', async () => {
    await open('terminal.selection', mobile);
    await act(async () => button('允许一次').click());
    expect(container.textContent).toContain(text);
    expect(container.textContent).not.toContain('另一台机器');
  });

  it('只在宿主编辑并复制，不向交互终端发送控制符或粘贴修改后的内容', async () => {
    await open('terminal.insert', mobile, 'echo hello\n');
    expect(dialog().querySelector('textarea')!.value).toBe('echo hello\n');
    editCommand('echo edited');
    await act(async () => button('复制命令').click());
    expect(writeText).toHaveBeenCalledWith('echo edited');
    expect(container.textContent).toContain('已复制命令');
    expect(container.textContent).not.toContain('echo edited');
    expect(calls('ssh_send_input')).toHaveLength(0);
    expect(calls('plugin_terminal_prepare')).toHaveLength(0);
  });

  it.each(['terminal.execute', 'terminal.insert'] as const)('%s 拒绝隐藏命令内容的控制字符', async (op) => {
    await open(op, mobile, 'echo \u202eabc');
    expect(container.textContent).toContain('控制字符');
    expect(dialog()).toBeNull();
    expect(writeText).not.toHaveBeenCalled();
    expect(calls('plugin_terminal_prepare')).toHaveLength(0);
  });

  it('编辑期间粘贴的转义序列也不写入剪贴板', async () => {
    await open('terminal.insert', mobile);
    editCommand('echo a\u001b[2Kb');
    await act(async () => button('复制命令').click());
    expect(container.textContent).toContain('控制字符');
    expect(writeText).not.toHaveBeenCalled();
  });

  it('用户看到真实目标和原因后才允许执行，只提交一次性确认号', async () => {
    await open('terminal.execute', mobile);
    const prepare = calls('plugin_terminal_prepare');
    expect(prepare).toHaveLength(1);
    expect(prepare[0][1].request).toMatchObject({
      id: 'demo.shell', entry: 'plugin', sessionId: 's1', revision: 'r1', command: 'printf hello',
    });
    expect(dialog().textContent).toContain('printf hello');
    expect(dialog().textContent).toContain('root@office:22');
    expect(dialog().textContent).toContain('需要审批的测试命令');
    expect(calls('plugin_terminal_execute')).toHaveLength(0);
    await act(async () => button('确认执行').click());
    expect(calls('plugin_terminal_execute')).toEqual([['plugin_terminal_execute', { approvalId: 'approve-once' }]]);
    expect(container.textContent).toContain('命令执行成功');
  });

  it('直接拒绝只显示原因，无确认入口', async () => {
    await open('terminal.execute', mobile, 'blocked');
    expect(container.textContent).toContain('命令已被规则拒绝');
    expect(dialog()).toBeNull();
    expect(calls('plugin_terminal_execute')).toHaveLength(0);
  });

  it.each([true, false])('先逐次批准命令，完成后单独核对数值，分享=%s', async (share) => {
    await open('terminal.inspect', mobile, JSON.stringify({ command: 'read-metrics', fields: ['load'] }));
    expect(calls('plugin_terminal_prepare')[0][1].request).toMatchObject({ command: 'read-metrics', fields: ['load'] });
    expect(dialog().textContent).toContain('指标 load');
    await act(async () => button('确认执行').click());
    expect(dialog().textContent).toContain('0.75');
    expect(container.textContent).not.toContain('0.75');
    await act(async () => button(share ? '分享指标' : '取消').click());
    if (share) expect(container.textContent).toContain('0.75');
    else {
      expect(container.textContent).not.toContain('0.75');
      expect(container.textContent).toContain('未分享指标');
    }
  });

  it('空指标或隐藏字符不能降级成普通命令', async () => {
    await open('terminal.inspect', mobile, '{"command":"noop","fields":[]}');
    expect(calls('plugin_terminal_prepare')).toHaveLength(0);
    expect(dialog()).toBeNull();
  });

  it('确认后等待授权复核时切换机器，不提交已过期的确认号', async () => {
    await open('terminal.execute', mobile);
    let resolve!: () => void;
    const checking = new Promise<void>((done) => { resolve = done; });
    invoke.mockImplementationOnce(() => checking);
    await act(async () => button('确认执行').click());
    expect(invoke.mock.calls[invoke.mock.calls.length - 1]?.[0]).toBe('plugin_ui_check_host');
    await act(async () => useSessionStore.setState({ activeSessionId: 's2' }));
    await act(async () => resolve());
    expect(calls('plugin_cancel')).toHaveLength(1);
    expect(calls('plugin_terminal_execute')).toHaveLength(0);
  });

  it.each(['切换标签', '原地重连', '停用插件', '取消'])('%s 收回未提交的命令', async (change) => {
    await open('terminal.execute', mobile);
    const approve = button('确认执行');
    const requestId = calls('plugin_terminal_prepare')[0][1].request.requestId;
    await act(async () => {
      if (change === '切换标签') useSessionStore.setState({ activeSessionId: 's2' });
      if (change === '原地重连') useSessionStore.setState({ sessions: { s1: { ...session, connectionEpoch: 2 } } });
      if (change === '停用插件') { data = []; publishPluginList([]); }
      if (change === '取消') button('取消').click();
    });
    await act(async () => approve.click());
    expect(calls('plugin_cancel')).toEqual([['plugin_cancel', { requestId }]]);
    expect(calls('plugin_terminal_execute')).toHaveLength(0);
  });
});
