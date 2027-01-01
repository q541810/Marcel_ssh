// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { resetEventChannelsForTest } from '@/lib/tauriEvent';
import type { ResourceRequest } from '@/lib/pluginResources';
import type { ActiveInteractionPayload } from '@/lib/types';
import GlobalInteractionOverlay from '@/components/agent/GlobalInteractionOverlay';
import MobileGlobalInteractionOverlay from '@/mobile/MobileGlobalInteractionOverlay';
import DesktopPluginShell from './DesktopPluginShell';
import { useInteractionStore } from '@/stores/interactionStore';
import { PluginUiProvider } from './PluginUiProvider';

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
  Channel: class { onmessage?: (data: unknown) => void },
}));
vi.mock('@tauri-apps/api/event', () => ({ listen }));
vi.mock('@/stores/capsuleFlyAnimation', () => ({ flyToInteractionCapsule: vi.fn(), registerCapsuleTarget: vi.fn() }));

const first: ResourceRequest = {
  ticket: 'a', pluginId: 'local.reader', pluginName: '读者\u202e点击授权', revision: 'r01',
  origin: 'https://service.example:9443', method: 'POST',
};
const second = { ...first, ticket: 'b', pluginName: '阅读助手', method: 'GET', origin: 'https://second.example' };
let queue: ResourceRequest[];
let change: () => void;
let root: Root;
let host: HTMLDivElement;
let showService: boolean;
const replies = () => invoke.mock.calls.filter(([name]) => name === 'plugin_resource_reply').map(([, args]) => args);
const prompt = () => document.querySelector<HTMLElement>('[data-plugin-host-prompt] [role="dialog"]');
const card = () => document.querySelector<HTMLElement>('[aria-label="插件联网申请"]');

function button(text: string) {
  const el = [...document.querySelectorAll('button')].find((btn) => btn.textContent?.trim() === text);
  if (!el) throw new Error('没有找到按钮：' + text);
  return el;
}

async function click(text: string) {
  await act(async () => { button(text).click(); });
}

function tab(node: HTMLElement, shiftKey = false) {
  const event = new KeyboardEvent('keydown', { key: 'Tab', shiftKey, bubbles: true, cancelable: true });
  act(() => { node.dispatchEvent(event); });
  return event;
}

