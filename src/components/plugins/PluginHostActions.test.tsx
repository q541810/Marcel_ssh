// @vitest-environment jsdom
import { act, useContext, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { publishPluginList } from '@/lib/localPlugins';
import { hostOperationLabels as labels, type HostOperation, type HostRequest, type PluginHost } from '@/lib/pluginHost';
import type { UiContribution, UiNode, UiRegistration } from '@/lib/pluginUi';
import { PluginUiProvider } from './PluginUiProvider';
import { PluginSlot } from './PluginSlot';
import { HostPrompts, usePluginEntries } from './pluginUiRuntime';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));

const field: UiNode = { kind: 'input', id: 'body', label: '正文', initial: '尚未读取' };
const submit: UiNode = { kind: 'button', action: 'format', label: '润色', input: '{{values.body}}' };
const stack = (...children: UiNode[]): UiNode => ({ kind: 'stack', children });
const action = (operation: HostOperation, input?: string, field?: string): UiNode =>
  ({ kind: 'host', operation, label: labels[operation], input, field });
function item(props: Partial<UiContribution>, hostOperations: HostOperation[] = []): UiRegistration {
  return {
    pluginId: 'org.demo', pluginName: '写作助手', revision: 'v1', hostOperations,
    contribution: { slot: 'agent.input.left', label: '便笺', id: 'note', ...props },
  };
}

let root: Root;
let container: HTMLDivElement;
let registry: UiRegistration[];
let owner: AbortController;
let host: PluginHost;
let mobile: boolean;
let draft: string;
const read = vi.fn(() => draft);
const replace = vi.fn(({ input }: HostRequest) => { draft = input; return '已替换'; });

beforeEach(() => {
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
  mobile = false;
  draft = '早上好';
  owner = new AbortController();
  host = {
    key: 'private-key', signal: owner.signal,
    target: (operation) => operation === 'draft.read' ? '会话甲 · 草稿' : '会话甲',
    guard: () => {
      const original = draft;
      return () => { if (original !== draft) throw new Error('草稿已经变化'); };
    },
    preview: (operation) => operation === 'draft.read' ? draft : undefined,
    actions: { 'draft.read': read, 'draft.replace': replace },
  };
  registry = [item({
    view: stack(field, action('draft.read', '伪造的内容', 'body'), submit, { kind: 'output' },
      action('draft.replace', '{{output}}')),
  }, ['draft.read', 'draft.replace'])];
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  invoke.mockReset().mockImplementation(async (cmd) => {
    if (cmd === 'plugin_ui_list') return registry;
    if (cmd === 'plugin_ui_check_host') return;
    if (cmd === 'plugin_ui_grant_once') return 'native-only';
    if (cmd === 'plugin_ui_release') return;
    if (cmd === 'plugin_ui_run') return { output: '新稿' };
    throw new Error('未知调用 ' + cmd);
  });
});

afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
  resetBackHandlers();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

async function render(children: ReactNode = <PluginSlot name="agent.input.left" host={host} />) {
  await act(async () => {
    root.render(<PluginUiProvider mobile={mobile}>{children}</PluginUiProvider>);
    if (mobile) await Promise.all([import('@/mobile/MobilePluginShell'), import('@/mobile/ui/MobileSheet')]);
    else await import('./DesktopPluginShell');
  });
}

