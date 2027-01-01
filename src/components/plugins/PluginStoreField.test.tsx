// @vitest-environment jsdom
import { act, StrictMode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { publishPluginList } from '@/lib/localPlugins';
import { uiStoreKeys, type UiNode, type UiRegistration } from '@/lib/pluginUi';
import { buildUiRegistry, uiHasOutput } from '@/lib/pluginUiRegistry';
import { PluginUiRuntime } from './pluginUiRuntime';
import { PluginSlot } from './PluginSlot';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const invoke = vi.hoisted(() => vi.fn());
const listen = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));
vi.mock('@tauri-apps/api/event', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/event')>(), listen,
}));

const stack = (...children: UiNode[]): UiNode => ({ kind: 'stack', children });
const entry = (id: string, inline: UiNode, slot = 'settings.inline', revision = 'r1'): UiRegistration => ({
  pluginId: 'example', pluginName: '离线统计', revision, contribution: { id, label: id, slot, inline },
});
const store = (path: string, label: string): UiNode => ({ kind: 'store', key: 'tasks', label, path });
const reply = (version: string, value: unknown) => ({ key: 'tasks', version, exists: true, value });
const summary = entry('summary', store('/name', '当前任务'), 'app.status');
const stop = vi.fn();
let container: HTMLDivElement;
let root: Root;
let emit: () => void;

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { resolve, promise };
}

beforeEach(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  invoke.mockReset();
  stop.mockClear();
  listen.mockReset().mockImplementation(async (_event: string, notify: (event: { payload: null }) => void) => {
    emit = () => notify({ payload: null });
    return stop;
  });
  container = document.body.appendChild(document.createElement('div'));
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  resetBackHandlers();
  vi.unstubAllGlobals();
});

async function render(entries: UiRegistration[], mobile = false) {
  const registry = buildUiRegistry(entries, mobile ? 'android' : 'windows');
  await act(async () => {
    root.render(
      <StrictMode>
        <PluginUiRuntime.Provider value={{ registry, mobile, reload: vi.fn(), show: vi.fn() }}>
          <PluginSlot name="settings.inline" />
          <PluginSlot name="app.status" />
        </PluginUiRuntime.Provider>
      </StrictMode>,
    );
  });
}

async function click(label: string, mobile = false) {
  const button = [...container.querySelectorAll('button')].find((node) =>
    node.getAttribute('aria-label') === label || node.textContent === label);
  expect(button, label).toBeTruthy();
  await act(async () => {
    button!.click();
    if (mobile) await import('@/mobile/ui/MobileSheet');
  });
}

