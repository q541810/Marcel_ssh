// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { UiNode, UiRegistration } from '@/lib/pluginUi';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import { resetBackHandlers } from '@/lib/backHandler';
import { PluginUiRuntime } from './pluginUiRuntime';
import { PluginSlot } from './PluginSlot';
import { readPointer } from './pluginViewModel';
import { widgetChannels } from './pluginWidgetChannels';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));

const stack = (...children: UiNode[]): UiNode => ({ kind: 'stack', children });
const button: UiNode = { kind: 'button', action: 'refresh', label: '刷新' };
const field: UiNode = { kind: 'input', id: 'target', label: '目标', initial: '初始' };
const registration = (id: string, inline: UiNode, pluginId = 'viewer', revision = 'v1', slot = 'settings.inline'): UiRegistration => ({
  pluginId, pluginName: pluginId, revision, contribution: { id, inline, slot, label: id },
});

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  invoke.mockReset();
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.unstubAllGlobals();
});

function render(entries: UiRegistration[], mobile = false, sourceText?: string) {
  const registry = buildUiRegistry(entries, mobile ? 'android' : 'windows');
  act(() => {
    root.render(
      <PluginUiRuntime.Provider value={{ registry, mobile, reload: vi.fn(), show: vi.fn() }}>
        <PluginSlot name="settings.inline" />
        <PluginSlot name="app.status" />
        {sourceText !== undefined && (
          <PluginSlot name="agent.tool.body" slotKey="lookup" sourceText={sourceText}><b>原始结果</b></PluginSlot>
        )}
      </PluginUiRuntime.Provider>,
    );
  });
  return registry;
}

function find(label: string) {
  const button = Array.from(host.querySelectorAll('button')).find(
    (el) => el.textContent?.includes(label) || el.getAttribute('aria-label') === label,
  );
  expect(button, label).toBeDefined();
  return button!;
}

async function click(label: string) {
  await act(async () => { find(label).click(); });
}

