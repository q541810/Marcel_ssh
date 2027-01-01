// @vitest-environment jsdom
import { act, StrictMode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { publishPluginList } from '@/lib/localPlugins';
import type { UiComponentNode, UiContribution, UiNode, UiRegistration } from '@/lib/pluginUi';
import { PluginSlot } from './PluginSlot';
import { PluginUiProvider } from './PluginUiProvider';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const invoke = vi.hoisted(() => vi.fn());
const listen = vi.hoisted(() => vi.fn());
const web = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));
vi.mock('@tauri-apps/api/event', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/event')>(), listen,
}));
// 只替换隔离 Worker 的边界，注册快照、组件树、回填与授权撤销走真实代码。
vi.mock('./PluginWebComponent', () => ({ PluginWebComponent: (props: unknown) => {
  web(props);
  return <span>隔离画布</span>;
} }));

const stack = (...children: UiNode[]): UiNode => ({ kind: 'stack', children });
const text = (text: string): UiNode => ({ kind: 'text', text });
const field = (id: string): UiNode => ({ kind: 'input', id, label: id });
const reference = (id: string, extra: Partial<UiComponentNode> = {}): UiComponentNode => ({ kind: 'component', id, ...extra });
const action: UiNode = { kind: 'button', label: '提交', action: 'run' };
const link = (id: string, pluginId: string, selection = 's1') => ({ id, pluginId, revision: 'r1', selection, required: false });
function entry(pluginId: string, id: string, props: Partial<UiContribution>): UiRegistration {
  return { pluginId, pluginName: pluginId, revision: 'r1', contribution: { id, label: id, slot: 'settings.inline', ...props } };
}
const component = (pluginId: string, id: string, props: Partial<UiContribution>) =>
  entry(pluginId, id, { slot: 'ui.component', version: '1.1.0', ...props });
const events = { choose: { type: 'object', required: ['value'], properties: { value: { type: 'string' } }, additionalProperties: false } };
const send = (label: string, value: string): UiNode => ({ kind: 'emit', label, event: 'choose', value: { value } });
const source = component('library', 'picker', {
  parameters: { type: 'object', required: ['location'], properties: { location: { type: 'string' } } }, events,
  view: stack(text('站点 {{props.location}}'), field('name'), send('选中 {{props.location}}', '{{values.name}}')),
});
const selector = (location: string, target = 'target') => reference('picker', {
  version: '^1', props: { location }, on: { choose: { field: target } }, fallback: text('选择器已断开'),
});
let root: Root;
let container: HTMLDivElement;
let snapshot: UiRegistration[];
let refreshStore: () => void;
let resize: (width: number) => void;
const scroll = Element.prototype.scrollIntoView;

beforeEach(() => {
  resize = vi.fn();
  vi.stubGlobal('ResizeObserver', class {
    constructor(private notify: ResizeObserverCallback) {}
    observe(el: Element) {
      if (el.matches('[data-plugin-component]')) {
        resize = (width) => this.notify([{ contentRect: { width } } as ResizeObserverEntry], this as unknown as ResizeObserver);
      }
    }
    disconnect() {}
  });
  Element.prototype.scrollIntoView = vi.fn();
  container = document.body.appendChild(document.createElement('div'));
  root = createRoot(container);
  web.mockReset();
  listen.mockReset().mockImplementation(async (_name, notify) => {
    refreshStore = () => notify({ payload: null });
    return vi.fn();
  });
  invoke.mockReset().mockImplementation(async (command) => {
    if (command === 'plugin_ui_list') return snapshot;
    if (command === 'plugin_ui_run') return { output: '["私有操作结果"]' };
    if (command === 'plugin_ui_store') return { key: 'stats', version: 'v1', exists: true,
      value: { section: { points: [1, 7, 3], rows: ['仅展示'] }, other: '未授权给组件的其他数据' } };
    throw new Error('出现额外 IPC：' + command);
  });
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  resetBackHandlers();
  Element.prototype.scrollIntoView = scroll;
  vi.unstubAllGlobals();
});

