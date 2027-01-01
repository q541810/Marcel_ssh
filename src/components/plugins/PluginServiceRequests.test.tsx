// @vitest-environment jsdom
import { act, useContext } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { terminalServiceActions } from '@/components/terminal/useTerminalPluginHost';
import type { HostRequest } from '@/lib/pluginHost';
import type { ServiceRequest } from '@/lib/pluginServices';
import { resetEventChannelsForTest, subscriberCount } from '@/lib/tauriEvent';
import { PluginUiProvider } from './PluginUiProvider';
import { HostPrompts } from './pluginUiRuntime';
import type { PluginServiceTarget } from './pluginServiceTargets';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const { invoke, targets, listen } = vi.hoisted(() => ({ invoke: vi.fn(), targets: vi.fn(), listen: vi.fn() }));
vi.mock('./pluginServiceTargets', () => ({ usePluginServiceTargets: targets }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
  Channel: class { onmessage?: (data: unknown) => void },
}));

const changed = 'plugin-service-changed';
const first: ServiceRequest = {
  ticket: 'a', pluginName: '备忘录', pluginId: 'notes', revision: 'v1', operation: 'memory.search',
  input: '核对部署记录', source: '手动操作', conversationId: 'conv-a',
};
const second: ServiceRequest = { ...first, ticket: 'b', operation: 'model.ask', input: '写一段摘要' };
const file = { id: 'private-file-id', name: 'picture.png', kind: 'image', mime: 'image/png', size: 123 };

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

function target(id: string, signal: AbortSignal): PluginServiceTarget {
  return {
    id, label: '机器 ' + id, sessionId: 'session-' + id, connectionId: 'machine-' + id, conversationId: 'conv-' + id,
    host: {
      signal, key: 'key-' + id, scopeId: 'conv-' + id, target: '会话 ' + id,
      prepare: async (operation) => ({
        target: '准备好的服务 ' + id, perform,
        ...(operation === 'model.ask' && { modelSelection: 'private-' + id }),
      }),
      actions: { 'memory.search': vi.fn(), 'model.ask': vi.fn() },
    },
  };
}

let root: Root;
let mounted: boolean;
let data: ServiceRequest[];
let selected: PluginServiceTarget;
let listener: () => void;
let owner: AbortController;
const perform = vi.fn(async (_request: HostRequest) => '结果文本');
const budget = vi.fn(async (limit: number | null) => limit !== null);
const terminal = vi.fn();
const deliver = vi.fn();
const web = vi.fn(async () => ({ text: '返回内容', files: [file] }));
const calls = (cmd: string) => invoke.mock.calls.filter(([name]) => name === cmd).map(([, args]) => args);
const replies = () => calls('plugin_service_reply');
const dialog = () => document.querySelector<HTMLElement>('[data-plugin-host-prompt] [role="dialog"]');
const card = () => document.querySelector<HTMLElement>('[aria-label="插件服务请求"]');