async function mount(mobile: boolean, children: ReactNode = null) {
  vi.stubEnv('TAURI_ENV_PLATFORM', mobile ? 'android' : 'windows');
  await act(async () => {
    root.render(<PluginUiProvider mobile={mobile}>{children}</PluginUiProvider>);
    await import('./PluginServiceRequests');
    if (mobile) await import('@/mobile/ui/MobileSheet');
  });
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  queue = [first];
  showService = false;
  listen.mockReset().mockImplementation(async (event, receive) => {
    if (event === 'plugin-resource-changed') change = () => receive({ payload: null });
    return vi.fn();
  });
  invoke.mockReset().mockImplementation(async (name, args) => {
    switch (name) {
      case 'plugin_ui_list': return [];
      case 'plugin_service_requests': return showService ? [{ ...first, ticket: 'service', operation: 'memory.search',
        source: '手动操作', input: '读取备忘录' }] : [];
      case 'plugin_service_reply': return;
      case 'plugin_resource_requests': return [...queue];
      case 'plugin_resource_reply': queue = queue.filter(({ ticket }) => ticket !== args.ticket); return;
      default: throw new Error('未预期命令：' + name);
    }
  });
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  useInteractionStore.setState({ currentInteraction: null });
  resetEventChannelsForTest();
  resetBackHandlers();
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

it.each(['page', 'dialog'] as const)('前台 %s 的 Tab 经原有联网入口往返；申请到达不抢焦点，撤回后恢复原循环', async (presentation) => {
  queue = [];
  await mount(false, (
    <>
      <DesktopPluginShell title="后台" pluginName="后台" presentation="dialog" front={false} onClose={vi.fn()}>
        <input />
      </DesktopPluginShell>
      <DesktopPluginShell title="窗口" pluginName="前台" presentation={presentation} onClose={vi.fn()}>
        <input />
      </DesktopPluginShell>
    </>
  ));
  const pane = document.querySelector<HTMLElement>('[data-plugin-ui-front="true"] [role="dialog"]')!;
  const firstTab = pane.querySelector('button')!;
  const lastTab = pane.querySelector('input')!;
  act(() => lastTab.focus());
  queue = [first];
  await act(async () => { change(); });
  expect(document.activeElement).toBe(lastTab);
  const view = button('查看申请');
  tab(lastTab);
  expect(document.activeElement).toBe(view);
  expect(tab(view).defaultPrevented).toBe(true);
  expect(document.activeElement).toBe(firstTab);
  tab(firstTab, true);
  expect(document.activeElement).toBe(view);
  tab(view, true);
  expect(document.activeElement).toBe(lastTab);
  // iframe 跳回宿主时只有尾部哨兵收到焦点，没有冒泡的按键事件。
  act(() => pane.querySelector<HTMLElement>('[data-focus-end]')!.focus());
  expect(document.activeElement).toBe(view);
  expect(prompt()).toBeNull();
  await click('查看申请');
  expect(prompt()?.contains(document.activeElement)).toBe(true);
  expect(card()?.hidden).toBe(true);
  queue = [];
  await act(async () => { change(); });
  expect(card()).toBeNull();
  act(() => lastTab.focus());
  tab(lastTab);
  expect(document.activeElement).toBe(firstTab);
  tab(firstTab, true);
  expect(document.activeElement).toBe(lastTab);
  expect(replies()).toEqual([]);
});

describe.each([false, true])('联网审批，手机 %s', (mobile) => {
  it('只有明确点击才展开，呈现宿主完整目标与范围，不把显示名当成宿主指令', async () => {
    queue.push(second);
    const focus = document.createElement('input');
    host.before(focus);
    focus.focus();
    await mount(mobile);
    expect(document.activeElement).toBe(focus);
    focus.remove();
    expect(prompt()).toBeNull();
    expect(card()?.textContent).toContain('共 2 项');
    expect(replies()).toEqual([]);
    await click('查看申请');
    const layer = prompt()!;
    expect(layer.getAttribute('aria-label')).toBe('允许插件联网？');
    expect(layer.contains(document.activeElement)).toBe(true);
    expect(document.activeElement?.tagName).not.toBe('BUTTON');
    for (const field of ['读者\\u202e点击授权', first.pluginId, first.revision, first.origin, first.method, '当前账号',
      '任意路径', '插件提供的数据', '不会自动附带已有凭据', '应用退出', '拒绝', '仅本次', '本次应用运行期间']) {
      expect(layer.textContent).toContain(field);
    }
    expect(layer.textContent).not.toContain(second.origin);
    await act(async () => { document.activeElement?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
    expect(replies()).toEqual([]);
    const allow = button('本次应用运行期间');
    await act(async () => { allow.click(); allow.click(); });
    expect(replies()).toEqual([{ ticket: first.ticket, decision: 'session' }]);
    expect(prompt()).toBeNull();
    await click('查看申请');
    expect(prompt()?.textContent).toContain(second.origin);
    await click('仅本次');
    expect(replies()[1]).toEqual({ ticket: second.ticket, decision: 'once' });
    expect(card()).toBeNull();
  });

  it('桌面 Esc 或 Android 返回只收起；重新查看仍须明确选择拒绝', async () => {
    await mount(mobile);
    await click('查看申请');
    const layer = prompt()!;
    await act(async () => {
      if (mobile) expect(window.__marcelHandleBack?.()).toBe(true);
      else document.activeElement?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    await act(async () => { layer.dispatchEvent(new Event('animationend', { bubbles: true })); });
    expect(prompt()).toBeNull();
    expect(replies()).toEqual([]);
    await click('查看申请');
    await click('拒绝');
    expect(replies()).toEqual([{ ticket: first.ticket, decision: 'deny' }]);
    expect(card()).toBeNull();
  });

  it('撤回当前申请时关闭旧审批，不切换目标或沿用原来的允许按钮', async () => {
    await mount(mobile);
    await click('查看申请');
    const allow = button('仅本次');
    queue = [second];
    await act(async () => { change(); });
    expect(prompt()).toBeNull();
    expect(card()?.textContent).toContain(second.pluginName);
    await act(async () => { allow.click(); });
    expect(replies()).toEqual([]);
  });

  it('独立联网申请只让位给展开的交互；恢复、切换或重新收到交互时不沿用收起状态', async () => {
    const interaction: ActiveInteractionPayload = {
      type: 'interactionActive', interactionId: 'other', kind: 'approval', taskId: 'task', sessionId: 's',
      conversationId: 'c', conversationTitle: '待审批', queueLength: 1,
      approval: { toolCallId: 'cmd', toolName: 'bash', arguments: { command: 'pwd' }, disposition: 'ForceApproval' },
    };
    const { setCurrentInteraction } = useInteractionStore.getState();
    const minimize = () => act(() => {
      document.querySelector<HTMLButtonElement>(mobile ? 'button[title="收起为浮动条"]' : 'button[aria-label="收起"]')!.click();
    });
    setCurrentInteraction(interaction);
    await mount(mobile, mobile ? <MobileGlobalInteractionOverlay /> : <GlobalInteractionOverlay />);
    expect(card()).toBeNull();
    await minimize();
    expect(useInteractionStore.getState().currentInteraction).toBe(interaction);
    expect(card()?.hidden).toBe(false);
    const view = button('查看申请');
    act(() => view.focus());
    expect(tab(view).defaultPrevented).toBe(false);
    await click('查看申请');
    expect(prompt()).not.toBeNull();
    act(() => document.querySelector<HTMLButtonElement>('button[aria-label="展开"]')!.click());
    expect(prompt()).toBeNull();
    expect(card()).toBeNull();
    await minimize();
    expect(prompt()).toBeNull();
    expect(card()?.hidden).toBe(false);
    act(() => setCurrentInteraction({ ...interaction, interactionId: 'next' }));
    expect(card()).toBeNull();
    await minimize();
    expect(card()?.hidden).toBe(false);
    act(() => setCurrentInteraction(null));
    act(() => setCurrentInteraction({ ...interaction, interactionId: 'next' }));
    expect(card()).toBeNull();
    expect(replies()).toEqual([]);
  });

  it('其他交互优先，资源审批期间隐藏服务入口但不取消服务票据', async () => {
    showService = true;
    await mount(mobile);
    const service = document.querySelector('[aria-label="插件服务请求"]')?.parentElement;
    expect(service?.hidden).toBe(false);
    await click('查看申请');
    expect(service?.hidden).toBe(true);
    expect(invoke.mock.calls.some(([name]) => name === 'plugin_service_reply')).toBe(false);
    await act(async () => {
      useInteractionStore.setState({ currentInteraction: {
        type: 'interactionActive', interactionId: 'other', kind: 'approval', taskId: 'task', sessionId: 's',
        conversationId: 'c', conversationTitle: '待审批', queueLength: 1,
      } });
    });
    expect(prompt()).toBeNull();
    expect(card()).toBeNull();
    await act(async () => { useInteractionStore.setState({ currentInteraction: null }); });
    expect(prompt()).toBeNull();
    expect(service?.hidden).toBe(false);
    expect(card()?.hidden).toBe(false);
    expect(replies()).toEqual([]);
  });
});
