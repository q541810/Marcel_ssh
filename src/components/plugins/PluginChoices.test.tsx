// @vitest-environment jsdom
import { act, StrictMode, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AgentInputPlugins } from '@/components/agent/AgentInputPlugins';
import { AgentPluginContext } from '@/components/agent/agentPluginContext';
import { MessageJumpContext } from '@/components/agent/messageJumpContext';
import { PluginMessageCard } from '@/components/agent/PluginMessageCard';
import { resetBackHandlers } from '@/lib/backHandler';
import { publishPluginList } from '@/lib/localPlugins';
import type { PluginHost } from '@/lib/pluginHost';
import type { UiContribution, UiNode, UiRegistration } from '@/lib/pluginUi';
import { PluginUiProvider } from './PluginUiProvider';
import { PluginSlot } from './PluginSlot';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));

const stack = (...children: UiNode[]): UiNode => ({ kind: 'stack', children });
const toggle = (label: string): UiNode => ({ kind: 'toggle', label, id: 'compact', shared: 'tasks.compact' });
const choice = (label: string): UiNode => ({
  kind: 'select', id: 'filter', label, options: ['全部', '进行中'], shared: 'tasks.filter',
});
const display: UiNode = { kind: 'shared', label: '紧凑模式', key: 'tasks.compact' };
const input = (label: string, multiline = false): UiNode =>
  ({ kind: 'input', id: 'query', label, shared: 'tasks.query', multiline });
function item(id: string, slot: string, props: Partial<UiContribution>): UiRegistration {
  return {
    pluginId: 'tasks', pluginName: '离线测试', revision: 'r1',
    contribution: { id, slot, label: id, ...props },
  };
}

let root: Root;
let container: HTMLDivElement;
let registry: UiRegistration[];
const scroll = Element.prototype.scrollIntoView;

beforeEach(() => {
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
  Element.prototype.scrollIntoView = vi.fn();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  invoke.mockReset().mockImplementation(async (cmd) => {
    if (cmd === 'plugin_ui_list') return registry;
    if (cmd === 'plugin_ui_run') return { output: '完成' };
    throw new Error('意外调用 ' + cmd);
  });
});
afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
  resetBackHandlers();
  Element.prototype.scrollIntoView = scroll;
  vi.unstubAllGlobals();
});

async function render(children: ReactNode, mobile = false) {
  await act(async () => {
    root.render(<StrictMode><PluginUiProvider mobile={mobile}>{children}</PluginUiProvider></StrictMode>);
    if (mobile) await Promise.all([import('@/mobile/MobilePluginShell'), import('@/mobile/ui/MobileSelect')]);
    else await import('./DesktopPluginShell');
  });
}