describe.each([false, true])('本机插件结构化状态 · mobile=%s', (mobile) => {
  it('同一入口合并请求，各入口按修订分别读取，状态只供原生控件展示', async () => {
    const group = stack(
      store('/a~1b/~0', '任务'), store('/done', '完成'), store('/missing', '缺项'),
      store('/zero', '数量'), store('/none', '空值'), store('/nested', '摘要'),
      { kind: 'list', label: '列表', from: 'store', store: 'tasks', path: '/names' },
      { kind: 'table', label: '表格', from: 'store', store: 'tasks', path: '/records',
        columns: [{ key: 'name', label: '设备' }] },
      { kind: 'tree', label: '目录', from: 'store', store: 'tasks', path: '/children' },
      { kind: 'chart', label: '进度', variant: 'bar', from: 'store', store: 'tasks', path: '/trend' },
      { kind: 'list', label: '其他', channel: 'tasks' },
      { kind: 'shared', key: 'tasks', label: '选择' },
      { kind: 'input', label: '过滤', id: 'query' },
      { kind: 'button', label: '提交', action: 'submit' },
    );
    const page = entry('page', group);
    const toolbar = entry('toolbar', {
      kind: 'list', label: '快捷查看', from: 'store', store: 'tasks', path: '/names',
    }, 'app.status');
    const result = reply('v1', {
      'a/b': { '~': '<img src=x>{{values.query}}' }, done: false, zero: 0, none: null, nested: { title: '任务摘要' },
      names: ['第一项'], records: [{ name: '机器一', private: '未选中的数据' }],
      children: [{ label: '项目', children: ['文件'] }], trend: [1, 2, 3],
    });
    invoke.mockImplementation(async (cmd) => cmd === 'plugin_ui_store' ? result : { output: '正常回执' });
    expect(uiStoreKeys(page.contribution)).toEqual(['tasks']);
    expect(uiHasOutput(group)).toBe(false);
    await render([page, toolbar], mobile);
    expect(listen).toHaveBeenCalledOnce();
    expect(listen).toHaveBeenCalledWith('plugin-stores-changed', expect.any(Function));
    expect(invoke).toHaveBeenCalledTimes(2);
    for (const contributionId of ['page', 'toolbar']) {
      expect(invoke).toHaveBeenCalledWith('plugin_ui_store', {
        id: 'example', revision: 'r1', contributionId, key: 'tasks',
      });
    }
    expect(container.querySelector('img')).toBeNull();
    for (const label of ['任务 <img src=x>{{values.query}}', '完成 false', '数量 0', '空值 null',
      '缺项 · 未找到字段', '摘要 {"title":"任务摘要"}', '选择 未设置', '其他 · 等待数据']) {
      expect(container.textContent).toContain(label);
    }
    expect(container.textContent).not.toContain('未选中的数据');
    expect(container.querySelector('table')?.textContent).toContain('机器一');
    expect(container.querySelector('ul[aria-label=列表]')?.textContent).toContain('第一项');
    expect(container.querySelector('ul[aria-label=目录]')?.textContent).toContain('项目');
    expect(container.querySelector('svg[role=img]')).toBeTruthy();
    expect(container.querySelector('[aria-label^="填入"]')).toBeNull();
    await click('提交');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
      input: '{"context":{},"values":{"query":""}}',
    }));
    expect(container.textContent).toContain('正常回执');
    await click('查看快捷查看', mobile);
    expect(document.querySelector('ul[aria-label=快捷查看]')?.textContent).toContain('第一项');
    await act(async () => { emit(); emit(); });
    expect(invoke).toHaveBeenCalledTimes(5);
    expect(document.querySelector('ul[aria-label=快捷查看]')?.textContent).toContain('第一项');
    expect(listen).toHaveBeenCalledOnce();
  });

  it('新读取优先，授权或协作变化立即隐藏旧值，撤权后迟到的响应不能恢复状态', async () => {
    const delayed = deferred<ReturnType<typeof reply>>();
    invoke.mockReturnValueOnce(delayed.promise);
    await render([summary], mobile);
    expect(container.textContent).toContain('读取中');
    invoke.mockResolvedValueOnce(reply('current', { name: '已更新' }));
    await act(async () => emit());
    expect(container.textContent).toContain('已更新');
    await act(async () => delayed.resolve(reply('stale', { name: '旧值' })));
    expect(container.textContent).not.toContain('旧值');
    const changed = deferred<ReturnType<typeof reply>>();
    invoke.mockReturnValueOnce(changed.promise);
    await act(async () => publishPluginList([]));
    expect(container.textContent).not.toContain('已更新');
    const old = emit;
    await render([], mobile);
    expect(stop).toHaveBeenCalledOnce();
    await act(async () => { old(); changed.resolve(reply('orphan', { name: '无权' })); });
    expect(invoke).toHaveBeenCalledTimes(3);
    expect(container.textContent).not.toContain('无权');
    invoke.mockResolvedValueOnce({ key: 'tasks', version: 'empty', exists: false, value: null });
    await render([{ ...summary, revision: 'r2' }], mobile);
    expect(container.textContent).toContain('未设置');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_store', expect.objectContaining({ revision: 'r2' }));
  });
});

it('监听尚未建立就退出时不读值，迟到的监听会被释放；错误可重试，不直接显示原始异常', async () => {
  const start = deferred<() => void>();
  listen.mockReturnValueOnce(start.promise);
  await render([summary]);
  expect(invoke).not.toHaveBeenCalled();
  await render([]);
  await act(async () => start.resolve(stop));
  expect(stop).toHaveBeenCalledOnce();
  expect(invoke).not.toHaveBeenCalled();
  listen.mockRejectedValueOnce(new Error('内部事件失败'));
  await render([summary]);
  expect(container.textContent).not.toContain('内部事件失败');
  expect(container.textContent).toContain('状态不可用');
  invoke.mockRejectedValueOnce({ kind: 'PluginConflict', message: '旧修订标识' });
  await click('重新读取当前任务');
  expect(container.textContent).toContain('插件已更改');
  expect(container.textContent).not.toContain('旧修订标识');
  invoke.mockResolvedValueOnce(reply('recovered', { name: '已恢复' }));
  await click('重新读取当前任务');
  expect(container.textContent).toContain('已恢复');
});

