// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { PluginUiProvider } from '@/components/plugins/PluginUiProvider';
import { resetBackHandlers } from '@/lib/backHandler';
import { publishPluginList } from '@/lib/localPlugins';
import { currentMobileTab, requestMobileTab } from '@/lib/mobileTabs';
import type { UiNode, UiRegistration } from '@/lib/pluginUi';
import { resetEventChannelsForTest } from '@/lib/tauriEvent';
import { useSettingsStore } from '@/stores/settingsStore';
import MobileApp from './App';

const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
// 只隔离无关的会话、后台服务和设置页分区。设置首页、工具与扩展中的插件管理和审批均走真实组件。
vi.mock('./bootstrap', () => ({ bootstrapMobileApp: async () => {} }));
vi.mock('./MobileTerminalHost', () => ({ default: () => null }));
vi.mock('./MobileAgentHost', () => ({ default: () => null }));
vi.mock('./MobileFileSessions', () => ({ default: () => null }));
vi.mock('./MobileStarPromptSheet', () => ({ default: () => null }));
vi.mock('./MobileUpdateToast', () => ({ default: () => null }));
vi.mock('./settings/MobileAgentToolsSection', () => ({ MobileAgentToolsSection: () => null }));
vi.mock('./settings/MobileSkillSection', () => ({ MobileSkillSection: () => null }));
vi.mock('./settings/MobileExternalMcpSection', () => ({ MobileExternalMcpSection: () => null }));
vi.mock('./settings/MobileMcpServerSection', () => ({ MobileMcpServerSection: () => null }));
vi.mock('@/stores/jobWake', () => ({ initJobWake: () => () => {} }));
vi.mock('@/stores/jobStore', () => ({
  useJobStore: { getState: () => ({ initEventListener: () => () => {}, fetchJobs: async () => {} }) },
}));
vi.mock('@/stores/updateStore', () => ({ useUpdateStore: { getState: () => ({ init: async () => {} }) } }));
vi.mock('@/stores/sftpTransferManager', () => ({ attachTransferListeners() {}, detachTransferListeners() {} }));

let root: Root;
let registrations: UiRegistration[];
const observers = new Map<Element, () => void>();
const nav = () => document.querySelector<HTMLElement>('nav[aria-label="主导航"]');
const layout = () => document.querySelector<HTMLElement>('[data-plugin-layout="app.navigation"]');
const tabs = () => [...nav()!.querySelectorAll<HTMLButtonElement>(':scope > button')];
const active = () => nav()?.querySelector('[aria-current="page"]')?.textContent;
const button = (label: string) => document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!;
const click = (target: HTMLElement) => act(async () => target.click());
const text = (value: string): UiNode => ({ kind: 'text', text: value });
const replace = (): UiRegistration => navigation('replace', text('自选导航'));

function navigation(mode: 'wrap' | 'replace', inline: UiNode): UiRegistration {
  return {
    pluginId: 'example.tabs', pluginName: '导航扩展', revision: 'rev1',
    contribution: { id: mode, slot: 'app.navigation', label: '导航', mode, inline },
  };
}

async function mount(...items: UiRegistration[]) {
  registrations = items;
  await act(async () => {
    root.render(<PluginUiProvider mobile><MobileApp /></PluginUiProvider>);
  });
}

async function refresh(...items: UiRegistration[]) {
  registrations = items;
  await act(async () => publishPluginList([]));
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubEnv('TAURI_ENV_PLATFORM', 'android');
  vi.stubGlobal('ResizeObserver', class {
    constructor(private callback: () => void) {}
    observe(node: Element) { observers.set(node, this.callback); }
    disconnect() {
      for (const [node, callback] of observers) if (callback === this.callback) observers.delete(node);
    }
  });
  invoke.mockReset().mockImplementation(async (command) => {
    switch (command) {
      case 'plugin_ui_list': return registrations;
      case 'plugin_list':
      case 'plugin_providers':
      case 'plugin_exchange_list':
      case 'plugin_service_requests': return [];
      case 'linux_control': return { state: 'missing' };
      case 'linux_package': return { phase: 'idle' };
    }
  });
  useSettingsStore.setState({
    loaded: true,
    settings: { ...useSettingsStore.getState().settings, hasCompletedOnboarding: true },
  });
  root = createRoot(document.body.appendChild(document.createElement('div')));
});

afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
  observers.clear();
  resetBackHandlers();
  resetEventChannelsForTest();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
});

