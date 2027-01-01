// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { resetEventChannelsForTest, subscriberCount } from './tauriEvent';
import {
  watchResourceGrants, watchResourceRequests, type ResourceGrant, type ResourceList, type ResourceRequest,
} from './pluginResources';

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));

const changed = 'plugin-resource-changed';
const first: ResourceRequest = {
  ticket: 'ticket-one', pluginName: '读者', pluginId: 'reader', revision: 'r1', origin: 'https://read.example', method: 'GET',
};
const second = { ...first, ticket: 'ticket-two', method: 'POST' };
const grant: ResourceGrant = { token: 'a', origin: first.origin, method: first.method };
const target = { id: 'reader', revision: 'r1' };
const replied = () => invoke.mock.calls.filter(([name]) => name === 'plugin_resource_reply').map(([, args]) => args);
const dispose: (() => void)[] = [];
let change: () => void;
let requests: ResourceRequest[];
let state: ResourceList<ResourceRequest>;
const onFailure = vi.fn();

function deferred<T>() {
  let resolve!: (data: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

async function flush() {
  await vi.advanceTimersByTimeAsync(0);
}

function watch() {
  const handle = watchResourceRequests((next) => { state = next; }, onFailure);
  dispose.push(handle.dispose);
  return handle;
}

beforeEach(() => {
  vi.useFakeTimers();
  requests = [first];
  onFailure.mockClear();
  listen.mockReset().mockImplementation(async (_event, receive) => {
    change = () => receive({ payload: { ticket: 'forged', decision: 'session' } });
    return vi.fn();
  });
  invoke.mockReset().mockImplementation(async (name, args) => {
    switch (name) {
      case 'plugin_resource_requests': return requests.map((item) => ({ ...item }));
      case 'plugin_resource_reply': requests = requests.filter(({ ticket }) => ticket !== args.ticket); return;
      case 'plugin_resource_grants': return [grant];
      default: throw new Error('不应调用 ' + name);
    }
  });
});

afterEach(() => {
  for (const close of dispose.splice(0)) close();
  resetEventChannelsForTest();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it('等底层订阅建立后再读快照；事件载荷不构成申请，卸载后也不会再刷新', async () => {
  const opening = deferred<() => void>();
  listen.mockReturnValueOnce(opening.promise);
  const handle = watch();
  await flush();
  expect(invoke).not.toHaveBeenCalled();
  expect(listen).toHaveBeenCalledWith(changed, expect.any(Function));
  requests.push(second);
  opening.resolve(vi.fn());
  await flush();
  expect(state.items).toEqual([first, second]);
  expect(replied()).toEqual([]);
  handle.dispose();
  document.dispatchEvent(new Event('visibilitychange'));
  await flush();
  expect(subscriberCount(changed)).toBe(0);
  expect(replied()).toEqual([{ ticket: first.ticket, decision: 'deny' }, { ticket: second.ticket, decision: 'deny' }]);
  expect(invoke).toHaveBeenCalledTimes(3);
});

it('订阅失败仍核对待审申请，重连后补读；卸载后不再重试', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  listen.mockRejectedValueOnce(new Error('暂不可用'));
  const handle = watch();
  await flush();
  expect(state.items).toEqual([first]);
  expect(subscriberCount(changed)).toBe(0);
  requests = [second];
  await vi.advanceTimersByTimeAsync(5000);
  expect(state.items).toEqual([second]);
  expect(subscriberCount(changed)).toBe(1);
  handle.dispose();
  await vi.advanceTimersByTimeAsync(10000);
  expect(listen).toHaveBeenCalledTimes(2);
  expect(subscriberCount(changed)).toBe(0);
});

it('刷新期间不可提交；乱序的旧快照、已撤回的票据和伪造事件都不能给另一项授权', async () => {
  const handle = watch();
  await flush();
  const old = state.items[0];
  const stale = deferred<ResourceRequest[]>();
  invoke.mockReturnValueOnce(stale.promise);
  change();
  await handle.reply(old, 'session');
  requests = [second];
  change();
  await flush();
  stale.resolve([first]);
  await flush();
  expect(state.items).toEqual([second]);
  await handle.reply(old, 'once');
  expect(replied()).toEqual([]);
  await handle.reply(state.items[0], 'once');
  expect(replied()).toEqual([{ ticket: second.ticket, decision: 'once' }]);
});

it('待审顺序稳定，目标变化必须重新核对；同票的重复点击和通知只提交一次', async () => {
  const handle = watch();
  await flush();
  const old = state.items[0];
  requests = [second, first];
  change();
  await flush();
  expect(state.items[0]).toBe(old);
  requests = [{ ...first, origin: 'https://other.example' }];
  change();
  await flush();
  expect(state.items[0]).not.toBe(old);
  await handle.reply(old, 'once');
  const current = state.items[0];
  const sent = deferred<void>();
  invoke.mockReturnValueOnce(sent.promise);
  const pending = handle.reply(current, 'session');
  await handle.reply(current, 'session');
  change();
  await flush();
  expect(state.items).toEqual([]);
  expect(replied()).toEqual([{ ticket: first.ticket, decision: 'session' }]);
  sent.resolve();
  await pending;
  await flush();
  expect(state.items).toEqual([]);
});

it('允许回执失联时仅重新读取，需要用户重新选择，不能自动重放', async () => {
  const handle = watch();
  await flush();
  const old = state.items[0];
  invoke.mockRejectedValueOnce(new Error('失去响应'));
  await handle.reply(old, 'session');
  await flush();
  expect(onFailure).toHaveBeenCalledOnce();
  expect(state.items).toEqual([first]);
  await handle.reply(old, 'once');
  change();
  await flush();
  expect(replied()).toEqual([{ ticket: first.ticket, decision: 'session' }]);
});

it('快照读失败时收回旧审批，恢复前台后再读；卸载后忽略在途返回', async () => {
  const handle = watch();
  await flush();
  const old = state.items[0];
  invoke.mockRejectedValueOnce(new Error('过期'));
  change();
  await flush();
  expect(state).toEqual({ items: [], checking: false, failed: true });
  await handle.reply(old, 'once');
  expect(replied()).toEqual([]);
  document.dispatchEvent(new Event('visibilitychange'));
  await flush();
  expect(state.items).toEqual([first]);
  const late = deferred<ResourceRequest[]>();
  invoke.mockReturnValueOnce(late.promise);
  change();
  const before = state;
  handle.dispose();
  late.resolve([second]);
  await flush();
  expect(state).toBe(before);
});

it('授权列表与审批共享底层订阅，退出设置只取消列表，不影响后续申请', async () => {
  watch();
  const update = vi.fn();
  const grants = watchResourceGrants(target.id, target.revision, update);
  dispose.push(grants.dispose);
  await flush();
  expect(listen).toHaveBeenCalledOnce();
  expect(invoke).toHaveBeenCalledWith('plugin_resource_grants', target);
  expect(update).toHaveBeenLastCalledWith({ items: [grant], checking: false, failed: false });
  grants.dispose();
  update.mockClear();
  requests = [second];
  change();
  await flush();
  expect(update).not.toHaveBeenCalled();
  expect(state.items).toEqual([second]);
});
