// @vitest-environment jsdom
import { act, StrictMode, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useSftpPluginHost } from '@/components/sftp/useSftpPluginHost';
import { OPEN_AGENT_PANEL_EVENT } from '@/lib/agentPanelNav';
import { createChannel, createModel } from '@/lib/llmRegistry';
import { MOBILE_SWITCH_TAB_EVENT } from '@/lib/mobileTabs';
import { supportsHostOperationAt } from '@/lib/pluginHost';
import type { HostRequest } from '@/lib/pluginHost';
import type { ServiceOperation } from '@/lib/pluginServices';
import { resetEventChannelsForTest } from '@/lib/tauriEvent';
import type { Session, SftpFileEntry } from '@/lib/types';
import { useAgentQueueStore } from '@/stores/agentQueueStore';
import { useConversationStore } from '@/stores/conversationStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useTaskStore } from '@/stores/taskStore';
import { HostPrompts } from './pluginUiRuntime';
import { PluginUiProvider } from './PluginUiProvider';
import { usePluginServiceTargets } from './pluginServiceTargets';

const ipc = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke: ipc,
  Channel: class { onmessage?: (data: unknown) => void },
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

const time = '2026-01-01T01:00:00Z';
const prompts = { ask: vi.fn(), notify: vi.fn() };
const sshTarget = { username: 'tester', host: 'mock.invalid', port: 22 };
const first: Session = {
  id: 'one', configId: 'saved', connectionId: 'mock', createdAt: time, connectionEpoch: 1,
  status: 'connected', sshTarget,
};
const second: Session = { ...first, id: 'two' };
const chat = { id: 'A', title: '一号对话', connectionId: 'saved', createdAt: time, updatedAt: time };
const other = { ...chat, id: 'B', title: '二号对话' };
const doc: SftpFileEntry = {
  name: 'item.txt', is_file: true, is_dir: false, is_symlink: false, size: 11, mode: 0o644,
};
const folder: SftpFileEntry = { ...doc, name: '子目录', is_file: false, is_dir: true };
type FileOptions = Parameters<typeof useSftpPluginHost>[0];
const options: FileOptions = {
  sessionId: 'two', currentPath: '/home', loadedPath: '/home', entries: [doc, folder],
  editorOpen: false, previewFile: null, updatePreview: vi.fn(), openFile: vi.fn(), uploadFile: vi.fn(),
  startDownload: vi.fn(), serviceSelection: { checked: new Set(['item.txt']) },
};
function Files(props: FileOptions) {
  useSftpPluginHost(props);
  return null;
}

let root: Root;
let holder: HTMLDivElement;
let targets: ReturnType<typeof usePluginServiceTargets>;
function Targets({ op, scope }: { op: ServiceOperation; scope?: string }) {
  targets = usePluginServiceTargets(op, scope);
  return null;
}
function show(op: ServiceOperation, scope?: string, files?: Partial<FileOptions>) {
  act(() => root.render(
    <StrictMode>
      <HostPrompts.Provider value={prompts}>
        {files && <Files {...options} {...files} />}
        <Targets op={op} scope={scope} />
      </HostPrompts.Provider>
    </StrictMode>,
  ));
}
function request(input = ''): HostRequest {
  return {
    input, permit: 'approved', signal: new AbortController().signal, verify: vi.fn(async () => {}),
    entry: { pluginId: 'example', revision: 'test', pluginName: '查询',
      contribution: { id: 'request', slot: 'agent.input.left', label: '操作' } },
  };
}

async function click(label: string) {
  const found = [...document.querySelectorAll('button')].find((item) => item.textContent?.includes(label));
  expect(found, label).toBeDefined();
  await act(async () => { found!.click(); });
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  ipc.mockReset().mockImplementation(async (cmd) => { throw new Error('禁止外部请求 ' + cmd); });
  prompts.ask.mockReset();
  holder = document.createElement('div');
  document.body.append(holder);
  root = createRoot(holder);
  useSessionStore.setState({
    activeSessionId: 'one', sessions: {
      one: first, two: second, down: { ...first, id: 'down', status: 'disconnected' },
      'debug-session:fake': { ...second, id: 'debug-session:fake' },
    },
  });
  useConversationStore.setState({
    activeConversationId: 'A', activeConversationBySession: { one: 'A', two: 'B' },
    conversations: { A: chat, B: other },
  });
});
afterEach(() => {
  act(() => root.unmount());
  holder.remove();
  resetEventChannelsForTest();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  useSessionStore.setState(useSessionStore.getInitialState(), true);
  useConversationStore.setState(useConversationStore.getInitialState(), true);
  useSettingsStore.setState(useSettingsStore.getInitialState(), true);
  useTaskStore.setState(useTaskStore.getInitialState(), true);
  useAgentQueueStore.setState(useAgentQueueStore.getInitialState(), true);
});

function bindLocalLinux() {
  const configId = 'linux:env';
  useSessionStore.setState({ sessions: {
    one: first, two: { ...second, configId, linuxId: 'env', sshTarget: undefined },
  } });
  useConversationStore.setState({ conversations: { A: chat, B: { ...other, connectionId: configId } } });
}