it('无布局时保留直接子节点；包裹、替换、恢复和撤权不会复制页签或丢失活动页', async () => {
  await mount();
  const base = document.querySelector<HTMLElement>('.mono-nav-base')!;
  expect([...base.children]).toEqual([nav()]);
  expect(tabs().map((tab) => tab.textContent)).toEqual(['终端', 'Agent', '文件', '设置']);
  await click(tabs()[2]);
  const wrap = navigation('wrap', { kind: 'stack', children: [text('上方'), { kind: 'content' }, text('下方')] });
  await refresh(wrap);
  const native = nav()!;
  expect(layout()?.textContent).toMatch(/上方.*终端.*下方/);
  expect(active()).toBe('文件');
  const keep = navigation('replace', { kind: 'stack', children: [text('替换'), { kind: 'native', id: 'content' }] });
  await refresh(wrap, keep);
  expect(layout()?.textContent).toMatch(/上方.*替换.*终端.*下方/);
  expect(base.querySelectorAll('nav')).toHaveLength(1);
  expect(nav()).toBe(native);
  await act(async () => requestMobileTab('agent'));
  expect(active()).toBe('Agent');
  expect(layout()?.textContent).toContain('替换');
  await click(button('恢复内置布局 · 主导航'));
  expect(layout()?.textContent).not.toContain('替换');
  expect(nav()).toBe(native);
  await click(button('使用插件布局 · 主导航'));
  expect(nav()).toBe(native);
  // 之前跳转时保留了原生页签，不应让后来获准的替换直接进入恢复状态。
  await refresh({ ...replace(), revision: 'rev2' });
  expect(layout()?.textContent).toContain('自选导航');
  await refresh();
  expect([...base.children]).toEqual([nav()]);
  expect(active()).toBe('Agent');
  expect(observers.has(native)).toBe(false);
});

it('省略原生导航时，外部跳转和重复跳转均能恢复；跳转前未授权的布局不受旧请求影响', async () => {
  await mount();
  await act(async () => requestMobileTab('agent'));
  await refresh(replace(), {
    ...replace(), contribution: { id: 'work', slot: 'app.workspace.body', mode: 'replace', label: '工作区', inline: text('其他工作区') },
  });
  expect(nav()).toBeNull();
  expect(document.body.textContent).toContain('其他工作区');
  await act(async () => requestMobileTab('files'));
  const native = nav()!;
  expect(active()).toBe('文件');
  expect(document.body.textContent).not.toContain('其他工作区');
  await click(button('使用插件布局 · 主导航'));
  expect(native.isConnected).toBe(false);
  expect(observers.has(native)).toBe(false);
  await act(async () => requestMobileTab('files'));
  expect(nav()).toBe(native);
  expect(observers.has(native)).toBe(true);
  await click(button('使用插件布局 · 主导航'));
  await refresh();
  expect(active()).toBe('文件');
  expect(layout()).toBeNull();
});

it('从导航打开的页面由系统返回关闭，撤权也会收回页面和返回处理器', async () => {
  const page = navigation('replace', { kind: 'open', label: '打开导航页' });
  page.contribution.view = text('导航详情');
  await import('./MobilePluginShell');
  await mount(page);
  const open = layout()!.querySelector<HTMLButtonElement>('.mobile-navigation-body button')!;
  await click(open);
  const sheet = document.querySelector<HTMLElement>('[data-plugin-ui-shell]')!;
  expect(sheet.textContent).toContain('导航详情');
  act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
  act(() => { sheet.dispatchEvent(new Event('animationend', { bubbles: true })); });
  expect(sheet.isConnected).toBe(false);
  expect(open.isConnected).toBe(true);
  expect(currentMobileTab()).toBe('terminal');
  await click(open);
  expect(document.querySelector('[data-plugin-ui-shell]')).not.toBeNull();
  await refresh();
  expect(document.querySelector('[data-plugin-ui-shell]')).toBeNull();
  expect(active()).toBe('终端');
  expect(window.__marcelHandleBack?.()).toBe(false);
});

it('宿主设置在滚动区之外，进入设置后可直接选择本次使用内置布局', async () => {
  await mount(replace());
  expect(nav()).toBeNull();
  const settings = button('打开设置');
  expect(settings.parentElement).toBe(layout());
  expect(button('恢复内置布局 · 主导航').parentElement).toBe(layout());
  await click(settings);
  expect(layout()).toBeNull();
  expect(active()).toBe('设置');
  act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
  expect(layout()?.textContent).toContain('自选导航');
  await click(button('打开设置'));
  const page = document.querySelector('[data-scroll-edge="settings"].mobile-panel-enter')!;
  await click([...page.querySelectorAll('button')].find((btn) => btn.textContent?.includes('工具与扩展'))!);
  await click(button('本次使用内置布局'));
  await click(tabs()[0]);
  expect(active()).toBe('终端');
  expect(layout()).toBeNull();
  expect(nav()!.parentElement?.classList.contains('mono-nav-base')).toBe(true);
});

