// @vitest-environment jsdom
import { act, StrictMode, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useSftpPluginHost } from '@/components/sftp/useSftpPluginHost';
import { createChannel, createModel } from '@/lib/llmRegistry';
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
