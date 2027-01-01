import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import type { HostRequest } from '@/lib/pluginHost';
import { pluginModelHostActions, preparePluginModelHost } from './pluginModelHost';

const state = vi.hoisted(() => ({
  conversation: {
    connectionId: 'machine-a', modelId: 'm2', parentConversationId: '', archivedAt: '',
  },
  registry: {
    models: ['m1', 'm2'].map((id) => ({ id, modelName: id, channelId: 'hidden' })), lastUsedModelId: 'm1',
    channels: [{ id: 'hidden', name: '测试', baseUrl: 'https://service.invalid',
      apiProtocol: 'chat-completions', enabled: true, apiKey: 'do-not-pass' }],
  },
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@/stores/conversationStore', () => ({
  useConversationStore: { getState: () => ({ conversations: { c1: state.conversation } }) },
}));
vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: { getState: () => ({ settings: { llmRegistry: state.registry } }) },
}));

function request(controller = new AbortController()): HostRequest {
  return {
    entry: {
      pluginId: 'example.note', revision: 'rev', pluginName: '我的助手',
      contribution: { id: 'note', slot: 'agent.input.left', label: '摘要' },
    },
    signal: controller.signal,
    input: '当前用户确认的内容',
    verify: vi.fn().mockResolvedValue(undefined),
  };
}

const actions = pluginModelHostActions('c1');
const prepare = preparePluginModelHost('c1');
const run = vi.mocked(invoke);
const choice = { selection: '本次确认凭据', pluginId: 'notes', name: '离线笔记', revision: 'v2' };
const model = { selection: '模型确认凭据', pluginId: null, name: null, revision: null };
async function prepareModel(source: HostRequest) {
  run.mockResolvedValueOnce(model);
  return (await prepare('model.ask', source.signal, source.entry))!;
}

beforeEach(() => {
  Object.assign(state.conversation, {
    connectionId: 'machine-a', modelId: 'm2', parentConversationId: '', archivedAt: '',
  });
  state.registry.channels[0].baseUrl = 'https://service.invalid';
  state.registry.channels[0].apiProtocol = 'chat-completions';
  run.mockReset().mockResolvedValue('成功');
});