function button(label: string) {
  const button = Array.from(document.querySelectorAll('button')).find((node) =>
    node.getAttribute('aria-label') === label || node.textContent?.trim() === label);
  expect(button, label).toBeDefined();
  return button!;
}
async function click(label: string) {
  await act(async () => button(label).click());
}
const checked = (name: string) => button(name).getAttribute('aria-checked') === 'true';
function type(label: string, value: string) {
  const input = document.querySelector<HTMLInputElement | HTMLTextAreaElement>('[aria-label="' + label + '（同插件共享）"]')!;
  const kind = input instanceof HTMLInputElement ? HTMLInputElement : HTMLTextAreaElement;
  act(() => {
    Object.getOwnPropertyDescriptor(kind.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe.each([false, true])('跨入口共享选项 · mobile=%s', (mobile) => {
  it('状态栏和工作台双向联动，关闭再打开保留选择，重置只还原当前表单的控件', async () => {
    registry = [
      item('workbench', 'app.workspace', { label: '工作台', presentation: 'page', view: stack(
        choice('显示'), toggle('紧凑'), input('查找'), { kind: 'button', action: 'run', label: '查看任务' },
      ) }),
      item('status', 'app.status', { inline: stack(
        { kind: 'shared', label: '筛选', key: 'tasks.filter' }, display, toggle('简洁'),
        { kind: 'shared', key: 'tasks.query', label: '筛选词' }, { kind: 'reset', label: '还原简洁' },
      ) }),
    ];
    await render(<><PluginSlot name="app.status" /><PluginSlot name="app.workspace" /></>, mobile);
    expect(container.textContent).toContain('筛选 全部');
    expect(container.textContent).toContain('筛选词 空');
    expect(container.textContent).toContain('紧凑模式 关闭');
    await click('简洁');
    await click('工作台');
    expect(checked('紧凑')).toBe(true);
    type('查找', '手动搜索');
    expect(container.textContent).toContain('筛选词 手动搜索');
    await click(mobile ? '显示（当前全部）' : '显示');
    await act(async () => {
      if (mobile) document.querySelectorAll<HTMLButtonElement>('[role=radio]')[1].click();
      else document.querySelectorAll('[role=option]')[1].dispatchEvent(new Event('pointerdown', { bubbles: true }));
    });
    expect(container.textContent).toContain('筛选 进行中');
    expect(invoke.mock.calls.every(([cmd]) => cmd === 'plugin_ui_list')).toBe(true);
    await click('查看任务');
    expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
      input: JSON.stringify({ context: {}, values: { filter: '进行中', compact: true, query: '手动搜索' } }),
    }));
    await act(async () => {
      if (mobile) expect(window.__marcelHandleBack?.()).toBe(true);
      else document.querySelector('[data-plugin-ui-shell] [role="dialog"]')!
        .dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });
    const layer = document.querySelector(mobile ? '[data-region="mobile-plugin-shell"]' : '[data-plugin-ui-shell] [role="dialog"]');
    if (layer) act(() => Simulate.animationEnd(layer));
    expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
    await click('还原简洁');
    expect(container.textContent).toContain('紧凑模式 关闭');
    await click('工作台');
    expect(checked('紧凑')).toBe(false);
    expect(button(mobile ? '显示（当前进行中）' : '显示').textContent).toContain('进行中');
    expect(document.querySelector('input')?.value).toBe('手动搜索');
    await click('紧凑');
    expect(checked('简洁')).toBe(true);
  });

  it('切出去再回到原对话时可以恢复手输文本，连接代次改变不能沿用', async () => {
    registry = [
      item('a', 'agent.input.left', { inline: input('关键词', true) }),
      item('b', 'agent.input.right', { inline: input('过滤', true) }),
    ];
    const chat = (choiceScope: string) => {
      const signal = new AbortController().signal;
      const target = { choiceScope, key: 'draft-key', signal, scopeId: 'one', actions: {} };
      return <><PluginSlot name="agent.input.left" host={target} />
        <PluginSlot name="agent.input.right" host={target} /></>;
    };
    await render(chat('server-a/session-one/epoch-1/chat-1'), mobile);
    expect(container.textContent?.match(/同插件共享/g)).toHaveLength(2);
    type('关键词', '第一行\n{{output}}<img>');
    const second = () => container.querySelectorAll('textarea')[1].value;
    expect(second()).toBe('第一行\n{{output}}<img>');
    expect(container.querySelector('img')).toBeNull();
    await render(null, mobile);
    await render(chat('server-a/session-one/epoch-1/chat-1'), mobile);
    expect(second()).toBe('第一行\n{{output}}<img>');
    await render(chat('server-a/session-one/epoch-2/chat-1'), mobile);
    expect(second()).toBe('');
  });

  it('主对话的卡片、不同消息和输入区可以联动，其他对话和历史预览不继承', async () => {
    registry = [
      item('composer', 'agent.input.left', { inline: toggle('输入区') }),
      item('after', 'agent.message.after', { key: 'user', inline: display }),
      { ...item('card', 'agent.card', { key: 'panel', mode: 'replace', inline: toggle('卡片') }),
        cardRenderer: 'local' },
    ];
    const owner = new AbortController();
    const input: PluginHost = { key: 'conversation', signal: owner.signal, scopeId: 'one', actions: {} };
    const message = (id: string) => ({ ...input, key: id });
    function chat(scopeId: string) {
      return (
        <AgentPluginContext.Provider value={{ conversationId: 'one', input, message }}>
          <AgentInputPlugins />
          <MessageJumpContext.Provider value={{ conversationId: scopeId }}>
            <PluginMessageCard card={{ pluginId: 'tasks', type: 'panel', title: '面板',
              text: '原文', renderer: 'local' }} />
            <PluginSlot name="agent.message.after" slotKey="user" host={message('first')} />
            <PluginSlot name="agent.message.after" slotKey="user" host={message('second')} />
          </MessageJumpContext.Provider>
          <section data-other>
            <PluginSlot name="agent.message.after" slotKey="user" host={{ ...input, scopeId: 'two' }} />
          </section>
        </AgentPluginContext.Provider>
      );
    }
    await render(chat('one'), mobile);
    await click('卡片');
    expect(checked('输入区')).toBe(true);
    expect(container.textContent?.match(/紧凑模式 开启/g)).toHaveLength(2);
    expect(container.querySelector('[data-other]')?.textContent).toContain('紧凑模式 关闭');
    await render(chat('readonly'), mobile);
    expect(checked('卡片')).toBe(false);
    await render(chat('one'), mobile);
    expect(checked('卡片')).toBe(true);
    expect(container.textContent).not.toContain('原文');
    expect(invoke.mock.calls.every(([cmd]) => cmd === 'plugin_ui_list')).toBe(true);
  });
});

it('同名键按插件与修订隔离，撤销入口后只读端清空，恢复权限不复活原值', async () => {
  const writer = item('control', 'app.status', { inline: toggle('甲') });
  const reader = item('display', 'settings.inline', { inline: stack(display,
    { kind: 'button', label: '确认', action: 'check' }) });
  const others = [
    { ...item('other', 'app.status', { inline: toggle('乙') }), pluginId: 'another' },
    { ...item('old', 'app.status', { inline: toggle('丙') }), revision: 'r0' },
  ];
  registry = [writer, reader, ...others];
  await render(<><PluginSlot name="app.status" /><PluginSlot name="settings.inline" /></>);
  await click('甲');
  expect(checked('乙')).toBe(false);
  expect(checked('丙')).toBe(false);
  expect(container.textContent).toContain('紧凑模式 开启');
  registry = [writer, reader, ...others, { ...writer, pluginId: 'unrelated' }];
  await act(async () => publishPluginList([]));
  expect(container.textContent).toContain('紧凑模式 开启');
  await click('确认');
  expect(invoke).toHaveBeenLastCalledWith('plugin_ui_run', expect.objectContaining({
    input: '{"context":{},"values":{}}',
  }));
  registry = [reader, ...others];
  await act(async () => publishPluginList([]));
  expect(container.textContent).toContain('紧凑模式 未设置');
  registry = [writer, reader, ...others];
  await act(async () => publishPluginList([]));
  expect(checked('甲')).toBe(false);
  expect(container.textContent).toContain('紧凑模式 关闭');
});

it('终端工具栏与菜单按实际连接代次联动，文件选中目标和窗口另行隔离', async () => {
  const query: UiNode = { kind: 'shared', key: 'tasks.query', label: '关键词' };
  registry = [
    item('terminal', 'terminal.toolbar', { inline: input('终端筛选') }),
    item('tab', 'terminal.tab', { view: query }),
    item('file', 'files.preview', { mode: 'replace', inline: stack(input('文件筛选'), query) }),
    item('window', 'app.status', { inline: input('全局筛选') }),
  ];
  const host = (key: string): PluginHost => ({
    key, actions: {}, signal: new AbortController().signal, scopeId: 'session',
  });
  const folder = host('folder');
  await render(<>
    <PluginSlot name="terminal.toolbar" host={host('session/1')} />
    <section id="terminal-tab"><PluginSlot name="terminal.tab" host={host('session/1')} /></section>
    <section id="reconnected"><PluginSlot name="terminal.tab" host={host('session/2')} /></section>
    <PluginSlot name="files.preview" host={{ ...folder, key: 'file/1' }} />
    <section id="other-file"><PluginSlot name="files.preview" host={{ ...folder, key: 'file/2' }} /></section>
    <PluginSlot name="app.status" />
  </>);
  type('终端筛选', '终端 A');
  type('文件筛选', '文件 A');
  const open = async (name: string) => {
    await act(async () => container.querySelector<HTMLButtonElement>('#' + name + ' button')!.click());
    return document.querySelector('[data-plugin-ui-shell]')?.textContent;
  };
  expect(await open('terminal-tab')).toContain('关键词 终端 A');
  expect(await open('reconnected')).toContain('关键词 空');
  expect(container.querySelector('#other-file')?.textContent).toContain('关键词 空');
  expect(container.querySelector<HTMLInputElement>('[aria-label="全局筛选（同插件共享）"]')?.value).toBe('');
});