async function render(mobile: boolean, ...entries: UiRegistration[]) {
  snapshot = entries;
  await act(async () => {
    root.render(<StrictMode><PluginUiProvider mobile={mobile}>
      <PluginSlot name="settings.inline" />
      <PluginSlot name="agent.message.body" context={{ role: 'user' }} sourceText="原消息">内置正文</PluginSlot>
      <PluginSlot name="app.workspace" />
      <PluginSlot name="app.status" />
    </PluginUiProvider></StrictMode>);
    if (mobile) await import('@/mobile/ui/MobileSelect');
  });
}
async function update(...entries: UiRegistration[]) {
  snapshot = entries;
  await act(async () => { publishPluginList([]); });
}
function input(label: string, instance = 0) {
  return document.querySelectorAll<HTMLInputElement>(`input[aria-label="${label}"]`)[instance];
}
function edit(field: HTMLInputElement, text: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, text);
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function click(label: string) {
  const button = [...document.querySelectorAll('button')].find((item) =>
    item.getAttribute('aria-label') === label || item.textContent === label);
  expect(button, label).toBeTruthy();
  await act(async () => { button!.click(); });
}

describe.each([false, true])('可复用组件 · 手机 %s', (mobile) => {
  it('缺少必需组件时只阻止使用返回字段的操作，连接后恢复', async () => {
    const caller = entry('app', 'home', { inline: stack(field('target'), selector('北区'), action,
      { kind: 'button', action: 'run', label: '单独检查', input: 'check' }) });
    await render(mobile, { ...caller, missingComponents: ['picker'] }, source);
    expect(container.textContent).toContain('请在「插件协作」连接必需组件');
    const blocked = (text: string) => [...container.querySelectorAll('button')]
      .find((button) => button.textContent === text)?.disabled;
    expect(blocked('提交')).toBe(true);
    expect(blocked('单独检查')).toBe(false);
    await update({ ...caller, components: [link('picker', 'library')] }, source);
    expect(blocked('提交')).toBe(false);
    expect(container.textContent).not.toContain('连接必需组件');
  });

  it('仅实际挂载的局部替换阻止提交缺失的必需字段，切换布局或重新连接即恢复', async () => {
    const panel = component('app', 'panel', {
      view: { kind: 'outlet', id: 'shown' }, narrow: text('窄屏摘要'),
    });
    const caller = entry('app', 'home', { inline: stack(
      field('target'), field('other'), reference('panel', {
        slots: { shown: stack(selector('西区')), unused: selector('未展示', 'other') },
        fallback: selector('备用', 'other'),
      }), action,
      { kind: 'button', label: '仅提交选择', action: 'run', input: '{{values.target}}' },
      { kind: 'button', label: '仅提交其他', action: 'run', input: '{{values.other}}' },
    ) });
    const connected = { ...caller, components: [{ ...link('picker', 'library'), required: true }] };
    const blocked = (label: string) => [...container.querySelectorAll('button')].find(b => b.textContent === label)!.disabled;
    await render(mobile, connected, panel, source);
    act(() => resize(480));
    edit(input('name'), '旧值');
    await click('选中 西区');
    expect(input('target').value).toBe('旧值');
    await update({ ...caller, missingComponents: ['picker'] }, panel, source);
    expect(container.textContent).toContain('请在「插件协作」连接必需组件');
    expect(blocked('仅提交其他')).toBe(false);
    expect(blocked('仅提交选择')).toBe(true);
    expect(blocked('提交')).toBe(true);
    act(() => resize(479));
    expect(container.textContent).toContain('窄屏摘要');
    expect(blocked('提交')).toBe(false);
    act(() => resize(480));
    expect(blocked('提交')).toBe(true);
    await update(connected, panel, source);
    expect(blocked('提交')).toBe(false);
  });

  it('参数无效时只按已展开的备用组件拦截，恢复后不受未展示的备用组件影响', async () => {
    const panel = component('app', 'panel', {
      parameters: { type: 'object', properties: { title: { minLength: 1 } } }, view: text('有效内容'),
    });
    const caller = entry('app', 'home', { inline: stack(field('target'), field('query'),
      reference('panel', { props: { title: '{{values.query}}' }, fallback: selector('备用') }), action) });
    await render(mobile, { ...caller, missingComponents: ['picker'] }, panel);
    expect(container.textContent).toContain('请在「插件协作」连接必需组件');
    expect(container.querySelector('button')!.disabled).toBe(true);
    edit(input('query'), '有效');
    expect(container.textContent).toContain('有效内容');
    expect(container.querySelector('button')!.disabled).toBe(false);
  });

  it('嵌套必需组件断开时只阻止实际引用其字段的事件，固定值与其他字段仍可返回', async () => {
    const panel = component('app', 'panel', { events: { choose: { ...events.choose, additionalProperties: true } }, view: stack(
      field('draft'), field('draft.other'), selector('西区', 'draft'),
      send('选择', '{{values.draft}}'), send('跳过', '跳过'), send('其他', '{{values.draft.other}}'),
      { kind: 'emit', label: '带详情', event: 'choose', value: { value: '默认', detail: ['前缀 {{ values.draft }}'] } },
    ) });
    const caller = entry('app', 'home', { inline: stack(field('target'),
      reference('panel', { on: { choose: { field: 'target' } } })) });
    await render(mobile, caller, { ...panel, missingComponents: ['picker'] });
    const blocked = (label: string) => [...container.querySelectorAll('button')].find(b => b.textContent === label)!.disabled;
    expect(blocked('选择')).toBe(true);
    expect(blocked('带详情')).toBe(true);
    await click('跳过');
    expect(input('target').value).toBe('跳过');
    edit(input('draft.other'), '其他值');
    await click('其他');
    expect(input('target').value).toBe('其他值');
    await update(caller, { ...panel, components: [{ ...link('picker', 'library'), required: true }] }, source);
    expect(blocked('选择')).toBe(false);
    await click('带详情');
    expect(input('target').value).toBe('默认');
  });

  it('outlet 备用引用只阻止当前实例；有替换内容的相邻实例不受影响', async () => {
    const panel = component('app', 'panel', { events, view: stack(field('draft'),
      { kind: 'outlet', id: 'details', fallback: selector('备用', 'draft') }, send('确定', '{{values.draft}}')) });
    const caller = entry('app', 'home', { inline: stack(reference('panel'),
      reference('panel', { slots: { details: text('已有内容') } })) });
    await render(mobile, caller, { ...panel, missingComponents: ['picker'] });
    expect(container.textContent?.match(/连接必需组件/g)).toHaveLength(1);
    expect([...container.querySelectorAll('button')].filter(b => b.textContent === '确定').map(b => b.disabled))
      .toEqual([true, false]);
  });

  it('初始无效参数恢复后按实际容器宽度选布局，重新挂载后仍能测宽', async () => {
    const panel = component('app', 'panel', {
      parameters: { type: 'object', properties: { title: { type: 'string', minLength: 1 } } },
      view: text('宽布局'), narrow: text('窄布局'),
    });
    const caller = entry('app', 'home', { inline: stack(field('query'),
      reference('panel', { props: { title: '{{values.query}}' }, fallback: text('请输入文字') })) });
    await render(mobile, caller, panel);
    expect(container.textContent).toContain('请输入文字');
    edit(input('query'), '标题');
    act(() => resize(mobile ? 480 : 479));
    expect(container.textContent).toContain(mobile ? '宽布局' : '窄布局');
    edit(input('query'), '');
    expect(container.textContent).toContain('请输入文字');
    resize = vi.fn();
    edit(input('query'), '第二次');
    act(() => resize(mobile ? 479 : 480));
    expect(container.textContent).toContain(mobile ? '窄布局' : '宽布局');
  });

  it('重复实例独立，提交只带本表单。选择令牌更改后仅释放受影响的组件，未授权不改投同名组件', async () => {
    const own = component('app', 'picker', { view: text('本地同名') });
    const other = component('other', 'picker', { view: text('其他提供方') });
    const caller = { ...entry('app', 'home', { inline: stack(field('target'), selector('北区'), selector('南区'),
      reference('picker'), action) }), components: [link('picker', 'library')] };
    await render(mobile, caller, own, source, other);
    expect(container.textContent).toContain('本地同名');
    edit(input('name'), '数据库');
    edit(input('name', 1), '开发机');
    await click('选中 南区');
    expect(input('target').value).toBe('开发机');
    await click('选中 北区');
    expect(input('target').value).toBe('数据库');
    await click('提交');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
      input: JSON.stringify({ context: {}, values: { target: '数据库' } }),
    }));
    await update(caller, own, source);
    expect(input('name').value).toBe('数据库');
    await update({ ...caller, components: [link('picker', 'library', 's2')] }, own, source);
    expect(input('target').value).toBe('数据库');
    expect(input('name').value).toBe('');
    expect(container.textContent).toContain('私有操作结果');
    await update({ ...caller, components: [] }, own, source, other);
    expect(input('name')).toBeUndefined();
    expect(container.textContent?.match(/选择器已断开/g)).toHaveLength(2);
    expect(container.textContent).not.toContain('其他提供方');
    await update(caller, own, { ...source, revision: 'r2' });
    expect(input('name')).toBeUndefined();
    await update(caller, own, source);
    expect(input('name').value).toBe('');
  });

  it('定义内引用按自己的选择解析，局部替换按调用者解析。子表单先收事件再显式向外传值', async () => {
    const panel = { ...component('panels', 'panel', { events, view: stack(
      field('draft'), selector('{{props.city}}', 'draft'),
      { kind: 'outlet', id: 'heading', fallback: text('内置标题') },
      { kind: 'outlet', id: 'footer', fallback: text('本地预览 {{values.draft}}') },
      send('确认选择', '{{values.draft}}'),
    ) }), components: [link('picker', 'library')] };
    const caller = { ...entry('app', 'home', { inline: stack(field('target'), field('query'),
      reference('panel', { version: '^1', props: { city: '{{values.query}}' }, on: { choose: { field: 'target' } },
        slots: { heading: stack(reference('tag'), text('来自调用者 {{values.query}}')) } })) }),
      components: [link('panel', 'panels')] };
    const tag = component('app', 'tag', { view: text('本包标签') });
    await render(mobile, caller, panel, source, tag, component('panels', 'tag', { view: text('错误来源') }));
    edit(input('query'), '西区');
    expect(container.textContent).toContain('本包标签来自调用者 西区');
    expect(container.textContent).not.toContain('错误来源');
    expect(container.textContent).not.toContain('内置标题');
    edit(input('name'), '测试机');
    await click('选中 西区');
    expect(input('target').value).toBe('');
    expect(container.textContent).toContain('本地预览 测试机');
    await click('确认选择');
    expect(input('target').value).toBe('测试机');
    await update(caller, { ...panel, components: [] }, source, tag);
    expect(container.textContent).toContain('选择器已断开');
    expect(input('draft').value).toBe('测试机');
  });

  it('按容器而非平台切换布局，保留兼容输入并使用各端原生 Picker、开关和修改事件', async () => {
    const select: UiNode = { kind: 'select', id: 'mode', label: '模式', options: ['开发', '正式'], emit: 'choose' };
    const toggle: UiNode = { kind: 'toggle', id: 'flag', label: '显示延迟', emit: 'flag' };
    const name: UiNode = { kind: 'input', id: 'note', label: '备注', emit: 'note' };
    const panel = component('app', 'panel', {
      events: { ...events, note: events.choose, flag: { type: 'object', properties: { value: { type: 'boolean' } } } },
      view: stack(text('宽面板'), name, select, toggle), narrow: stack(text('紧凑面板'), name, select, toggle),
    });
    const caller = entry('app', 'home', { inline: stack(field('result'), field('memo'),
      { kind: 'toggle', label: '收到开关', id: 'checked' }, reference('panel', { on: {
        choose: { field: 'result' }, flag: { field: 'checked' }, note: { field: 'memo' },
      } })) });
    await render(mobile, caller, panel);
    act(() => resize(479));
    expect(container.textContent).toContain('紧凑面板');
    edit(input('备注'), '本地备注');
    expect(input('memo').value).toBe('本地备注');
    act(() => resize(0));
    expect(container.textContent).toContain('紧凑面板');
    act(() => resize(480));
    expect(container.textContent).toContain('宽面板');
    expect(input('备注').value).toBe('本地备注');
    await click('显示延迟');
    expect(container.querySelector('[aria-label="收到开关"]')?.getAttribute('aria-checked')).toBe('true');
    await click(mobile ? '模式（当前开发）' : '模式');
    act(() => {
      if (mobile) document.querySelectorAll<HTMLButtonElement>('[role=radio]')[1].click();
      else document.querySelectorAll('[role=option]')[1].dispatchEvent(new Event('pointerdown', { bubbles: true }));
    });
    expect(input('result').value).toBe('正式');
    expect(invoke.mock.calls.every(([cmd]) => cmd === 'plugin_ui_list')).toBe(true);
  });

  it('单行位置把自定义渲染收成按钮，点开才启动，撤销后连同弹层释放', async () => {
    const custom = component('app', 'canvas', { web: { html: '<p>绘制</p>' } });
    const toolbar = entry('app', 'toolbar', { slot: 'app.status', inline: reference('canvas') });
    await render(mobile, toolbar, custom);
    expect(web).not.toHaveBeenCalled();
    await act(async () => {
      await click('canvas · app');
      if (mobile) await import('@/mobile/ui/MobileSheet');
    });
    expect(document.body.textContent).toContain('隔离画布');
    await update(toolbar);
    expect(document.body.textContent).not.toContain('隔离画布');
    expect(container.textContent).toContain('组件不可用');
  });

  it('调用方状态只在原生图表和列表显示，不进入模板、表单、事件、脚本和回填，也不借用其他数据来源', async () => {
    const chart = component('charts', 'graph', { events, view: stack(
      { kind: 'chart', label: '走势', variant: 'bar', path: '/points' },
      { kind: 'list', label: '明细', path: '/rows' },
      { kind: 'list', label: '固定数据', data: ['固定'] },
      { kind: 'list', label: '禁止回填', field: 'target', path: '/rows' },
      text('组件结果：{{result.rows.0}}'), send('返回', '{{props.description}}'), reference('custom'),
    ) });
    const custom = component('charts', 'custom', { web: { html: '<p>绘制</p>' } });
    const caller = { ...entry('app', 'home', { inline: stack(field('target'), action,
      reference('graph', { version: '^1', props: { description: '手动选择' }, store: 'stats', path: '/section',
        on: { choose: { field: 'target' } } })) }), components: [link('graph', 'charts')] };
    await render(mobile, caller, chart, custom);
    expect(invoke).toHaveBeenCalledWith('plugin_ui_store', { id: 'app', revision: 'r1', contributionId: 'home', key: 'stats' });
    expect(container.querySelector('svg[role=img]')?.getAttribute('aria-label')).toContain('最大 7');
    expect(container.textContent?.match(/仅展示/g)).toHaveLength(1);
    expect(container.textContent).not.toContain('未授权给组件的其他数据');
    expect(container.querySelector('[aria-label^="填入"]')).toBeNull();
    expect(web.mock.lastCall?.[0].params).toEqual({});
    await click('返回');
    expect(input('target').value).toBe('手动选择');
    await click('提交');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
      input: JSON.stringify({ context: {}, values: { target: '手动选择' } }),
    }));
    invoke.mockResolvedValueOnce({ key: 'stats', version: 'v2', exists: true, value: { section: { rows: ['已更新'] } } });
    await act(async () => { refreshStore(); });
    expect(container.textContent).toContain('已更新');
    expect(container.textContent).not.toContain('仅展示');
    await update(caller, custom);
    expect(container.textContent).not.toContain('已更新');
    expect(container.textContent).toContain('组件不可用');
  });
});