describe('对话里的模型和记忆按钮', () => {
  it('取当前对话模型，不带前端设置、历史或附件', async () => {
    const source = request();
    await expect(actions['model.ask']!(source)).rejects.toThrow('重新确认');
    expect(invoke).not.toHaveBeenCalled();
    const ready = await prepareModel(source);
    expect(ready.modelSelection).toBe(model.selection);
    expect(invoke).toHaveBeenCalledWith('plugin_agent_host_target', { request: expect.objectContaining({
      modelId: 'm2', input: '', expectedModel: {
        channelName: '测试', channelId: 'hidden', baseUrl: 'https://service.invalid',
        modelName: 'm2', displayName: '', apiProtocol: 'chat-completions',
      },
    }) });
    await expect(ready.perform(source)).resolves.toBe('成功');
    expect(invoke).toHaveBeenCalledWith('plugin_agent_host_operation', { request: {
      id: 'example.note', revision: 'rev', entry: 'note', conversationId: 'c1',
      connectionId: 'machine-a', modelId: 'm2', modelSelection: model.selection, operation: 'model.ask',
      input: '当前用户确认的内容', requestId: expect.any(String),
    } });
  });

  it('渠道或协议原地更改时，旧确认不能使用新目标，确认框也不展示地址', async () => {
    const source = request();
    const ready = await prepareModel(source);
    expect(ready.target).not.toContain('service.invalid');
    state.registry.channels[0].baseUrl = 'https://other.invalid';
    await expect(ready.perform(source)).rejects.toThrow('重新确认');
    state.registry.channels[0].baseUrl = 'https://service.invalid';
    state.registry.channels[0].apiProtocol = 'responses';
    await expect(ready.perform(source)).rejects.toThrow('重新确认');
    expect(invoke).toHaveBeenCalledOnce();
  });

  it('列模型不带输入，读写记忆不带模型或额外参数', async () => {
    const source = request();
    await actions['model.list']!(source);
    const command = 'plugin_agent_host_operation';
    expect(invoke).toHaveBeenLastCalledWith(command, { request: expect.objectContaining({
      operation: 'model.list', input: '',
    }) });
    source.input = '{"scope":"user","connectionId":"other","title":"仅按普通文本处理"}';
    for (const operation of ['memory.add', 'memory.search'] as const) {
      run.mockResolvedValueOnce(choice);
      const ready = await prepare(operation, source.signal, source.entry);
      expect(ready?.modelSelection).toBeUndefined();
      expect(ready?.target).toBe('记忆插件 · 离线笔记（notes）');
      expect(invoke).toHaveBeenLastCalledWith('plugin_agent_host_target', { request: expect.objectContaining({
        operation, input: '', connectionId: 'machine-a',
      }) });
      await ready!.perform(source);
      expect(invoke).toHaveBeenLastCalledWith(command, { request: expect.objectContaining({
        operation, input: source.input, connectionId: 'machine-a', modelId: undefined, memory: choice,
      }) });
    }
  });

  it('显示确认后再转移对话，不让新机器接手旧的写入', async () => {
    const source = request();
    run.mockResolvedValueOnce(choice);
    const prepared = await prepare('memory.add', source.signal, source.entry);
    state.conversation.connectionId = 'machine-b';
    await expect(prepared!.perform(source)).rejects.toThrow('重新确认');
    expect(invoke).toHaveBeenCalledOnce();
  });

  it('无法跳过记忆确认，取消时不交出目标、不发起实际读写', async () => {
    const controller = new AbortController();
    const source = request(controller);
    await expect(actions['memory.search']!(source)).rejects.toThrow('确认');
    expect(invoke).not.toHaveBeenCalled();
    run.mockImplementationOnce(async () => {
      controller.abort();
      return choice;
    });
    await expect(prepare('memory.search', source.signal, source.entry)).rejects.toMatchObject({ kind: 'Cancelled' });
    expect(invoke).toHaveBeenCalledOnce();
  });

  it('等待期间切机或切模型，不会把迟到的响应送给新目标', async () => {
    const source = request();
    const ready = await prepareModel(source);
    run.mockImplementationOnce(async () => {
      state.conversation.modelId = 'm1';
      return '旧的模型响应';
    });
    await expect(ready.perform(source)).rejects.toThrow('重新确认');
    run.mockImplementationOnce(async () => {
      state.conversation.connectionId = 'machine-b';
      return '旧的记忆结果';
    });
    await expect(prepare('memory.add', source.signal, source.entry)).rejects.toThrow('重新确认');
    expect(invoke).toHaveBeenCalledTimes(3);
  });

  it('中止在途请求只取消该编号，忽略迟到回复，不进入下次操作', async () => {
    const controller = new AbortController();
    let finish!: (value: string) => void;
    const source = request(controller);
    const ready = await prepareModel(source);
    run.mockReturnValueOnce(new Promise<string>((resolve) => { finish = resolve; }));
    const answer = ready.perform(source);
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));
    const call = run.mock.calls[1][1] as { request: { requestId: string } };
    controller.abort();
    expect(invoke).toHaveBeenLastCalledWith('plugin_cancel', { requestId: call.request.requestId });
    finish('迟到的答复');
    await expect(answer).rejects.toMatchObject({ kind: 'Cancelled' });
    const next = request();
    await expect((await prepareModel(next)).perform(next)).resolves.toBe('成功');
  });

  it('子任务、已归档与缺失对话无权使用这些入口', async () => {
    state.conversation.parentConversationId = 'main';
    const source = request();
    await expect(prepare('memory.add', source.signal, source.entry)).rejects.toThrow('主对话');
    state.conversation.parentConversationId = '';
    state.conversation.archivedAt = 'then';
    await expect(actions['model.ask']!(request())).rejects.toThrow('主对话');
    await expect(pluginModelHostActions('missing')['model.list']!(request())).rejects.toThrow('主对话');
    expect(invoke).not.toHaveBeenCalled();
  });
});