async function editLimit(value: string) {
  const input = dialog()?.querySelector('input');
  if (!input) throw new Error('缺少调用次数输入框');
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function click(text: string) {
  const button = [...document.querySelectorAll('button')].find((btn) => btn.textContent?.trim() === text);
  if (!button) throw new Error('找不到 ' + text);
  await act(async () => { button.click(); });
}

async function mount(mobile: boolean) {
  await act(async () => {
    root.render(<PluginUiProvider mobile={mobile}>{null}</PluginUiProvider>);
    if (mobile) await import('@/mobile/ui/MobileSheet');
    await import('./PluginServiceRequests');
  });
}

async function refresh() {
  await act(async () => { listener(); });
}

beforeEach(() => {
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  const holder = document.createElement('div');
  document.body.appendChild(holder);
  root = createRoot(holder);
  mounted = true;
  data = [first];
  owner = new AbortController();
  selected = target('a', owner.signal);
  perform.mockReset().mockResolvedValue('结果文本');
  budget.mockReset().mockImplementation(async (limit) => limit !== null);
  terminal.mockReset();
  deliver.mockReset();
  web.mockReset().mockResolvedValue({ text: '返回内容', files: [file] });
  targets.mockReset().mockReturnValue([selected]);
  listen.mockReset().mockImplementation(async (event, receive) => {
    if (event === changed) listener = () => receive({ payload: null });
    return vi.fn();
  });
  invoke.mockReset().mockImplementation(async (cmd, args) => {
    switch (cmd) {
      case 'plugin_ui_list': return [];
      case 'plugin_service_requests': return [...data];
      case 'plugin_service_permit': return 'permit-' + args.ticket;
      case 'plugin_service_model_budget': return budget(args.limit);
      case 'plugin_ui_check_host': return;
      case 'plugin_service_reply':
        await deliver(args);
        data = data.filter((item) => item.ticket !== args.ticket);
        return;
      case 'plugin_service_web_target': return { name: '服务甲', selection: 'private-selection' };
      case 'plugin_service_web_run': return web();
      case 'plugin_artifact_info': return { file, previewPath: null };
      case 'plugin_terminal_prepare':
      case 'plugin_terminal_execute': return terminal(cmd, args);
      case 'plugin_cancel': return true;
      default: throw new Error('未预期的 IPC ' + cmd);
    }
  });
});

afterEach(() => {
  if (mounted) act(() => root.unmount());
  document.body.replaceChildren();
  resetBackHandlers();
  resetEventChannelsForTest();
  vi.unstubAllGlobals();
});

describe.each([false, true])('插件主动请求宿主操作（手机 %s）', (mobile) => {
  it('启动只接收待处理提示，确认展示实际目标和输入，回执与插件票据分离', async () => {
    data.push(second);
    await mount(mobile);
    expect(subscriberCount(changed)).toBe(1);
    expect(card()?.textContent).toContain('共 2 项');
    expect(card()?.textContent).toContain('备忘录');
    expect(card()?.textContent).toContain('手动操作');
    expect(targets).toHaveBeenCalledWith(first.operation, first.conversationId);
    expect(dialog()).toBeNull();
    expect(calls('plugin_service_permit')).toEqual([]);
    await click('核对操作');
    const summary = dialog()?.textContent;
    expect(summary).toContain('notes');
    expect(summary).toContain('会话 a · 准备好的服务 a');
    expect(summary).toContain(first.input);
    expect(summary).not.toContain('permit-');
    expect(summary).not.toContain('本次会话允许');
    expect(dialog()?.querySelector('input')).toBeNull();
    expect(perform).not.toHaveBeenCalled();
    await click('允许一次');
    expect(perform).toHaveBeenCalledOnce();
    expect(calls('plugin_service_permit')).toEqual([{ ticket: 'a', scope: 'conv-a' }]);
    expect(calls('plugin_ui_check_host')).toEqual(Array(2).fill({
      id: 'notes', revision: 'v1', entry: '@invoke:a', operation: first.operation,
      permit: 'permit-a', scope: 'conv-a',
    }));
    expect(perform.mock.calls[0][0]).toMatchObject({ input: first.input, permit: 'permit-a' });
    expect(replies()).toEqual([{ ticket: 'a', result: '结果文本' }]);
    expect(card()?.textContent).toContain('当前模型');
    await click('拒绝');
    expect(replies()).toEqual([{ ticket: 'a', result: '结果文本' }, { ticket: 'b', result: null }]);
    expect(calls('plugin_ui_release')).toEqual([]);
  });

  it('目标不明时保留选择权，不把上一次目标或内容交给其他请求', async () => {
    data = [{ ...second, conversationId: undefined }];
    const alt = target('b', new AbortController().signal);
    targets.mockReturnValue([selected, alt]);
    await mount(mobile);
    await click('选择目标');
    expect(calls('plugin_service_permit')).toEqual([]);
    expect(dialog()?.textContent).toContain('已授权的对话和模型会直接调用');
    expect(dialog()?.textContent).toContain(second.input);
    await click('机器 b');
    expect(calls('plugin_service_permit')).toEqual([{ ticket: 'b', scope: 'conv-b' }]);
    expect(dialog()?.textContent).toContain('准备好的服务 b');
    expect(dialog()?.textContent).toContain('可能产生费用');
    await click('取消');
    expect(replies()).toEqual([{ ticket: 'b', result: null }]);
    expect(perform).not.toHaveBeenCalled();
  });

  it('只给选定的对话和模型批次数，后续即便额度有效也必须主动处理', async () => {
    data = [second, { ...second, ticket: 'c', input: '第二次内容' }];
    await mount(mobile);
    expect(budget).not.toHaveBeenCalled();
    expect(card()?.textContent).toContain('可能计费');
    await click('处理申请');
    expect(dialog()?.querySelector('input')?.value).toBe('1');
    expect(dialog()?.textContent).toContain('长任务只在本段有效');
    expect(dialog()?.textContent).not.toContain('private-a');
    for (const invalid of ['', '0', '33', '1.2', '1e1']) {
      await editLimit(invalid);
      expect(dialog()?.querySelector('input')?.getAttribute('aria-invalid')).toBe('true');
      await click('允许一次');
      expect(perform).not.toHaveBeenCalled();
    }
    await editLimit('3');
    await click('允许最多 3 次');
    expect(calls('plugin_service_model_budget')).toEqual([
      { ticket: 'b', selection: 'private-a', limit: null },
      { ticket: 'b', selection: 'private-a', limit: 3 },
    ]);
    expect(perform).toHaveBeenCalledOnce();
    expect(card()?.textContent).toContain('第二次内容');
    budget.mockResolvedValueOnce(true);
    await click('处理申请');
    expect(perform).toHaveBeenCalledTimes(2);
    expect(calls('plugin_service_model_budget')[2]).toEqual({ ticket: 'c', selection: 'private-a', limit: null });
    expect(replies()).toEqual([{ ticket: 'b', result: '结果文本' }, { ticket: 'c', result: '结果文本' }]);
  });

  it('模型默认只批一次，若审批过期则连本次也不发起', async () => {
    data = [second];
    budget.mockResolvedValue(false);
    await mount(mobile);
    await click('处理申请');
    await click('允许一次');
    expect(budget.mock.calls).toEqual([[null], [1]]);
    expect(perform).not.toHaveBeenCalled();
    expect(replies()).toEqual([{ ticket: 'b', result: null }]);
  });

  it('已修改次数但未确认，系统返回或按 Esc 只取消当前申请，保留队尾', async () => {
    data = [second, first];
    await mount(mobile);
    await click('处理申请');
    await editLimit('32');
    expect(dialog()?.textContent).toContain('允许最多 32 次');
    await act(async () => {
      if (mobile) expect(window.__marcelHandleBack?.()).toBe(true);
      else document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });
    expect(budget.mock.calls).toEqual([[null]]);
    expect(perform).not.toHaveBeenCalled();
    expect(replies()).toEqual([{ ticket: second.ticket, result: null }]);
    expect(card()?.textContent).toContain('记忆库');
  });

  it('主动申请终端检查时沿用命令风险审批，执行后仍需单独同意分享', async () => {
    const input = JSON.stringify({ command: 'echo 7', fields: ['count'] });
    data = [{ ...first, operation: 'terminal.inspect', input }];
    targets.mockImplementation(function useTerminalTargets() {
      const prompts = useContext(HostPrompts)!;
      return [{ ...selected, host: {
        ...selected.host, prepare: undefined, scopeId: selected.sessionId,
        actions: terminalServiceActions(prompts, selected.sessionId, false),
      } }];
    });
    const pending = deferred<string>();
    terminal.mockImplementation((cmd, args) => {
      if (cmd === 'plugin_terminal_execute') {
        pending.resolve('{"count":7}');
        return;
      }
      args.review.onmessage({
        approvalId: 'approval-1', host: 'mock.invalid', port: 22, username: 'tester',
        fields: ['count'], disposition: 'ForceApproval', reason: '风险复核',
      });
      return pending.promise;
    });
    await mount(mobile);
    await click('核对操作');
    expect(calls('plugin_terminal_prepare')[0].request).toMatchObject({
      command: 'echo 7', fields: ['count'], permit: 'permit-a', sessionId: 'session-a', entry: '@invoke:a',
    });
    expect(dialog()?.textContent).toContain('风险复核');
    expect(dialog()?.textContent).toContain('echo 7');
    expect(calls('plugin_terminal_execute')).toEqual([]);
    await click('确认执行');
    expect(calls('plugin_terminal_execute')).toEqual([{ approvalId: 'approval-1' }]);
    expect(replies()).toEqual([]);
    expect(dialog()?.textContent).toContain('{"count":7}');
    await click('分享指标');
    expect(replies()).toEqual([{ ticket: first.ticket, result: '{"count":7}' }]);
  });

  it('停用或撤权后撤回在途审批，不能把原选择带到新请求', async () => {
    await mount(mobile);
    await click('核对操作');
    expect(dialog()).toBeTruthy();
    data = [second];
    await refresh();
    expect(dialog()).toBeNull();
    expect(perform).not.toHaveBeenCalled();
    expect(replies()).toEqual([]);
    expect(card()?.textContent).toContain('当前模型');
    await click('处理申请');
    expect(dialog()?.textContent).toContain(second.input);
    await act(async () => owner.abort());
    expect(dialog()).toBeNull();
    expect(perform).not.toHaveBeenCalled();
    expect(replies()).toEqual([{ ticket: 'b', result: null }]);
  });

  it('生图先核对提供者，图片仅留在宿主，插件只能收到文本', async () => {
    data = [{ ...first, operation: 'image.generate' }];
    const metadata = JSON.stringify({ images: [{ mime: file.mime, size: file.size }] });
    web.mockResolvedValueOnce({ text: metadata, files: [file] });
    await mount(mobile);
    await click('核对操作');
    expect(dialog()?.textContent).toContain('服务甲');
    expect(dialog()?.textContent).toContain(first.input);
    expect(dialog()?.textContent).toContain('可能产生费用');
    expect(web).not.toHaveBeenCalled();
    await click('允许一次');
    expect(web).toHaveBeenCalledOnce();
    expect(calls('plugin_service_web_run')[0].request).toMatchObject({
      operation: 'image.generate', conversationId: 'conv-a', connectionId: 'machine-a',
      expected: { name: '服务甲', selection: 'private-selection' }, input: first.input, permit: 'permit-a',
    });
    expect(replies()).toEqual([{ ticket: 'a', result: metadata }]);
    expect(document.body.textContent).toContain('查看插件附件');
    expect(document.body.textContent).not.toContain('private-file-id');
    expect(calls('plugin_artifact_info')).toEqual([]);
    await import('@/components/agent/PluginArtifacts');
    await click('查看插件附件（1）');
    expect(calls('plugin_artifact_info')).toEqual([{ id: file.id }]);
    expect(document.body.textContent).toContain(file.name);
    expect(document.body.textContent).not.toContain('private-file-id');
  });
});

it('核对期间改了模型或选项，提交时复核仍会拦截，不能将宿主错误交给插件', async () => {
  let valid = true;
  selected.host.guard = () => () => { if (!valid) throw new Error('模型已改变'); };
  await mount(false);
  await click('核对操作');
  valid = false;
  await click('允许一次');
  expect(perform).not.toHaveBeenCalled();
  expect(replies()).toEqual([{ ticket: 'a', result: null }]);
});

it('等待中的旧快照不能覆盖取消事件，卸载时拒绝全部未决请求并退订', async () => {
  await mount(false);
  const pending = deferred<ServiceRequest[]>();
  invoke.mockReturnValueOnce(pending.promise);
  await refresh();
  data = [second];
  await refresh();
  await act(async () => { pending.resolve([first]); });
  expect(card()?.textContent).toContain('当前模型');
  data.push({ ...first, ticket: 'c' });
  await refresh();
  await click('处理申请');
  act(() => root.unmount());
  mounted = false;
  expect(subscriberCount(changed)).toBe(0);
  expect(replies()).toEqual([{ ticket: 'b', result: null }, { ticket: 'c', result: null }]);
  expect(perform).not.toHaveBeenCalled();
});

it('确认后远端改名成功触发目录刷新，旧文件失效仍复核许可并交付回执', async () => {
  data = [{ ...first, operation: 'files.rename', input: '改名后.txt' }];
  perform.mockImplementationOnce(async ({ onRenamed }) => {
    onRenamed?.();
    owner.abort();
    targets.mockReturnValue([]);
    return '已重命名';
  });
  await mount(false);
  await click('核对操作');
  await click('允许一次');
  expect(calls('plugin_ui_check_host')).toHaveLength(2);
  expect(replies()).toEqual([{ ticket: first.ticket, result: '已重命名' }]);
});

it('回执失联只重新清理票据，恢复前台时不重复执行已提交的操作', async () => {
  deliver.mockRejectedValueOnce(new Error('交付失败'));
  await mount(false);
  await click('核对操作');
  await click('允许一次');
  expect(replies()).toEqual([{ ticket: first.ticket, result: '结果文本' }, { ticket: first.ticket, result: null }]);
  expect(card()).toBeNull();
  data = [second];
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
  expect(card()?.textContent).toContain('当前模型');
  expect(perform).toHaveBeenCalledOnce();
  expect(calls('plugin_service_permit')).toHaveLength(1);
});

it('同时丢失成功回执和清理回执，后续只补发取消，不能递归刷新或复活旧操作', async () => {
  deliver.mockRejectedValue(new Error('本机通信暂不可用'));
  await mount(false);
  await click('核对操作');
  await click('允许一次');
  const cancelled = { ticket: first.ticket, result: null };
  // 提交失败、首次清理失败、快照仍有旧票时的清理也失败，此后必须等事件。
  expect(replies()).toEqual([{ ticket: first.ticket, result: '结果文本' }, cancelled, cancelled]);
  expect(calls('plugin_service_requests')).toHaveLength(2);
  expect(card()).toBeNull();
  await refresh();
  expect(replies().slice(3)).toEqual([cancelled]);
  expect(calls('plugin_service_requests')).toHaveLength(3);
  const pending = deferred<void>();
  deliver.mockReturnValueOnce(pending.promise);
  data.push(second);
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
  await refresh();
  expect(replies().slice(4)).toEqual([cancelled]);
  expect(card()?.textContent).toContain('当前模型');
  await act(async () => { pending.resolve(); });
  await refresh();
  expect(data).toEqual([second]);
  expect(replies()).toHaveLength(5);
  expect(perform).toHaveBeenCalledOnce();
  expect(calls('plugin_service_permit')).toHaveLength(1);
});

it('交付结果时收到其他请求的事件，不抢先取消仍在途的结果', async () => {
  const pending = deferred<void>();
  deliver.mockReturnValueOnce(pending.promise);
  await mount(false);
  await click('核对操作');
  await click('允许一次');
  data.push(second);
  await refresh();
  expect(card()?.textContent).toContain('当前模型');
  await act(async () => { pending.resolve(); });
  expect(replies()).toEqual([{ ticket: first.ticket, result: '结果文本' }]);
  expect(perform).toHaveBeenCalledOnce();
});

it('初次订阅失败仍读取快照，重新订阅后接收新事件，卸载时停止重试', async () => {
  vi.useFakeTimers();
  const logged = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    let attempts = 0;
    const original = listen.getMockImplementation()!;
    listen.mockImplementation(async (event, receive) => {
      if (event === changed && ++attempts === 1) throw new Error('暂时不可用');
      return original(event, receive);
    });
    await mount(true);
    expect(logged).toHaveBeenCalledWith(expect.stringContaining(changed), expect.any(Error));
    expect(subscriberCount(changed)).toBe(0);
    expect(card()?.textContent).toContain('备忘录');
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(attempts).toBe(2);
    expect(subscriberCount(changed)).toBe(1);
    data = [second];
    await refresh();
    expect(card()?.textContent).toContain('当前模型');
    act(() => root.unmount());
    mounted = false;
    await vi.advanceTimersByTimeAsync(10000);
    expect(subscriberCount(changed)).toBe(0);
    expect(attempts).toBe(2);
    expect(replies()).toEqual([{ ticket: second.ticket, result: null }]);
  } finally {
    logged.mockRestore();
    vi.useRealTimers();
  }
});