function find(text: string, scope: ParentNode = document.body) {
  const button = Array.from(scope.querySelectorAll('button')).find((b) => b.textContent?.trim() === text);
  if (!button) throw new Error('未找到按钮 ' + text);
  return button;
}
async function click(text: string, scope?: ParentNode) {
  await act(async () => { find(text, scope).click(); });
}
const prompt = () => document.querySelector<HTMLElement>('[data-plugin-host-prompt]')!;
function finishClose() {
  const dialog = prompt()?.querySelector('[role=dialog]');
  if (dialog) act(() => { dialog.dispatchEvent(new Event('animationend', { bubbles: true })); });
}
function edit(value: string) {
  const input = document.querySelector('input')!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe.each([false, true])('插件宿主原生交互 · mobile=%s', (isMobile) => {
  beforeEach(() => { mobile = isMobile; });

  it('未长期授权时可以按会话授权和单项撤销，敏感内容仍每次核对，不把临时票给插件', async () => {
    registry = [{ ...item({ view: stack(field, action('draft.read', '', 'body'), submit) }),
      requestableOperations: ['draft.read'] }];
    host.scopeId = 'one';
    await render();
    await click('便笺');
    await click('读取当前草稿');
    await click('取消', prompt());
    finishClose();
    expect(read).not.toHaveBeenCalled();
    expect(invoke).toHaveBeenCalledTimes(1);
    await click('读取当前草稿');
    await click('本次会话允许', prompt());
    finishClose();
    expect(invoke).toHaveBeenCalledWith('plugin_ui_grant_once', {
      id: 'org.demo', revision: 'v1', entry: 'note', operation: 'draft.read', scope: 'one',
    });
    expect(invoke).toHaveBeenCalledWith('plugin_ui_release', { permit: 'native-only' });
    expect(read).toHaveBeenCalledOnce();
    await click('润色');
    const args = invoke.mock.calls.find(([cmd]) => cmd === 'plugin_ui_run')?.[1];
    expect(args?.input).toBe(draft);
    expect(JSON.stringify(args)).not.toContain('native-only');
    draft = '晚安';
    await click('读取当前草稿');
    expect(read).toHaveBeenCalledOnce();
    expect(prompt().textContent).toContain(draft);
    expect(prompt().textContent).not.toContain('本次会话允许');
    await click('取消', prompt());
    finishClose();
    await click('撤销临时授权');
    await click('读取当前草稿');
    expect(prompt().textContent).toContain('本次会话允许');
    await click('允许一次', prompt());
    finishClose();
    expect(read).toHaveBeenCalledTimes(2);
    expect(document.body.textContent).not.toContain('撤销临时授权');
  });

  it('同一次会话内复用低风险操作的许可，换会话后重新询问', async () => {
    const status = vi.fn(() => '进行中');
    host.actions['task.status'] = status;
    registry = [{ ...item({ inline: action('task.status') }), requestableOperations: ['task.status'] }];
    await render();
    await click('查看当前任务进度');
    await click('本次会话允许', prompt());
    finishClose();
    await click('查看当前任务进度');
    expect(prompt()).toBeNull();
    expect(status).toHaveBeenCalledTimes(2);
    act(() => owner.abort());
    host = { ...host, signal: new AbortController().signal };
    await render();
    await click('查看当前任务进度');
    expect(prompt().textContent).toContain('本次会话允许');
    expect(status).toHaveBeenCalledTimes(2);
  });

  it('读取草稿经本人确认后写入表单，另一次点击才交给 WASM；替换前展示准确内容', async () => {
    await render();
    await click('便笺');
    expect(invoke.mock.calls).toEqual([['plugin_ui_list']]);
    expect(find('替换当前草稿').disabled).toBe(true);
    await click('读取当前草稿');
    expect(read).not.toHaveBeenCalled();
    expect(prompt().textContent).toContain('org.demo');
    expect(prompt().textContent).toContain('会话甲 · 草稿');
    expect(prompt().textContent).toContain('早上好');
    expect(prompt().textContent).not.toContain('伪造');
    await click('允许一次', prompt());
    finishClose();
    expect(invoke.mock.calls[1]).toEqual(['plugin_ui_check_host', {
      id: 'org.demo', entry: 'note', operation: 'draft.read', revision: 'v1',
    }]);
    expect(document.querySelector('input')?.value).toBe('早上好');
    expect(invoke).toHaveBeenCalledTimes(2);
    await click('润色');
    expect(invoke).toHaveBeenCalledWith('plugin_ui_run', expect.objectContaining({ input: '早上好' }));
    await click('替换当前草稿');
    expect(replace).not.toHaveBeenCalled();
    expect(prompt().querySelector('pre')?.textContent).toBe('新稿');
    await click('允许一次', prompt());
    finishClose();
    expect(draft).toBe('新稿');
    expect(document.body.textContent).toContain('已替换');
    expect(document.body.textContent).not.toContain('private-key');
    expect(find('替换当前草稿').disabled).toBe(true);
    await click('替换当前草稿');
    expect(prompt()).toBeNull();
    expect(replace).toHaveBeenCalledOnce();
    await click('润色');
    expect(find('替换当前草稿').disabled).toBe(false);
  });

  it('返回只收起确认层，保留原表单；输入修改后不能再提交旧结果', async () => {
    await render();
    await click('便笺');
    edit('保留这段文字');
    await click('润色');
    await click('替换当前草稿');
    await act(async () => {
      if (isMobile) expect(window.__marcelHandleBack?.()).toBe(true);
      else document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });
    finishClose();
    expect(prompt()).toBeNull();
    expect(document.querySelector('input')?.value).toBe('保留这段文字');
    expect(replace).not.toHaveBeenCalled();
    expect(invoke.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_ui_list', 'plugin_ui_run']);
    edit('刚修改');
    expect(find('替换当前草稿').disabled).toBe(true);
    expect(document.body.textContent).toContain('请先重新运行');
  });

  it('草稿在确认期间变化时禁止覆盖，重试时在执行前重新校验并正确显示后端错误', async () => {
    await render();
    await click('便笺');
    await click('润色');
    await click('替换当前草稿');
    draft = '其他来源输入';
    await click('允许一次', prompt());
    finishClose();
    expect(document.body.textContent).toContain('草稿已经变化');
    expect(replace).not.toHaveBeenCalled();
    await click('替换当前草稿');
    invoke.mockRejectedValueOnce({ kind: 'Denied', message: '本机授权已撤销' });
    await click('允许一次', prompt());
    finishClose();
    expect(document.body.textContent).toContain('本机授权已撤销');
    expect(replace).not.toHaveBeenCalled();
    expect(draft).toBe('其他来源输入');
  });

  it('另一入口改动共享选项时，中止旧结果的写入并保留本表单的私有草稿', async () => {
    const toggle: UiNode = { kind: 'toggle', id: 'active', label: '启用', shared: 'compact' };
    registry = [
      item({ inline: stack(toggle, field, action('draft.read', '', 'body'),
        submit, action('draft.replace', '{{output}}')) }, ['draft.read', 'draft.replace']),
      item({ id: 'other', slot: 'agent.input.right', inline: stack(
        { ...toggle, id: 'compact', label: '紧凑' },
        { kind: 'button', label: '提交选项', action: 'choose' },
      ) }),
    ];
    await render(<><PluginSlot name="agent.input.left" host={host} />
      <PluginSlot name="agent.input.right" host={host} /></>);
    await click('读取当前草稿');
    await click('允许一次', prompt());
    finishClose();
    await click('润色');
    await click('替换当前草稿');
    expect(prompt().querySelector('pre')?.textContent).toBe('新稿');
    const other = container.querySelector<HTMLButtonElement>('[aria-label="紧凑"]')!;
    await act(async () => other.click());
    await click('允许一次', prompt());
    finishClose();
    expect(replace).not.toHaveBeenCalled();
    expect(container.textContent).toContain('联动选项已更改');
    expect(container.querySelector('input')?.value).toBe('早上好');
    expect(find('替换当前草稿').disabled).toBe(true);
    await click('提交选项');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
      input: JSON.stringify({ context: {}, values: { compact: true } }),
    }));
    await click('润色');
    expect(find('替换当前草稿').disabled).toBe(false);
  });

  it('菜单只传回所选值，拒绝选项里伪装的操作，应用内通知不清空结果', async () => {
    registry = [item({ inline: stack(
      action('ui.menu', '[{"label":"简体中文","value":"zh-CN"},"English"]'),
      action('ui.notify', '已选 {{output}}'), { kind: 'output' },
    ) }, ['ui.menu', 'ui.notify'])];
    await render();
    await click('显示选项菜单');
    expect(invoke).toHaveBeenCalledTimes(1);
    await click('简体中文', prompt());
    finishClose();
    expect(container.textContent).toContain('zh-CN');
    await click('显示应用内通知');
    expect(container.textContent).toContain('已选 zh-CN');
    expect(invoke.mock.calls.map(([cmd]) => cmd)).toEqual(['plugin_ui_list', 'plugin_ui_check_host', 'plugin_ui_check_host']);
  });
});