const calls = (name: string) => ipc.mock.calls.filter(([command]) => command === name).map(([, data]) => data);
const connection = { kind: 'connection', id: 'saved' };
const conversation = (id: string) => ({ kind: 'conversation', id });
const destination = { ...chat, id: 'C', title: '另一个真实对话' };
const openInput = JSON.stringify({ conversation: conversation('C') });
const account = { pluginId: 'example', revision: 'r1', pluginName: '助手', ticket: 't1', source: '手动操作' };
const reply = (result: unknown) => ({ ticket: account.ticket, result: result === null ? null : JSON.stringify(result) });
function waiting<T>() {
  let release!: (v: T) => void;
  const promise = new Promise<T>((resolve) => { release = resolve; });
  return { promise, release };
}

// 保留双端真实请求队列、宿主确认层、目标订阅和切换管理器；只替代外部事件和 IPC。
async function service(
  mobile: boolean, operation: ServiceOperation, input = '', conversationId: string | null = 'B',
  hooks: Record<string, () => unknown> = {},
) {
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const pending = [{ ...account, operation, input, conversationId }];
  ipc.mockImplementation(async (command) => {
    if (hooks[command]) return hooks[command]();
    switch (command) {
      case 'plugin_ui_list': return [];
      case 'plugin_service_requests': return [...pending];
      case 'plugin_service_permit': return 'private-permit';
      case 'plugin_ui_check_host': return;
      case 'plugin_service_reply': pending.pop(); return;
      case 'agent_get_conversation': return destination;
      case 'agent_load_active_messages': return { messages: [], hasEarlier: false, activeTruncated: false };
      case 'agent_load_plans_by_conversation': return [];
      case 'agent_create_conversation': return destination.id;
      case 'agent_list_conversations_by_connection': return [chat, other, destination];
      case 'plugin_task_context': return '{"ack":true}';
      default: throw new Error('未预期的操作 ' + command);
    }
  });
  await act(async () => {
    root.render(<PluginUiProvider mobile={mobile}>{null}</PluginUiProvider>);
    await import('./PluginServiceRequests');
    if (mobile) {
      await import('@/mobile/ui/MobileSheet');
      if (operation === 'objects.open') await import('@/mobile/mobileSessions');
    }
  });
}

it('业务操作不能由普通插件界面按钮声明', () => {
  for (const op of ['objects.current', 'objects.list', 'objects.open', 'objects.create', 'task.context']) {
    expect(supportsHostOperationAt('agent.input.left', op as Parameters<typeof supportsHostOperationAt>[1])).toBe(false);
  }
});

it('只有任务上下文排除本机 Linux，其他业务操作仍能选择该会话', () => {
  bindLocalLinux();
  show('task.context');
  expect(targets.map((target) => target.sessionId)).toEqual(['one']);
  for (const op of ['objects.current', 'objects.list', 'objects.create', 'objects.open'] as const) {
    show(op);
    expect(targets.map((target) => target.sessionId)).toEqual(['one', 'two']);
  }
});