it('连续更新合并补读，等待旧请求时仍能显示较新的结果', async () => {
  const first = deferred<ReturnType<typeof reply>>();
  const second = deferred<ReturnType<typeof reply>>();
  invoke.mockResolvedValueOnce(reply('1', { name: '初始' }))
    .mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise)
    .mockResolvedValueOnce(reply('4', { name: '最新' }));
  await render([summary], true);
  for (let i = 0; i < 12; i++) await act(async () => emit());
  expect(invoke).toHaveBeenCalledTimes(3);
  expect(container.textContent).toContain('初始');
  await act(async () => first.resolve(reply('2', { name: '过期' })));
  expect(invoke).toHaveBeenCalledTimes(4);
  expect(container.textContent).toContain('最新');
  await act(async () => second.resolve(reply('3', { name: '迟到' })));
  expect(container.textContent).toContain('最新');
});

it.each([false, true])('通知持续快于读取时仍逐次展示新值，授权切换阻断所有旧请求（手机 %s）', async (mobile) => {
  const reads = Array.from({ length: 10 }, () => deferred<ReturnType<typeof reply>>());
  for (const read of reads) invoke.mockReturnValueOnce(read.promise);
  await render([summary], mobile);
  // 每次读取完成前另有多次通知。插件还在持续更新，不能一直停留在“读取中”。
  for (let i = 0; i < 4; i++) {
    for (let j = 0; j < 5; j++) await act(async () => emit());
    await act(async () => reads[i].resolve(reply(String(i), { name: '进度' + i })));
    expect(container.textContent).toContain('进度' + i);
    expect(invoke).toHaveBeenCalledTimes(i + 3);
  }
  // 两个请求尚未返回。新的授权上下文立刻清掉旧值，再读不受旧请求阻塞。
  await act(async () => publishPluginList([]));
  expect(container.textContent).not.toContain('进度');
  expect(invoke).toHaveBeenCalledTimes(7);
  await act(async () => emit());
  expect(invoke).toHaveBeenCalledTimes(8);
  await act(async () => reads[4].resolve(reply('before', { name: '旧授权' })));
  expect(container.textContent).not.toContain('旧授权');
  await act(async () => reads[6].resolve(reply('current', { name: '新授权' })));
  expect(container.textContent).toContain('新授权');
  await act(async () => reads[5].resolve(reply('before2', { name: '旧授权' })));
  expect(container.textContent).toContain('新授权');
  await act(async () => reads[7].resolve(reply('final', { name: '收尾' })));
  expect(container.textContent).toContain('收尾');
});

it('同名字段与发布频道不接收状态回填，错误的列表类型不能退回操作结果', async () => {
  // 即使绕过安装时对 field、selectKey 的拒绝，状态控件仍然没有表单回填或发布入口。
  const malformed = { kind: 'list', label: '非法回填', from: 'store', store: 'tasks',
    path: '/names', field: 'target' } as unknown as UiNode;
  const page = entry('test', stack(malformed,
    { kind: 'input', label: '值', id: 'target', shared: 'tasks' },
    { kind: 'list', label: '已选数据', from: 'store', store: 'tasks', path: '/wrong' },
    { kind: 'list', label: '空列表', from: 'store', store: 'tasks', path: '/empty' },
    { kind: 'list', label: '频道', channel: 'tasks' },
  ));
  invoke.mockResolvedValue(reply('v1', { names: ['只读'], wrong: false, empty: [] }));
  await render([page]);
  expect(container.textContent).toContain('只读');
  expect(container.querySelector('[aria-label^="填入"]')).toBeNull();
  expect(container.querySelector('input')?.value).toBe('');
  expect(container.textContent).toContain('已选数据 · 未找到数据列表');
  expect(container.textContent).toContain('空列表 · 暂无数据');
  expect(container.textContent).toContain('频道 · 等待数据');
});