it('插件联网申请与导航独立，只有打开宿主确认并点击拒绝才交付决定', async () => {
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  const queue = [{ ticket: 'r1', pluginId: 'example.tabs', pluginName: '导航扩展', revision: 'rev1', origin: 'https://example.test', method: 'GET' }];
  const fallback = invoke.getMockImplementation()!;
  invoke.mockImplementation(async (command, args) => {
    if (command === 'plugin_resource_requests') return [...queue];
    if (command === 'plugin_resource_reply') { queue.length = 0; return; }
    return fallback(command, args);
  });
  await import('@/components/plugins/PluginServiceRequests');
  await mount(replace());
  const card = document.querySelector('[aria-label="插件联网申请"]')!;
  expect(nav()).toBeNull();
  expect(layout()!.contains(card)).toBe(false);
  await click(card.querySelector('button')!);
  const dialog = document.querySelector('[data-plugin-host-prompt] [role="dialog"]')!;
  expect(dialog.textContent).toContain('https://example.test');
  expect(invoke.mock.calls.some(([name]) => name === 'plugin_resource_reply')).toBe(false);
  await click([...dialog.querySelectorAll('button')].find((btn) => btn.textContent === '拒绝')!);
  expect(invoke.mock.calls.filter(([name]) => name === 'plugin_resource_reply')).toEqual([
    ['plugin_resource_reply', { ticket: 'r1', decision: 'deny' }],
  ]);
  expect(layout()?.textContent).toContain('自选导航');
});

it('实测整个底栏的亚像素高度，只有导航滚动区内的焦点才随尺寸变化回到视野内', async () => {
  await mount(navigation('wrap', { kind: 'stack', children: [
    text('多行内容\n'.repeat(50)), { kind: 'input', id: 'search', label: '搜索' }, { kind: 'content' },
  ] }));
  const field = layout()!.querySelector('input')!;
  expect(field.closest('.mobile-navigation-body.overflow-auto.overscroll-contain')).not.toBeNull();
  const base = document.querySelector<HTMLElement>('.mono-nav-base')!;
  const shell = document.querySelector<HTMLElement>('[data-mobile-shell]')!;
  const rect = vi.spyOn(base, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 380, 167.126));
  field.scrollIntoView = vi.fn();
  act(() => observers.get(base)!());
  expect(shell.style.getPropertyValue('--tab-bar-height')).toBe('167.13px');
  expect(field.scrollIntoView).not.toHaveBeenCalled();
  act(() => field.focus());
  rect.mockReturnValue(new DOMRect(0, 0, 380, 90.3));
  act(() => observers.get(base)!());
  expect(field.scrollIntoView).toHaveBeenCalledWith({ block: 'nearest', inline: 'nearest' });
  expect(shell.style.getPropertyValue('--tab-bar-height')).toBe('90.3px');
  expect(shell.querySelector('main')!.style.bottom).toBe('var(--mobile-content-bottom)');
});

it('包裹中的玻璃页签只在松手时切换，忽略合成点击；省略后恢复不会残留拖动', async () => {
  const wrap = navigation('wrap', { kind: 'content' });
  await mount(wrap);
  const native = nav()!;
  const [first, agent] = tabs();
  vi.spyOn(first, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 80, 50));
  act(() => observers.get(native)!());
  function pointer(type: string, x: number) {
    act(() => { first.dispatchEvent(new PointerEvent(type, {
      pointerId: 3, isPrimary: true, pointerType: 'touch', clientX: x, button: 0, bubbles: true,
    })); });
  }
  pointer('pointerdown', 40);
  pointer('pointermove', 120);
  expect(active()).toBe('终端');
  pointer('pointerup', 120);
  act(() => { first.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 })); });
  expect(active()).toBe('Agent');
  pointer('pointerdown', 40);
  expect(native.hasAttribute('data-pressed')).toBe(true);
  await refresh(replace());
  expect(native.hasAttribute('data-pressed')).toBe(false);
  await refresh(wrap);
  expect(nav()).toBe(native);
  act(() => { agent.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true })); });
  expect(active()).toBe('文件');
  expect(document.activeElement).toBe(tabs()[2]);
});