describe.each([false, true])('双端业务入口（手机 %s）', (mobile) => {
  it('从重名候选明确选择目标，隐私模式下只分享所选主任务的引用', async () => {
    useConversationStore.setState({ conversations: { A: chat, B: { ...other, title: chat.title } } });
    useSettingsStore.setState(({ settings }) => ({ settings: { ...settings, privacyMode: true } }));
    const task = {
      id: 'main', sessionId: 'two', conversationId: 'B', mode: 'agent' as const, status: 'executing' as const,
      prompt: '私密任务', createdAt: time,
    };
    useTaskStore.setState({ tasks: {
      child: { ...task, id: 'child', parentTaskId: 'main' },
      unrelated: { ...task, id: 'unrelated', sessionId: 'one' },
      done: { ...task, id: 'done', status: 'completed' }, main: task,
    } });
    await service(mobile, 'objects.current', '', null);
    await click('选择目标');
    expect(document.body.textContent).not.toMatch(/mock.invalid|私密任务|private-permit/);
    expect(calls('plugin_service_permit')).toEqual([]);
    await click('会话 2');
    expect(document.body.textContent).toContain('会话 2');
    expect(calls('plugin_service_reply')).toEqual([]);
    await click('允许一次');
    expect(calls('plugin_service_permit')).toEqual([{ ticket: 't1', scope: 'B' }]);
    expect(calls('plugin_ui_check_host')).toHaveLength(2);
    expect(calls('plugin_service_reply')).toEqual([
      reply({ connection, conversation: conversation('B'), task: { kind: 'task', id: 'main' } }),
    ]);
  });

  it('没有在忙主任务时返回 null，来源对话只可选择原会话', async () => {
    await service(mobile, 'objects.current');
    await click('核对操作');
    expect(document.body.textContent).toContain('二号对话');
    await click('允许一次');
    expect(calls('plugin_service_reply')).toEqual([reply({ connection, conversation: conversation('B'), task: null })]);
  });

  it('未绑对话也能分页；批准后读最新的可用主对话，不返回消息和多余字段', async () => {
    useConversationStore.setState({ activeConversationBySession: { one: 'A' } });
    const available = [
      chat, { ...chat, id: 'hidden', archivedAt: time }, { ...chat, id: 'child', parentConversationId: 'A' },
      { ...chat, id: 'elsewhere', connectionId: 'elsewhere' }, other,
      { ...destination, preview: '消息正文', modelId: '模型标识' }, { ...destination, id: 'D' },
    ];
    await service(mobile, 'objects.list', '{"offset":1,"limit":1}', null, {
      agent_list_conversations_by_connection: () => available,
    });
    await click('选择目标');
    const labels = [...document.querySelectorAll('[data-plugin-host-prompt] button')];
    const empty = labels.find((item) => item.textContent?.includes('mock.invalid') && !item.textContent.includes('一号对话'));
    expect(empty).toBeDefined();
    await act(async () => { (empty as HTMLButtonElement).click(); });
    expect(document.body.textContent).toContain('最多分享 1 条');
    expect(calls('agent_list_conversations_by_connection')).toEqual([]);
    await click('允许一次');
    expect(calls('plugin_service_permit')).toEqual([{ ticket: 't1', scope: 'two' }]);
    expect(calls('agent_list_conversations_by_connection')).toEqual([{ connectionId: 'saved', withPreview: false }]);
    expect(calls('plugin_service_reply')).toEqual([
      reply({ connection, items: [{ conversation: conversation('C'), title: destination.title }], nextOffset: 2 }),
    ]);
    expect(useConversationStore.getState().activeConversationId).toBe('A');
  });

  it('先展示目标对话的真实信息，确认后切换到所选会话并对原许可复核', async () => {
    const opened = vi.fn();
    const event = mobile ? MOBILE_SWITCH_TAB_EVENT : OPEN_AGENT_PANEL_EVENT;
    window.addEventListener(event, opened);
    const final = waiting<void>();
    let checks = 0;
    try {
      await service(mobile, 'objects.open', openInput, 'B', {
        plugin_ui_check_host: () => ++checks === 3 ? final.promise : undefined,
      });
      await click('核对操作');
      expect(document.body.textContent).toContain(destination.title);
      expect(document.body.textContent).toContain(destination.createdAt);
      expect(document.body.textContent).not.toContain('private-permit');
      expect(calls('agent_load_active_messages')).toEqual([]);
      expect(useSessionStore.getState().activeSessionId).toBe('one');
      await click('允许一次');
      expect(calls('agent_load_active_messages')).toHaveLength(1);
      expect(calls('agent_get_conversation')).toEqual([{ conversationId: 'C' }, { conversationId: 'C' }]);
      expect(useSessionStore.getState().activeSessionId).toBe('two');
      expect(useConversationStore.getState().activeConversationBySession).toEqual({ one: 'A', two: 'C' });
      expect(useConversationStore.getState().activeConversationId).toBe('C');
      expect(opened).toHaveBeenCalledOnce();
      expect(opened.mock.calls[0][0].detail).toEqual(mobile ? { tab: 'agent' } : { leaveSettings: true });
      expect(calls('plugin_service_reply')).toEqual([]);
      await act(async () => { final.release(); });
      expect(calls('plugin_ui_check_host')).toEqual(Array(3).fill({
        id: 'example', revision: 'r1', entry: '@invoke:t1', operation: 'objects.open', permit: 'private-permit', scope: 'B',
      }));
      expect(calls('plugin_service_reply')).toEqual([reply({ connection, conversation: conversation('C') })]);
    } finally {
      window.removeEventListener(event, opened);
    }
  });

  it('主机尚未绑定时也能创建；注册新对话但不更改当前会话和绑定', async () => {
    useSessionStore.setState({ sessions: { one: first } });
    useConversationStore.setState({ activeConversationId: null, activeConversationBySession: {} });
    await service(mobile, 'objects.create', '', null);
    await click('核对操作');
    expect(calls('agent_create_conversation')).toEqual([]);
    await click('允许一次');
    expect(calls('agent_create_conversation')).toEqual([expect.objectContaining({ sessionId: 'one' })]);
    expect(useConversationStore.getState().conversations.C).toEqual(destination);
    expect(useConversationStore.getState().activeConversationBySession).toEqual({});
    expect(useConversationStore.getState().activeConversationId).toBeNull();
    expect(calls('plugin_service_reply')).toEqual([reply({ connection, conversation: conversation('C') })]);
  });

  it('来源是本机 Linux 时提示需要远程终端，不改用其他会话审批任务上下文', async () => {
    bindLocalLinux();
    await service(mobile, 'task.context', '{"directory":"/work"}');
    expect(document.body.textContent).toContain('已连接的远程终端');
    expect(document.body.textContent).not.toMatch(/核对操作|选择目标/);
    expect(calls('plugin_service_permit')).toEqual([]);
    expect(calls('plugin_task_context')).toEqual([]);
  });

  it('审批展示解码后的完整目录和上下文，提交保留输入字节与来源票据', async () => {
    const context = `第一行\n${'较长文本'.repeat(450)}\n完整末尾`;
    const input = ' { "context": ' + JSON.stringify(context) + ', "directory": "\\u002fwork\\u002f项目" } ';
    await service(mobile, 'task.context', input);
    await click('核对操作');
    const text = document.querySelector('[data-plugin-host-prompt] pre')?.textContent;
    expect(text).toContain('/work/项目');
    expect(text).toContain(context);
    expect(document.body.textContent).toContain('后续启动的任务');
    expect(document.body.textContent).toContain('替换或清除后，使用旧设置的任务会在下次复核时停止');
    expect(calls('plugin_task_context')).toEqual([]);
    await click('允许一次');
    expect(calls('plugin_task_context')).toEqual([{ request: {
      permit: 'private-permit', id: 'example', revision: 'r1', entry: '@invoke:t1',
      sessionId: 'two', connectionId: 'saved', conversationId: 'B', input,
    } }]);
    expect(calls('plugin_service_reply')).toEqual([reply({ ack: true })]);
  });

  it('清除也必须逐次批准；取消不提交，不把宿主信息交给插件', async () => {
    await service(mobile, 'task.context', '{"clear":true}');
    await click('核对操作');
    expect(document.body.textContent).toContain('清除此会话');
    expect(document.body.textContent).toContain('替换或清除后，使用旧设置的任务会在下次复核时停止');
    await click('取消');
    expect(calls('plugin_task_context')).toEqual([]);
    expect(calls('plugin_service_reply')).toEqual([reply(null)]);
  });
});