it('隔离脚本只接收显式参数，阻止原文、结果、共享输入和越权操作；无效参数局部回退，旧回包不能写入', async () => {
  const custom = component('library', 'custom', { web: { html: '<p>展示</p>' }, events,
    parameters: { type: 'object', required: ['shown'], properties: { shown: { type: 'string' } } } });
  const caller = { ...entry('app', 'detail', { slot: 'agent.message.body', mode: 'wrap', inline: stack(
    { kind: 'content' }, { kind: 'source' }, field('target'), field('normal'),
    { kind: 'input', id: 'shared', label: '共享值', shared: 'shared' },
    { kind: 'host', operation: 'chat.read', label: '读取', field: 'body' }, field('body'), action,
    { kind: 'list', label: '回执', field: 'fromresult' }, field('fromresult'),
    ...['body', 'shared', 'fromresult', 'normal'].map((id) => reference('custom', { version: '^1',
      props: { shown: `{{values.${id}}}` }, on: { choose: { field: 'target' } }, fallback: text('未传递 ' + id) })),
    reference('custom', { version: '^1', props: { shown: false }, fallback: stack(text('类型错误'), action) }),
    reference('illegal'),
  ) }), components: [link('custom', 'library')] };
  const illegal = component('app', 'illegal', { view: stack(action, { kind: 'source' }, { kind: 'content' },
    { kind: 'state', signal: 'theme' }, { kind: 'open', label: '打开父页面' },
    { kind: 'host', operation: 'chat.read', label: '窃取' }, text('上下文[{{context.role}}]')) });
  await render(false, caller, custom, illegal);
  edit(input('normal'), '主动填写');
  await click('提交');
  expect(container.textContent).toContain('未传递 body未传递 shared未传递 fromresult');
  expect(container.textContent).toContain('类型错误');
  expect(container.textContent).toContain('上下文[]');
  expect(container.textContent).not.toContain('窃取');
  expect(container.textContent).not.toContain('打开父页面');
  expect(container.textContent?.match(/提交/g)).toHaveLength(1);
  expect(container.textContent?.match(/原消息/g)).toHaveLength(1);
  expect(container.textContent?.match(/隔离画布/g)).toHaveLength(1);
  const { params, onEmit } = web.mock.lastCall![0];
  expect(params).toEqual({ shown: '主动填写' });
  expect(web.mock.calls.every(([args]) => JSON.stringify(args.params) === '{"shown":""}' ||
    JSON.stringify(args.params) === '{"shown":"主动填写"}')).toBe(true);
  act(() => onEmit('choose', { value: true }));
  expect(input('target').value).toBe('');
  expect(container.querySelector('[role=alert]')?.textContent).toContain('不符');
  act(() => onEmit('choose', { value: '确认值' }));
  expect(input('target').value).toBe('确认值');
  expect(container.textContent).toContain('输入已修改');
  let finish!: (entries: UiRegistration[]) => void;
  invoke.mockReturnValueOnce(new Promise<UiRegistration[]>((resolve) => { finish = resolve; }));
  await act(async () => { publishPluginList([]); });
  act(() => onEmit('choose', { value: '正在刷新时不能写入' }));
  expect(input('target').value).toBe('确认值');
  await act(async () => { finish([{ ...caller, components: [link('custom', 'library', 's2')] }, custom, illegal]); });
  act(() => onEmit('choose', { value: '撤权前的过期回包' }));
  expect(input('target').value).toBe('确认值');
});