describe.each([false, true])('插件原生数据控件（手机 %s）', (mobile) => {
  it('卡片原文只原位呈现，未选择的列不外显，操作参数和发布频道都收不到原文', async () => {
    const view = stack(
      { kind: 'chart', from: 'source', path: '/trend', variant: 'line', label: '趋势' },
      { kind: 'table', from: 'source', path: '/rows', label: '结果', columns: [{ key: 'name', label: '设备' }] },
      { kind: 'button', label: '核对', action: 'check', publish: 'report' },
    );
    const body = registration('body', view, 'viewer', 'v1', 'agent.tool.body');
    body.contribution.mode = 'replace';
    body.contribution.key = 'lookup';
    const status = registration('watch', { kind: 'list', label: '公开状态', channel: 'report' });
    const source = JSON.stringify({ trend: [1, 22], rows: [{ name: '测试设备', hidden: '隐藏字段' }] });
    render([body, status], mobile, source);
    expect(host.textContent).toContain('测试设备');
    expect(host.textContent).not.toContain('隐藏字段');
    expect(host.textContent).not.toContain('原始结果');
    expect(host.querySelector('svg[role="img"]')?.getAttribute('aria-label')).toContain('最大 22');
    expect(host.querySelector('button[aria-label^="填入"]')).toBeNull();
    expect(host.textContent).toContain('公开状态 · 等待数据');
    invoke.mockResolvedValueOnce({ output: '["仅手动结果"]' });
    await click('核对');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
      input: '{"context":{},"values":{}}',
    }));
    expect(host.querySelector('ul[aria-label="公开状态"]')?.textContent).toBe('仅手动结果');
    await click('查看原内容');
    expect(host.textContent).toContain('原始结果');
    await click('查看插件视图');
    for (const invalid of ['{}', '非 JSON', '{"trend":[1],"rows":{}}', '{"trend":["非数字"],"rows":[]}']) {
      render([body, status], mobile, invalid);
      expect(host.textContent).toContain('原始结果');
      expect(host.textContent).not.toContain('测试设备');
      expect(host.querySelector('svg[role="img"]')).toBeNull();
    }
    const badNode = stack(field, { kind: 'list', from: 'source', field: 'target', label: '无效回填' });
    render([{ ...body, contribution: { ...body.contribution, inline: badNode } }], mobile, '["不能填入"]');
    expect(host.textContent).toContain('原始结果');
    expect(host.textContent).not.toContain('不能填入');
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it('单行位置可打开本机弹层，点选数据回填原表单，手机可用返回键退出', async () => {
    const data = stack(field, { kind: 'list', label: '目标列表', data: ['甲', '乙'], field: 'target' });
    render([registration('toolbar', data, 'demo', 'v1', 'app.status')], mobile);
    expect(host.textContent).toContain('目标列表 · 2 项');
    await act(async () => {
      find('查看目标列表').click();
      if (mobile) await import('@/mobile/ui/MobileSheet');
    });
    const selected = document.querySelector<HTMLButtonElement>('[aria-label="填入 乙"]');
    expect(selected).toBeTruthy();
    act(() => selected?.click());
    expect(host.querySelector('input')?.value).toBe('乙');
    expect(find('查看目标列表').getAttribute('aria-expanded')).toBe('false');
    await click('查看目标列表');
    expect(find('查看目标列表').getAttribute('aria-expanded')).toBe('true');
    act(() => {
      if (mobile) expect(window.__marcelHandleBack?.()).toBe(true);
      else document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(find('查看目标列表').getAttribute('aria-expanded')).toBe('false');
    expect(host.querySelector('input')?.value).toBe('乙');
    expect(invoke).not.toHaveBeenCalled();
  });

  it('表格仅展示选中列，主动填入再提交，清空恢复默认值且不调用插件', async () => {
    const view = stack(
      field, button,
      { kind: 'table', path: '/a~1b/~0', label: '设备', columns: [
        { key: 'id', label: '编号' }, { key: 'name', label: '名称' },
      ], field: 'target', selectKey: 'id' },
      { kind: 'reset', label: '清空' },
    );
    render([registration('table', view)], mobile);
    expect(host.textContent).toContain('等待数据');
    const data = { 'a/b': { '~': [{ id: 0, name: '<img src=x>{{context.size}}', private: '不会显示' }] } };
    invoke.mockResolvedValue({ output: JSON.stringify(data) });
    await click('刷新');
    expect(host.querySelector('table')?.textContent).toContain('<img src=x>{{context.size}}');
    expect(host.querySelector('img')).toBeNull();
    expect(host.textContent).not.toContain('不会显示');
    await click('填入 0');
    expect(host.querySelector('input')?.value).toBe('0');
    expect(invoke).toHaveBeenCalledTimes(1);
    await click('刷新');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
      action: 'refresh', input: '{"context":{},"values":{"target":"0"}}',
    }));
    await click('清空');
    expect(host.querySelector('input')?.value).toBe('初始');
    expect(host.textContent).toContain('等待数据');
    expect(host.textContent).not.toContain('输入已修改');
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it('折叠枝叶只按用户展开，选择保留特殊字符，列表换页后换结果复位', async () => {
    const view = stack(
      { kind: 'tree', label: '分组', field: 'target', data: [{ label: '一组', children: [
        { label: '叶子', value: '数据"<>' },
      ] }] },
      field, button, { kind: 'list', label: '任务' },
    );
    render([registration('tree', view)], mobile);
    expect(host.textContent).not.toContain('叶子');
    await click('一组');
    expect(find('一组').getAttribute('aria-expanded')).toBe('true');
    await click('填入 数据"<>');
    expect(host.querySelector('input')?.value).toBe('数据"<>');
    await click('一组');
    expect(host.textContent).not.toContain('叶子');
    expect(invoke).not.toHaveBeenCalled();
    invoke.mockResolvedValueOnce({ output: JSON.stringify(Array.from({ length: 5000 }, (_, i) => `序号-${i}!`)) });
    await click('刷新');
    expect(host.querySelectorAll('li').length).toBeLessThan(40);
    expect(host.textContent).toContain('序号-0!');
    await click('下一页');
    expect(host.textContent).not.toContain('序号-0!');
    invoke.mockResolvedValueOnce({ output: JSON.stringify(['新结果']) });
    await click('刷新');
    expect(host.textContent).toContain('新结果');
    expect(host.textContent).not.toContain('下一页');
  });

  it('柱图与折线图支持负数、极值、单点，图下可核对每个读数', async () => {
    const rows = Array.from({ length: 12000 }, (_, i) => ({ label: `测量-${i}`, value: i === 1000 ? 4321 : -2 }));
    const graph: UiNode = { kind: 'chart', label: '温度', variant: 'bar' };
    render([registration('chart', stack(
      button, graph,
      { kind: 'chart', label: '单一值', variant: 'line', data: [0] },
      { kind: 'chart', label: '极值', variant: 'line', data: [-1.7e308, 1.7e308] },
    ))], mobile);
    invoke.mockResolvedValueOnce({ output: JSON.stringify(rows) });
    await click('刷新');
    const svg = host.querySelector('svg[role=img]')!;
    expect(svg.getAttribute('aria-label')).toContain('最小 -2，最大 4321');
    expect(svg.querySelectorAll('rect').length).toBeLessThan(200);
    expect(svg.textContent).toContain('测量-1000');
    expect(host.innerHTML).not.toMatch(/Infinity|NaN/);
    expect(host.querySelectorAll('li')).toHaveLength(0);
    await click('查看 12000 项数据');
    expect(host.querySelector('ul')?.textContent).toContain('测量-0');
    await click('下一页');
    expect(host.querySelector('ul')?.textContent).toContain('测量-24');
    invoke.mockResolvedValueOnce({ output: '[{"label":"a","value":"1"}]' });
    await click('刷新');
    expect(host.textContent).toContain('需要有限数值');
    expect(host.querySelectorAll('svg[role=img]')).toHaveLength(2);
  });

  it('同修订的手动结果更新两个区域，失败保留成功值，不进入订阅者表单、其他插件或新修订', async () => {
    const publish: UiNode = { kind: 'button', action: 'refresh', label: '刷新', publish: 'load' };
    const status: UiNode = { kind: 'chart', label: '趋势', channel: 'load', variant: 'line', path: '/trend' };
    const view = stack(
      { kind: 'list', channel: 'load', path: '/values', label: '自己的结果' },
      { kind: 'button', label: '核对', action: 'check' },
    );
    const entries = [
      registration('A', publish),
      registration('B', view),
      registration('C', { kind: 'list', channel: 'load', label: '他人的结果', path: '/values' }, 'other'),
      registration('D', status, 'viewer', 'v1', 'app.status'),
    ];
    render(entries, mobile);
    const data = JSON.stringify({ values: ['数据 42'], trend: [1, 2] });
    invoke.mockResolvedValueOnce({ output: data });
    await click('刷新');
    expect(host.querySelector('ul[aria-label="自己的结果"]')?.textContent).toBe('数据 42');
    expect(host.textContent).toContain('他人的结果 · 等待数据');
    expect(host.querySelector('[aria-label^="趋势，"]')).toBeTruthy();
    invoke.mockRejectedValueOnce({ kind: 'Other', message: '测试错误' });
    await click('刷新');
    expect(host.querySelector('ul')?.textContent).toBe('数据 42');
    invoke.mockResolvedValueOnce({ output: '' });
    await click('核对');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
      input: '{"context":{},"values":{}}',
    }));
    render(entries.map((item) => ({ ...item, revision: 'v2' })), mobile);
    expect(host.textContent).not.toContain('数据 42');
    expect(host.textContent).toContain('自己的结果 · 等待数据');
    expect(host.textContent).toContain('趋势 · 等待数据');
  });

  it('即使收到绕过清单检查的声明，绑定宿主目标的表单也不能发布回声，本地菜单能与发布共用', async () => {
    const publish: UiNode = { kind: 'button', action: 'refresh', label: '发布', publish: 'feed' };
    const watcher = registration('watch', { kind: 'list', label: '共享结果', channel: 'feed' });
    const unsafe = stack(publish, stack({ kind: 'host', operation: 'draft.read', label: '读取' }));
    const local = stack(publish, { kind: 'host', operation: 'ui.menu', label: '选择' });
    invoke.mockResolvedValueOnce({ output: '["私有回声"]' });
    render([registration('unsafe', unsafe), watcher], mobile);
    await click('发布');
    expect(host.textContent).toContain('私有回声');
    expect(host.textContent).toContain('共享结果 · 等待数据');
    render([registration('local', local), watcher], mobile);
    invoke.mockResolvedValueOnce({ output: '["主动发布"]' });
    await click('发布');
    expect(host.querySelector('ul[aria-label="共享结果"]')?.textContent).toBe('主动发布');
  });
});

