// @vitest-environment jsdom
import { act, StrictMode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { emptyRegistry, pluginChannelUrl } from '@/lib/llmRegistry';
import { accountPlugin } from '@/lib/modelPlugin.test-fixture';
import { llmListModels } from '@/lib/tauri';
import type { ChannelConfig } from '@/lib/types';
import { useChannelEditor } from './useChannelEditor';
import { useChannelModelList } from './useChannelModelList';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

const plugin = accountPlugin();
const channel: ChannelConfig = {
  id: 'test', name: '共享服务', enabled: true,
  apiProtocol: 'plugin', baseUrl: pluginChannelUrl(plugin.manifest.id),
};
const registry = { ...emptyRegistry(), channels: [channel] };
const ipc = vi.mocked(invoke);
let root: Root;
let host: HTMLDivElement;

function Consumer({ editor }: { editor: ReturnType<typeof useChannelEditor> }) {
  const { models } = useChannelModelList({ ...editor, fetchOpen: true });
  return <span>{models.map(({ id }) => id).join(',')}</span>;
}

function Harness({ readers }: { readers: number }) {
  const editor = useChannelEditor({
    open: true, channel, hasKey: false, registry, onSave: () => {}, onClose: () => {},
  });
  return (
    <StrictMode>
      {editor.canFetch && Array.from({ length: readers }, (_, i) => <Consumer key={i} editor={editor} />)}
    </StrictMode>
  );
}

const render = (readers: number) => act(async () => root.render(<Harness readers={readers} />));

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  host = document.createElement('div');
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

function deferred() {
  let resolve!: (value: { id: string }[]) => void;
  const promise = new Promise<{ id: string }[]>((done) => { resolve = done; });
  return { resolve, promise };
}

describe('服务插件模型目录的生命周期', () => {
  it('严格模式共享一次请求，最后一个使用者离开才取消，旧请求完成不会移除重开的任务', async () => {
    const first = deferred();
    const second = deferred();
    ipc.mockResolvedValueOnce([plugin]).mockReturnValueOnce(first.promise)
      .mockResolvedValueOnce(false).mockResolvedValueOnce(true).mockReturnValueOnce(second.promise);
    await render(2);
    expect(ipc.mock.calls).toEqual([
      ['plugin_list'],
      ['llm_list_models', {
        channelId: channel.id, baseUrl: channel.baseUrl, apiKey: null,
        pluginRequest: { revision: plugin.revision, requestId: expect.any(String) },
      }],
    ]);
    const request = (ipc.mock.calls[1][1] as { pluginRequest: { requestId: string } }).pluginRequest;
    await render(1);
    expect(ipc).toHaveBeenCalledTimes(2);
    await render(0);
    expect(ipc).toHaveBeenLastCalledWith('plugin_cancel', { requestId: request.requestId });
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(ipc.mock.calls.slice(2)).toEqual([
      ['plugin_cancel', { requestId: request.requestId }],
      ['plugin_cancel', { requestId: request.requestId }],
    ]);
    await render(1);
    expect(ipc.mock.calls[4][1]).toMatchObject({ pluginRequest: { requestId: expect.any(String) } });
    expect(ipc.mock.calls[4][1]).not.toMatchObject({ pluginRequest: request });
    await act(async () => first.resolve([{ id: 'stale' }]));
    await render(2);
    expect(ipc).toHaveBeenCalledTimes(5);
    expect(host.textContent).toBe('');
    await act(async () => second.resolve([{ id: 'usable' }]));
    expect(host.textContent).toBe('usableusable');
    await render(0);
    expect(ipc).toHaveBeenCalledTimes(5);
  });

  it('取消遇到尚未登记的请求时，原请求只要完成就停止重试', async () => {
    const task = deferred();
    ipc.mockResolvedValueOnce([plugin]).mockReturnValueOnce(task.promise).mockResolvedValueOnce(false);
    await render(1);
    await render(0);
    await act(async () => task.resolve([]));
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(ipc.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_list', 'llm_list_models', 'plugin_cancel']);
  });

  it('普通接口沿用原参数，服务插件不会带出普通渠道的密钥', async () => {
    ipc.mockResolvedValue([]);
    await llmListModels('test', 'https://models.example.com/v1', 'ordinary-key');
    const pluginRequest = { requestId: 'request', revision: plugin.revision };
    await llmListModels('test', channel.baseUrl, 'ordinary-key', pluginRequest);
    const provider = pluginChannelUrl(plugin.manifest.id, 'team');
    await llmListModels('test', provider, 'ordinary-key');
    await llmListModels('test', provider + '/invalid', 'ordinary-key');
    expect(ipc.mock.calls).toEqual([
      ['llm_list_models', { channelId: 'test', baseUrl: 'https://models.example.com/v1', apiKey: 'ordinary-key' }],
      ['llm_list_models', { channelId: 'test', baseUrl: channel.baseUrl, apiKey: null, pluginRequest }],
      ['llm_list_models', { channelId: 'test', baseUrl: provider, apiKey: null }],
      ['llm_list_models', { channelId: 'test', baseUrl: provider + '/invalid', apiKey: null }],
    ]);
  });
});