it('单个子组件渲染错误启用局部备用内容，页面及相邻实例可继续使用', async () => {
  const broken = component('app', 'broken', { web: { html: '<p>测试</p>' } });
  const caller = { ...entry('app', 'home', { inline: stack(field('target'),
    reference('broken', { fallback: text('暂时无法展示图表') }), selector('主区')) }),
    components: [link('picker', 'library')] };
  web.mockImplementation(() => { throw new Error('模拟渲染失败'); });
  const report = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    await render(false, caller, broken, source);
    expect(container.textContent).toContain('暂时无法展示图表');
    edit(input('name'), '编辑仍可用');
    await click('选中 主区');
    expect(input('target').value).toBe('编辑仍可用');
  } finally {
    report.mockRestore();
  }
});

it('已打开页面按最新连接重绘组件，刷新时保留父表单和邻近的发布频道', async () => {
  const consumer = { ...entry('app', 'panel', { slot: 'app.workspace', view: stack(field('note'), selector('主区', 'note')) }),
    components: [link('picker', 'library')] };
  const publisher = entry('app', 'publisher', { inline: stack(
    { kind: 'button', label: '公布', action: 'publish', publish: 'news' }, { kind: 'list', label: '频道', channel: 'news' },
  ) });
  await render(false, consumer, source, publisher);
  await click('公布');
  await act(async () => { await click('panel'); await import('./DesktopPluginShell'); });
  edit(input('note'), '保留输入');
  expect(input('name')).toBeTruthy();
  await update({ ...consumer, components: [] }, source, publisher);
  expect(input('name')).toBeUndefined();
  expect(input('note').value).toBe('保留输入');
  expect(document.body.textContent).toContain('选择器已断开');
  expect(container.querySelector('ul[aria-label=频道]')?.textContent).toContain('私有操作结果');
  await update(consumer, source, publisher);
  expect(input('name')).toBeTruthy();
  expect(input('note').value).toBe('保留输入');
});