it('并发发布以最近一次成功的发起顺序为准，旧修订和已撤下入口无法发起', () => {
  const entry = registration('view', button);
  const index = buildUiRegistry([entry], 'windows');
  const channel = widgetChannels(index, entry)!;
  const first = channel.begin('items');
  const latest = channel.begin('items');
  latest('["new"]');
  first('["old"]');
  expect(channel.read('items')).toEqual(['new']);
  expect(channel.read('empty')).toBeUndefined();
  expect(widgetChannels(index, { ...entry, revision: 'old' })).toBeUndefined();
  expect(widgetChannels(buildUiRegistry([], 'windows'), entry)).toBeUndefined();
});

it('指针不访问原型、数组额外属性、getter 或非规范下标', () => {
  const read = vi.fn(() => 'never');
  const data = Object.defineProperty(Object.create({ parent: 1 }), 'private', { get: read });
  expect(readPointer([data], '/0/private')).toBeUndefined();
  expect(readPointer([data], '/0/parent')).toBeUndefined();
  expect(readPointer([data], '/0/toString')).toBeUndefined();
  expect(readPointer([data], '/00')).toBeUndefined();
  expect(readPointer([data], '/length')).toBeUndefined();
  expect(readPointer({ '~': { '/': false } }, '/~0/~1')).toBe(false);
  expect(read).not.toHaveBeenCalled();
});