describe('业务请求过期与输入边界', () => {
  it.each([
    ['objects.current', '{}'], ['objects.create', '指定标题'], ['objects.list', '{"limit":101}'],
    ['objects.list', '{"offset":-1}'], ['objects.list', '{"limit":0}'], ['objects.list', '{"offset":0.5}'],
    ['objects.open', '{"conversation":{"kind":"task","id":"C"}}'],
    ['objects.open', '{"conversation":{"kind":"conversation","id":"C","title":"伪造"}}'],
    ['task.context', '{"directory":"./project"}'], ['task.context', '{"clear":true,"context":"不允许"}'],
    ['task.context', '[]'], ['task.context', '{}'], ['task.context', '{"context":false}'],
    ['task.context', JSON.stringify({ directory: '/work/\t' })],
  ] as const)('无效参数 %s %s 不进入确认和执行', async (operation, input) => {
    await service(false, operation, input);
    await click('核对操作');
    expect(calls('plugin_service_reply')).toEqual([reply(null)]);
    expect(ipc.mock.calls.some(([cmd]) => cmd.startsWith('agent_') || cmd === 'plugin_task_context')).toBe(false);
  });

  it.each(['objects.current', 'objects.list', 'objects.open', 'objects.create', 'task.context'] as const)(
    '来源失效时 %s 不能回退到同一主机的另一标签', async (operation) => {
      show(operation, 'B');
      const original = targets[0];
      expect(original.sessionId).toBe('two');
      act(() => useConversationStore.setState({ activeConversationBySession: { one: 'A', two: 'C' } }));
      expect(original.host.signal?.aborted).toBe(true);
      expect(targets).toEqual([]);
    },
  );

  it.each([
    { connectionId: 'other-connection' }, { archivedAt: time }, { parentConversationId: 'A' }, { id: 'wrong' },
  ])('拒绝非目标连接的可用主对话 %j', async (changes) => {
    await service(false, 'objects.open', openInput, 'B', { agent_get_conversation: () => ({ ...destination, ...changes }) });
    await click('核对操作');
    expect(document.body.textContent).not.toContain(destination.title);
    expect(calls('plugin_service_reply')).toEqual([reply(null)]);
    expect(calls('agent_load_active_messages')).toEqual([]);
  });

  it.each(['取消', '另一标签占用', '已改名', '已归档', '已撤权', '被覆盖', '重连'])(
    '加载历史期间%s，不得切换或返回引用', async (change) => {
      const loaded = waiting<unknown>();
      let reads = 0;
      let checks = 0;
      await service(false, 'objects.open', openInput, 'B', {
        agent_get_conversation: () => {
          if (++reads === 1) return destination;
          if (change === '已改名') return { ...destination, title: '另一个标题' };
          if (change === '已归档') return { ...destination, archivedAt: time };
          return destination;
        },
        agent_load_active_messages: () => loaded.promise,
        plugin_ui_check_host: () => { if (++checks === 2 && change === '已撤权') throw new Error('已撤权'); },
      });
      await click('核对操作');
      await click('允许一次');
      if (change === '取消') await click('停止等待');
      if (change === '另一标签占用') act(() => useConversationStore.setState({ activeConversationBySession: { one: 'C', two: 'B' } }));
      if (change === '重连') act(() => useSessionStore.setState({ sessions: { one: first, two: { ...second, connectionEpoch: 2 } } }));
      if (change === '被覆盖') act(() => useConversationStore.setState({ activeConversationBySession: { one: 'A', two: 'D' } }));
      await act(async () => { loaded.release({ messages: [] }); });
      expect(useConversationStore.getState().activeConversationId).toBe('A');
      expect(useConversationStore.getState().activeConversationBySession.two).toBe(change === '被覆盖' ? 'D' : 'B');
      expect(calls('plugin_service_reply')).toEqual([reply(null)]);
    },
  );

  it('切换完成后再次换绑，最终复核仍阻止旧回执交付', async () => {
    const final = waiting<void>();
    let checks = 0;
    await service(false, 'objects.open', openInput, 'B', {
      plugin_ui_check_host: () => ++checks === 3 ? final.promise : undefined,
    });
    await click('核对操作');
    await click('允许一次');
    expect(useConversationStore.getState().activeConversationBySession.two).toBe('C');
    await act(async () => {
      useConversationStore.setState({ activeConversationBySession: { one: 'A', two: 'D' } });
      final.release();
    });
    expect(calls('plugin_service_reply')).toEqual([reply(null)]);
  });

  it('默认读取首页，末页不再提供偏移量，列表不改变原有绑定', async () => {
    await service(false, 'objects.list');
    await click('核对操作');
    expect(document.body.textContent).toContain('最多分享 20 条');
    await click('允许一次');
    expect(calls('plugin_service_reply')).toEqual([reply({
      connection, items: [other, destination].map(({ id, title }) => ({ conversation: conversation(id), title })), nextOffset: null,
    })]);
    expect(useConversationStore.getState().activeConversationBySession).toEqual({ one: 'A', two: 'B' });
  });

  it('已有批准不抵消旧目标失效，迟到的上下文回执不交付', async () => {
    const final = waiting<string>();
    await service(false, 'task.context', '{"clear":true}', 'B', { plugin_task_context: () => final.promise });
    await click('核对操作');
    await click('允许一次');
    expect(calls('plugin_task_context')).toHaveLength(1);
    await act(async () => {
      useConversationStore.setState({ activeConversationBySession: { one: 'A' } });
      final.release('{"ack":true}');
    });
    expect(calls('plugin_service_reply')).toEqual([reply(null)]);
  });
});