describe('宿主操作的身份边界与取消', () => {
  it.each([
    ['ui.notify', '显示应用内通知', '更新完成', '通知会标注来源插件'],
    ['ui.open', '打开本插件页面', 'tools', '页面标识'],
  ] as const)('可选 %s 先展示真实内容或目标，取消不签发授权', async (operation, label, input, hint) => {
    registry = [{ ...item({ inline: action(operation, input) }), requestableOperations: [operation] }];
    await render();
    await click(label);
    expect(prompt().textContent).toContain(hint);
    expect(prompt().textContent).toContain(input);
    await click('取消', prompt());
    finishClose();
    expect(invoke.mock.calls.map(([name]) => name)).toEqual(['plugin_ui_list']);
  });

  it('旧版没有操作授权，跨插件子位置也不能继承父页面的宿主句柄', async () => {
    registry = [
      item({ inline: stack(action('draft.read'), { kind: 'slot', id: 'tools' }) }),
      { ...item({ slot: 'plugin:org.demo:tools', inline: action('draft.read') }, ['draft.read']), pluginId: 'other' },
    ];
    await render();
    const buttons = Array.from(container.querySelectorAll('button'));
    expect(buttons).toHaveLength(2);
    expect(buttons.every((btn) => btn.disabled)).toBe(true);
    expect(container.textContent).toContain('请在本机插件中授权');
    expect(container.textContent).toContain('当前位置不可用');
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it('发布者不能借 ui.open 传递自己的目标或跳到另一个插件、子入口', async () => {
    registry = [
      item({ inline: action('ui.open', 'tools') }, ['ui.open']),
      { ...item({ id: 'tools', view: field }), pluginId: 'other' },
      item({ id: 'tools', slot: 'plugin:other:hidden', view: field }),
    ];
    await render();
    await click('打开本插件页面');
    expect(container.textContent).toContain('页面不可用');
    expect(document.querySelector('input')).toBeNull();
    registry = [
      { ...registry[0], revision: 'v2' },
      { ...item({ id: 'tools', slot: 'agent.input.right', view: action('draft.read') }, ['draft.read']), revision: 'v2' },
    ];
    await act(async () => publishPluginList([]));
    await click('打开本插件页面');
    expect(find('读取当前草稿').disabled).toBe(true);
  });

  it('即使传递了草稿目标与同名权限，工作台也不能读取对话草稿', async () => {
    registry = [item({ slot: 'app.workspace', view: action('draft.read') }, ['draft.read'])];
    await render(<PluginSlot name="app.workspace" host={host} />);
    await click('便笺');
    expect(find('读取当前草稿').disabled).toBe(true);
    expect(document.body.textContent).toContain('当前位置不可用');
    expect(invoke.mock.calls).toEqual([['plugin_ui_list']]);
  });

  it('菜单卸载后由源目标信号管寿命；同一路径新会话不沿用表单或待确认操作', async () => {
    function Menu() {
      const [entry] = usePluginEntries('agent.input.left', undefined, undefined, host);
      return <button onClick={entry?.open}>文件菜单</button>;
    }
    await render(<Menu />);
    await click('文件菜单');
    await render(null);
    edit('上一台机器');
    await click('读取当前草稿');
    expect(prompt()).toBeTruthy();
    const old = owner;
    owner = new AbortController();
    host = { ...host, signal: owner.signal };
    act(() => old.abort());
    finishClose();
    await render(<Menu />);
    await click('文件菜单');
    expect(document.querySelector('input')?.value).toBe('尚未读取');
    expect(read).not.toHaveBeenCalled();
  });

  it('等待复核时关闭页面或停用插件不会触发动作，也不会泄漏迟到回复', async () => {
    let approve!: () => void;
    await render();
    await click('便笺');
    await click('读取当前草稿');
    invoke.mockReturnValueOnce(new Promise<void>((resolve) => { approve = resolve; }));
    await click('允许一次', prompt());
    finishClose();
    registry = [];
    await act(async () => publishPluginList([]));
    await act(async () => approve());
    expect(read).not.toHaveBeenCalled();
    expect(document.body.textContent).not.toContain('早上好');
  });

  it('用户可以中断实际宿主调用，取消信号到达执行方，旧结果不可写回', async () => {
    let finish!: (value: string) => void;
    let signal!: AbortSignal;
    host.actions['draft.read'] = (request) => {
      signal = request.signal;
      return new Promise<string>((done) => { finish = done; });
    };
    await render();
    await click('便笺');
    await click('读取当前草稿');
    await click('允许一次', prompt());
    finishClose();
    expect(signal.aborted).toBe(false);
    await click('取消');
    expect(signal.aborted).toBe(true);
    await act(async () => finish('不能显示'));
    expect(document.querySelector('input')?.value).toBe('尚未读取');
    expect(document.body.textContent).toContain('已取消');
  });

  it('先固定记忆服务再审批，展示实际提供方，处理完成只把受复核的结果填回输入框', async () => {
    registry = [item({ inline: stack(field, action('memory.search', '查询词', 'body')) }, ['memory.search'])];
    const perform = vi.fn(async () => '工作日的值班安排');
    const fallback = vi.fn(() => '不允许自动切换');
    host.actions['memory.search'] = fallback;
    const prepare = vi.fn(async () => ({ target: '记忆服务甲', perform }));
    host.prepare = prepare;
    await render();
    await click('查询记忆');
    expect(prepare).toHaveBeenCalledWith('memory.search', expect.any(AbortSignal), expect.objectContaining({
      pluginId: 'org.demo', revision: 'v1',
    }), undefined, '查询词');
    expect(prompt().textContent).toContain('会话甲 · 记忆服务甲');
    expect(prompt().querySelector('pre')?.textContent).toBe('查询词');
    expect(perform).not.toHaveBeenCalled();
    await click('允许一次', prompt());
    finishClose();
    expect(perform).toHaveBeenCalledOnce();
    expect(fallback).not.toHaveBeenCalled();
    expect(container.querySelector('input')?.value).toBe('工作日的值班安排');
    expect(invoke.mock.calls.map(([id]) => id))
      .toEqual(['plugin_ui_list', 'plugin_ui_check_host', 'plugin_ui_check_host']);
  });

  it('异步准备中撤换目标，不展示迟到的确认，也不复用原表单', async () => {
    let ready!: () => void;
    host.prepare = () => new Promise((resolve) => { ready = () => resolve(undefined); });
    registry = [item({ inline: stack(field, action('draft.read', undefined, 'body')) }, ['draft.read'])];
    await render();
    edit('临时内容');
    await click('读取当前草稿');
    host = { ...host, key: 'session-2' };
    await render();
    await act(async () => ready());
    expect(prompt()).toBeNull();
    expect(read).not.toHaveBeenCalled();
    expect(container.querySelector('input')?.value).toBe('尚未读取');
  });

  it('菜单无法向其他宿主操作转发指令，格式错误会给出可恢复的提示', async () => {
    registry = [item({ inline: action('ui.menu', '[{"label":"危险","action":"chat.send"}]') }, ['ui.menu'])];
    await render();
    await click('显示选项菜单');
    expect(prompt()).toBeNull();
    expect(document.body.textContent).toContain('菜单需要非空选项列表');
    expect(find('显示选项菜单').disabled).toBe(false);
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it('终端编辑器只把本次确认的内容交给宿主，重复点击不重复提交', async () => {
    const accepted = vi.fn();
    function Editor() {
      const api = useContext(HostPrompts);
      return <button onClick={() => api?.ask({
        operation: 'terminal.insert', input: 'pwd', target: '主机甲', entry: registry[0],
      }, owner.signal).then(accepted)}>准备</button>;
    }
    await render(<Editor />);
    await click('准备');
    const input = prompt().querySelector('textarea')!;
    expect(input.value).toBe('pwd');
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, 'ls');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const copy = find('复制命令', prompt());
    await act(async () => { copy.click(); copy.click(); });
    expect(accepted).toHaveBeenCalledOnce();
    expect(accepted).toHaveBeenCalledWith('ls');
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it('终端审核显示命令与实际风险理由，不能被插件文案取代', async () => {
    const accepted = vi.fn();
    function Terminal() {
      const api = useContext(HostPrompts);
      return <button onClick={() => api?.ask({
        operation: 'terminal.execute', input: 'hostname', reason: '此命令需要确认', target: '主机乙', entry: registry[0],
      }, owner.signal).then(accepted)}>执行</button>;
    }
    await render(<Terminal />);
    await click('执行');
    expect(prompt().textContent).toContain('此命令需要确认');
    expect(prompt().textContent).toContain('远端进程可能继续运行');
    expect(prompt().textContent).toContain('主机乙');
    expect(prompt().querySelector('pre')?.textContent).toBe('hostname');
    await click('确认执行', prompt());
    expect(accepted).toHaveBeenCalledWith('');
  });
});