it('模型预检缺少实际选择时不使用旧额度，不退回未预检的操作', async () => {
  data = [second];
  selected.host.prepare = undefined;
  await mount(false);
  await click('处理申请');
  expect(budget).not.toHaveBeenCalled();
  expect(selected.host.actions['model.ask']).not.toHaveBeenCalled();
  expect(replies()).toEqual([{ ticket: second.ticket, result: null }]);
});

it('已有额度查询返回前切换目标会撤销旧票据', async () => {
  const pending = deferred<boolean>();
  budget.mockReturnValueOnce(pending.promise);
  data = [second];
  await mount(true);
  await click('处理申请');
  await act(async () => { owner.abort(); pending.resolve(true); });
  expect(perform).not.toHaveBeenCalled();
  expect(replies()).toEqual([{ ticket: second.ticket, result: null }]);
  expect(dialog()).toBeNull();
});

it('执行中的服务撤回时中断当前请求，完成过晚不交付结果也不重跑', async () => {
  data = [{ ...first, operation: 'web.search' }];
  const pending = deferred<Awaited<ReturnType<typeof web>>>();
  web.mockReturnValueOnce(pending.promise);
  await mount(false);
  await click('核对操作');
  await click('允许一次');
  expect(web).toHaveBeenCalledOnce();
  data = [];
  await refresh();
  expect(calls('plugin_cancel')).toEqual([{ requestId: calls('plugin_service_web_run')[0].request.requestId }]);
  await act(async () => pending.resolve({ text: '迟到', files: [file] }));
  expect(replies()).toEqual([]);
  expect(card()).toBeNull();
  expect(document.body.textContent).not.toContain('查看插件附件');
});