describe('主动服务的宿主目标', () => {
  it.each([false, true])('从真实服务入口选择另一个对话，记忆查询只发往复核过的目标，手机 %s', async (mobile) => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
    const pending = [{
      ticket: 'test-ticket', pluginId: 'notes', pluginName: '助手', revision: 'rev',
      source: '手动操作', operation: 'memory.search', input: '选定的关键词',
    }];
    const choice = { selection: 'selection', name: '当前记忆', pluginId: 'index', revision: 'index-rev' };
    ipc.mockImplementation(async (command) => {
      switch (command) {
        case 'plugin_ui_list': return [];
        case 'plugin_service_requests': return [...pending];
        case 'plugin_service_permit': return 'private-permit';
        case 'plugin_ui_check_host': return;
        case 'plugin_agent_host_target': return choice;
        case 'plugin_agent_host_operation': return '返回指定内容';
        case 'plugin_service_reply': pending.pop(); return;
        default: throw new Error('未预期的操作 ' + command);
      }
    });
    await act(async () => {
      root.render(<PluginUiProvider mobile={mobile}>{null}</PluginUiProvider>);
      await import('./PluginServiceRequests');
      if (mobile) await import('@/mobile/ui/MobileSheet');
    });
    await click('选择目标');
    await click('二号对话');
    expect(document.body.textContent).toContain('选定的关键词');
    expect(document.body.textContent).toContain('当前记忆');
    const calls = (cmd: string) => ipc.mock.calls.filter(([name]) => name === cmd).map(([, args]) => args);
    expect(calls('plugin_agent_host_operation')).toEqual([]);
    await click('允许一次');
    expect(calls('plugin_service_permit')).toEqual([{ ticket: 'test-ticket', scope: 'B' }]);
    expect(calls('plugin_agent_host_operation')).toEqual([{
      request: expect.objectContaining({
        entry: '@invoke:test-ticket', operation: 'memory.search', conversationId: 'B',
        input: '选定的关键词', permit: 'private-permit', memory: choice,
      }),
    }]);
    expect(calls('plugin_service_reply')).toEqual([{ ticket: 'test-ticket', result: '返回指定内容' }]);
  });

  it('预览文件改名成功后等候最终授权复核，旧路径失效不会把成功误报为取消', async () => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    const pending = [{
      ticket: 'test-rename', pluginId: 'photos', pluginName: '图库', revision: 'rev',
      source: '手动操作', operation: 'files.rename', input: 'new.png', conversationId: 'B',
    }];
    const replies: unknown[] = [];
    let renamed = false;
    let release!: () => void;
    const review = new Promise<void>((done) => { release = done; });
    ipc.mockImplementation(async (command, data) => {
      switch (command) {
        case 'plugin_ui_list': return [];
        case 'plugin_service_requests': return [...pending];
        case 'plugin_service_permit': return 'private-permit';
        case 'plugin_ui_check_host': return renamed ? review : undefined;
        case 'plugin_files_prepare': return { ...sshTarget, stamp: 'stamp', protected: false };
        case 'plugin_files_operation':
          expect(data.request).toMatchObject({ sessionId: 'two', path: '/home/old.png', input: 'new.png' });
          renamed = true;
          return '已改名';
        case 'plugin_service_reply': pending.pop(); replies.push(data); return;
        default: throw new Error('未预期的操作 ' + command);
      }
    });
    function Preview() {
      const [file, setFile] = useState({ path: '/home/old.png', name: 'old.png', size: 1 });
      useSftpPluginHost({ ...options, previewFile: file, updatePreview: setFile });
      return <output>{file.path}</output>;
    }
    await act(async () => {
      root.render(<PluginUiProvider mobile={false}><Preview /></PluginUiProvider>);
      await import('./PluginServiceRequests');
    });
    await click('核对操作');
    expect(document.body.textContent).toContain('new.png');
    expect(renamed).toBe(false);
    await click('允许一次');
    expect(holder.querySelector('output')?.textContent).toBe('/home/new.png');
    expect(replies).toEqual([]);
    await act(async () => { release(); });
    expect(replies).toEqual([{ ticket: 'test-rename', result: '已改名' }]);
  });

  it.each(['model.ask', 'memory.add', 'web.search', 'web.fetch', 'image.generate'] as const)(
    '%s 以指定对话为准，绑定变化后同步作废，不向另一标签或子对话回退', (operation) => {
      show(operation, 'B');
      expect(targets).toHaveLength(1);
      const original = targets[0];
      expect(original).toMatchObject({ sessionId: 'two', conversationId: 'B', connectionId: 'saved' });
      expect(original.host.scopeId).toBe('B');
      expect(original.host.actions['draft.read']).toBeUndefined();
      expect(original.host.actions['chat.read']).toBeUndefined();
      act(() => useConversationStore.setState({ messages: { A: [] } }));
      expect(targets[0].id).toBe(original.id);
      act(() => useConversationStore.setState({
        conversations: { A: chat, B: { ...other, parentConversationId: 'A' } },
      }));
      expect(original.host.signal?.aborted).toBe(true);
      expect(targets).toEqual([]);
      act(() => useConversationStore.setState({ conversations: { A: chat, B: other } }));
      expect(targets[0].id).not.toBe(original.id);
      act(() => useConversationStore.setState({ activeConversationBySession: { one: 'A' } }));
      expect(targets).toEqual([]);
      expect(ipc).not.toHaveBeenCalled();
    });

  it('主对话目标可以明确选另一个标签，原队列已暂停时仅追加文本', () => {
    useAgentQueueStore.setState({ paused: { B: { kind: 'stopped' } } });
    show('chat.send');
    expect(targets.map(({ label }) => label)).toEqual([expect.stringContaining('一号'), expect.stringContaining('二号')]);
    const target = targets[1];
    target.host.guard!('chat.send')();
    expect(target.host.actions['chat.send']!(request('已批准消息'))).toContain('已排队');
    expect(useAgentQueueStore.getState().items.B[0]).toMatchObject({
      sessionId: 'two', connectionId: 'saved', conversationId: 'B',
      draft: { text: '已批准消息', images: [], textAttachments: [], skills: [] },
    });
    expect(useAgentQueueStore.getState().items.A).toBeUndefined();
    expect(ipc).not.toHaveBeenCalled();
  });

  it('同名会话在候选中可区分，打开隐私模式后撤回原目标且不泄露连接标识', () => {
    show('terminal.execute');
    const original = targets[0];
    expect(targets[0].label).not.toBe(targets[1].label);
    expect(original.label).toContain('mock.invalid');
    act(() => useSettingsStore.setState(({ settings }) => ({ settings: { ...settings, privacyMode: true } })));
    expect(original.host.signal?.aborted).toBe(true);
    expect(targets[0].label).not.toBe(targets[1].label);
    for (const { label } of targets) expect(label).not.toMatch(/mock\.invalid|\bone\b|\btwo\b/);
  });

  it('停止操作在确认前捕获原任务，不能停止同对话后来的任务', () => {
    const task = {
      id: 'old', sessionId: 'two', conversationId: 'B', mode: 'agent' as const, status: 'executing' as const,
      prompt: '任务原文', createdAt: time,
    };
    useTaskStore.setState({ tasks: { old: task } });
    show('task.cancel', 'B');
    const guard = targets[0].host.guard!('task.cancel');
    expect(targets[0].label).not.toContain('任务原文');
    act(() => useTaskStore.setState({ tasks: { newer: { ...task, id: 'newer' } } }));
    expect(guard).toThrow('原任务已结束');
    expect(ipc).not.toHaveBeenCalled();
  });

  it('从已有连接或指定对话新建时只交付状态，均保留当前对话', async () => {
    show('chat.create');
    expect(targets).toHaveLength(2);
    const target = targets[1].host;
    expect(target.scopeId).toBe('two');
    await expect(target.actions['chat.create']!(request('请直接发送'))).rejects.toThrow('额外参数');
    expect(ipc).not.toHaveBeenCalled();
    ipc.mockResolvedValueOnce('private-id').mockRejectedValueOnce(new Error('刷新失败'));
    await expect(target.actions['chat.create']!(request())).resolves.toBe('已创建空白对话，请刷新对话列表查看');
    expect(ipc).toHaveBeenCalledWith('agent_create_conversation', expect.objectContaining({ sessionId: 'two' }));
    expect(useConversationStore.getState().activeConversationBySession.two).toBe('B');
    show('chat.create', 'A');
    expect(targets).toHaveLength(1);
    expect(targets[0].host.scopeId).toBe('A');
    ipc.mockResolvedValueOnce('private-id').mockResolvedValueOnce([chat, other, { ...chat, id: 'private-id' }]);
    await act(async () => {
      expect(await targets[0].host.actions['chat.create']!(request())).toBe('已创建空白对话');
    });
    expect(ipc).toHaveBeenCalledWith('agent_create_conversation', expect.objectContaining({ sessionId: 'one' }));
    expect(useConversationStore.getState().activeConversationId).toBe('A');
    expect(useConversationStore.getState().activeConversationBySession.one).toBe('A');
    expect(targets[0].host.signal?.aborted).toBe(false);
  });

  it.each(['停止等待', '撤销授权', '切换对话', '复核时取消', '更新凭据', '授权有效'])('插件新建：选模后仅在原操作仍有效时建库（%s）', async (change) => {
    vi.stubGlobal('__TAURI_INTERNALS__', {});
    const channel = createChannel('测试渠道', 'https://first.invalid');
    const { settings } = useSettingsStore.getState();
    const llmRegistry = { ...settings.llmRegistry, models: [createModel(channel.id, '甲')], channels: [channel] };
    useSettingsStore.setState({ settings: { ...settings, llmRegistry } });
    show('chat.create', 'A');
    let finish!: (value: unknown) => void;
    const decision = new Promise((resolve) => { finish = resolve; });
    ipc.mockImplementation(async (cmd) => {
      if (cmd === 'plugin_module_call') return decision;
      if (cmd === 'plugin_cancel') return true;
      if (cmd === 'agent_create_conversation') return 'new';
      if (cmd === 'agent_list_conversations_by_connection') return [chat, other, { ...chat, id: 'new' }];
      throw new Error('未预期的调用 ' + cmd);
    });
    const controller = new AbortController();
    const verify = vi.fn(async () => {});
    const pending = targets[0].host.actions['chat.create']!({ ...request(), signal: controller.signal, verify });
    await vi.waitFor(() => expect(ipc).toHaveBeenCalledWith('plugin_module_call', expect.anything()));
    if (change === '停止等待') controller.abort();
    if (change === '撤销授权') verify.mockRejectedValueOnce(new Error('授权已失效'));
    if (change === '切换对话') act(() => useConversationStore.setState({ activeConversationBySession: { one: 'B' } }));
    if (change === '复核时取消') verify.mockImplementationOnce(async () => controller.abort());
    if (change === '更新凭据') verify.mockImplementationOnce(async () => {
      useSettingsStore.setState({ channelCredentialVersions: { [channel.id]: 1 } });
    });
    finish({ candidate: 0 });
    if (change === '授权有效') {
      await act(async () => { await expect(pending).resolves.toBe('已创建空白对话'); });
      expect(verify).toHaveBeenCalledTimes(2);
      expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual([
        'plugin_module_call', 'agent_create_conversation', 'agent_list_conversations_by_connection',
      ]);
      expect(useConversationStore.getState().activeConversationBySession.one).toBe('A');
      return;
    }
    if (change === '停止等待' || change === '复核时取消') {
      await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
      if (change === '停止等待') expect(ipc).toHaveBeenCalledWith('plugin_cancel', { requestId: ipc.mock.calls[0][1].requestId });
    } else {
      const reason = change === '撤销授权' ? '授权已失效' : change === '切换对话' ? '操作目标已更改' : '可选模型已变化';
      await expect(pending).rejects.toThrow(reason);
    }
    expect(ipc.mock.calls.map(([cmd]) => cmd)).not.toContain('agent_create_conversation');
  });

  it('创建返回前重连也不覆盖新绑定，旧请求不再加载列表', async () => {
    show('chat.create');
    const target = targets[1].host;
    ipc.mockImplementationOnce(async () => {
      act(() => {
        useSessionStore.setState({ sessions: { one: first, two: { ...second, connectionEpoch: 2 } } });
        useConversationStore.setState({ activeConversationBySession: { one: 'A', two: 'fresh' } });
      });
      return 'private-id';
    });
    await expect(target.actions['chat.create']!(request())).rejects.toThrow('操作目标已更改');
    expect(ipc).toHaveBeenCalledTimes(1);
    expect(useConversationStore.getState().activeConversationBySession.two).toBe('fresh');
  });

  it('计费候选展示模型和渠道，切换模型或同一渠道改址立即撤销原候选', () => {
    const channel = createChannel('测试渠道', 'https://first.invalid');
    const models = [createModel(channel.id, '甲模型'), createModel(channel.id, '乙模型')];
    const { settings } = useSettingsStore.getState();
    const llmRegistry = { ...settings.llmRegistry, models, channels: [channel] };
    useSettingsStore.setState({ settings: { ...settings, llmRegistry } });
    show('model.ask', 'B');
    const a = targets[0];
    expect(a.label).toContain('甲模型 · 测试渠道');
    expect(a.label).not.toContain('first.invalid');
    act(() => useConversationStore.setState({
      conversations: { A: chat, B: { ...other, modelId: models[1].id } },
    }));
    expect(a.host.signal?.aborted).toBe(true);
    const b = targets[0];
    expect(b.id).not.toBe(a.id);
    expect(b.label).toContain('乙模型 · 测试渠道');
    act(() => useSettingsStore.setState({ settings: {
      ...settings, llmRegistry: { ...llmRegistry, channels: [{ ...channel, baseUrl: 'https://other.invalid' }] },
    } }));
    expect(b.host.signal?.aborted).toBe(true);
    expect(targets[0].id).not.toBe(b.id);
    expect(targets[0].label).toBe(b.label);
    expect(ipc).not.toHaveBeenCalled();
  });

  it('复用记忆库确认步骤，切换连接代次后旧上下文失效', async () => {
    show('memory.search');
    const old = targets[1];
    const guard = old.host.guard!('memory.search');
    ipc.mockResolvedValueOnce({ selection: 'selected', pluginId: 'index', revision: 'r', name: '索引' });
    const args = request('关键词');
    const review = await old.host.prepare!('memory.search', args.signal, args.entry, args.permit, args.input);
    expect(review?.target).toContain('索引');
    expect(ipc).toHaveBeenCalledWith('plugin_agent_host_target', {
      request: expect.objectContaining({ conversationId: 'B', permit: 'approved', input: '' }),
    });
    act(() => useSessionStore.setState({ sessions: { one: first, two: { ...second, connectionEpoch: 2 } } }));
    expect(guard).toThrow('已更改');
    expect(old.host.signal?.aborted).toBe(true);
    expect(targets[1].id).not.toBe(old.id);
    expect(ipc).toHaveBeenCalledTimes(1);
  });

  it('指定会话执行终端请求仍使用原命令预检、用户授权、二次确认指标', async () => {
    let finish: (value: string) => void;
    const metrics = '{"values":{"load":3}}';
    ipc.mockImplementation(async (cmd, args) => {
      if (cmd === 'plugin_terminal_prepare') {
        const result = new Promise<string>((resolve) => { finish = resolve; });
        queueMicrotask(() => args.review.onmessage({
          ...sshTarget, approvalId: 'approval', fields: ['load'], disposition: 'ForceApproval', reason: '核对',
        }));
        return result;
      }
      if (cmd === 'plugin_terminal_execute') return finish(metrics);
      throw new Error('未授权的命令');
    });
    prompts.ask.mockResolvedValue('once');
    show('terminal.inspect', 'B');
    expect(targets).toHaveLength(1);
    const { host } = targets[0];
    expect(host.scopeId).toBe('two');
    expect(host.actions['terminal.selection']).toBeUndefined();
    const args = request('{"command":"read-metrics","fields":["load"]}');
    expect(await host.actions['terminal.inspect']!(args)).toBe(metrics);
    expect(ipc.mock.calls[0][1].request).toMatchObject({ permit: 'approved', sessionId: 'two', fields: ['load'] });
    expect(ipc.mock.calls[1]).toEqual(['plugin_terminal_execute', { approvalId: 'approval' }]);
    expect(prompts.ask).toHaveBeenCalledTimes(2);
    expect(prompts.ask.mock.calls[1][0]).toMatchObject({ shareMetrics: true, input: metrics });
  });

  it('手机手选和桌面高亮都复用当前文件面板，禁止多选猜测、隐藏面板或旧目录', async () => {
    show('files.download', 'A', {});
    expect(targets).toEqual([]);
    show('files.download', 'B', {});
    const download = targets[0];
    expect(download.label).toContain('/home/item.txt');
    expect(download.host.scopeId).toBe('two');
    show('files.download', 'B', { serviceSelection: { checked: new Set(['item.txt', '子目录']) } });
    expect(targets).toEqual([]);
    expect(download.host.signal?.aborted).toBe(true);
    show('files.download', 'B', { serviceSelection: { focused: 'item.txt' } });
    expect(targets).toHaveLength(1);
    expect(targets[0].id).not.toBe(download.id);
    show('files.download', 'B', { loadedPath: '/old' });
    expect(targets).toEqual([]);
    show('files.list', 'B', { serviceSelection: { menu: [folder] } });
    expect(targets.some((item) => item.label.includes('当前目录'))).toBe(true);
    const sub = targets.find((item) => item.label.includes('子目录'))!;
    ipc.mockResolvedValueOnce({ ...sshTarget, protected: false, stamp: 'stamp' });
    const args = request();
    const prepared = await sub.host.prepare!('files.list', args.signal, args.entry, args.permit, '');
    expect(ipc.mock.calls[0][1].request).toMatchObject({ path: '/home/子目录', sessionId: 'two' });
    show('files.list', 'B', { visible: false });
    expect(sub.host.signal?.aborted).toBe(true);
    expect(targets).toEqual([]);
    await expect(prepared!.perform(args)).rejects.toThrow('变化');
    expect(ipc).toHaveBeenCalledTimes(1);
  });
});
