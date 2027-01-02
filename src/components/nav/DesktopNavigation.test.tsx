// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { registerBuiltinViews } from '@/components/layout/builtinViews';
import { PluginUiRuntime } from '@/components/plugins/pluginUiRuntime';
import { emptyTabs, PluginWorkspace } from '@/components/plugins/pluginWorkspace';
import type { UiNode, UiRegistration } from '@/lib/pluginUi';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import { WORKSPACE_LAYOUT_LIMITS } from '@/lib/workspaceLayout';
import { useTransferStore } from '@/stores/transferStore';
import { useViewStore } from '@/stores/viewStore';
import NavRail from './NavRail';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));
vi.mock('@/components/HelpModal', () => ({ default: ({ open }: { open: boolean }) => open ? <div role="dialog" /> : null }));
vi.mock('@/components/sftp/TransferQueue', () => ({ default: () => null }));

const dispatch = vi.fn();
const navigate = vi.fn((id: string) => useViewStore.getState().setActiveId(id));
const initialViews = useViewStore.getState();
const initialTransfers = useTransferStore.getState();

function Rail() {
  const activeId = useViewStore((s) => s.activeId);
  return <div className="mono-rail-wrap" data-expanded={activeId !== 'builtin.settings'}>
    <NavRail activeId={activeId} onChange={navigate} />
  </div>;
}

function layout(mode: 'wrap' | 'replace', inline: UiNode): UiRegistration {
  return {
    pluginId: 'example.navigation', pluginName: '导航插件', revision: '1',
    contribution: { id: mode, label: '导航', slot: 'app.navigation', mode, inline },
  };
}

function button(label: string) {
  const found = document.querySelector<HTMLButtonElement>(`nav button[aria-label="${label}"]`);
  if (!found) throw new Error('导航缺少按钮 ' + label);
  return found;
}

function click(label: string) {
  act(() => button(label).click());
}

describe('桌面主导航布局', () => {
  let root: Root;
  let host: HTMLDivElement;
  beforeEach(() => {
    vi.clearAllMocks();
    registerBuiltinViews();
    host = document.createElement('div');
    document.body.append(host);
    root = createRoot(host);
  });
  afterEach(() => {
    act(() => root.unmount());
    host.remove();
    useViewStore.setState(initialViews, true);
    useTransferStore.setState(initialTransfers, true);
  });

  function render(entries: UiRegistration[] = [], builtinLayout = false) {
    const registry = buildUiRegistry(entries, 'windows');
    act(() => root.render(
      <PluginUiRuntime.Provider value={{ registry, mobile: false, builtinLayout, show: vi.fn(), reload: vi.fn() }}>
        <PluginWorkspace.Provider value={[emptyTabs, dispatch]}><Rail /></PluginWorkspace.Provider>
      </PluginUiRuntime.Provider>,
    ));
  }

  it('默认保留原有两组及宽度，包裹时保留焦点、当前项和导航操作', () => {
    render();
    const nav = host.querySelector<HTMLElement>('nav[aria-label="主导航"]')!;
    expect(nav.style.minWidth).toBe(`${WORKSPACE_LAYOUT_LIMITS.navWidth}px`);
    expect(nav.querySelectorAll(':scope > div')).toHaveLength(2);
    expect(nav.querySelector('[data-plugin-layout-toggle]')).toBeNull();
    const sessions = button('会话');
    expect(nav.firstElementChild?.contains(sessions)).toBe(true);
    expect(nav.children[1].contains(button('设置'))).toBe(true);
    click('会话');
    expect(navigate).toHaveBeenCalledWith('builtin.sessions');
    sessions.focus();
    render([layout('wrap', { kind: 'stack', children: [
      { kind: 'text', text: '导航前' }, { kind: 'content' }, { kind: 'text', text: '导航后' },
    ] })]);
    expect(document.activeElement).toBe(sessions);
    expect(nav.firstElementChild?.textContent).toMatch(/导航前.*会话.*Skill.*MCP.*导航后/);
    expect(nav.querySelectorAll('[aria-label="会话"]')).toHaveLength(1);
    click('Skill');
    expect(navigate).toHaveBeenLastCalledWith('builtin.skills');
    expect(dispatch).toHaveBeenLastCalledWith({ type: 'hide', area: 'app.workspace.tab' });
    expect(button('Skill').getAttribute('aria-pressed')).toBe('true');
  });

  it('替换可用 native 保留同一份导航，局部恢复、全局恢复和撤权均不重挂', () => {
    render();
    const original = button('自定义 MCP');
    const entries = [layout('replace', { kind: 'row', children: [
      { kind: 'native', id: 'content' }, { kind: 'text', text: '附加内容' },
    ] })];
    render(entries);
    expect(host.textContent).toContain('附加内容');
    expect(button('自定义 MCP')).toBe(original);
    expect(host.querySelectorAll('[aria-label="自定义 MCP"]')).toHaveLength(1);
    click('恢复内置布局 · 主导航');
    expect(host.textContent).not.toContain('附加内容');
    expect(button('自定义 MCP')).toBe(original);
    click('使用插件布局 · 主导航');
    expect(host.textContent).toContain('附加内容');
    render(entries, true);
    expect(host.querySelector('[data-plugin-layout-toggle]')).toBeNull();
    expect(button('自定义 MCP')).toBe(original);
    render(entries);
    expect(host.textContent).toContain('附加内容');
    render();
    expect(host.textContent).not.toContain('附加内容');
    expect(button('自定义 MCP')).toBe(original);
    expect(invoke).not.toHaveBeenCalled();
  });

  it('完全替换时恢复按钮独立于滚动区，设置、帮助、传输始终在外，设置页可直接返回会话', () => {
    render();
    const sessions = button('会话');
    const settings = button('设置');
    render([layout('replace', { kind: 'text', text: '很长的导航内容'.repeat(200) })]);
    const slot = host.querySelector('[data-plugin-layout="app.navigation"]')!;
    expect(sessions.isConnected).toBe(false);
    expect(button('恢复内置布局 · 主导航').parentElement).toBe(slot);
    expect(slot.querySelector(':scope > .overflow-auto')?.textContent).toContain('很长的导航内容');
    for (const label of ['设置', '帮助', '传输中心']) expect(slot.contains(button(label))).toBe(false);
    click('帮助');
    expect(host.querySelector('[role=dialog]')).not.toBeNull();
    click('传输中心');
    expect(useTransferStore.getState().open).toBe(true);
    expect(button('设置')).toBe(settings);
    click('设置');
    expect(navigate).toHaveBeenLastCalledWith('builtin.settings');
    expect(button('设置').getAttribute('aria-pressed')).toBe('true');
    expect(button('会话')).toBe(sessions);
    expect(host.textContent).not.toContain('很长的导航内容');
    click('会话');
    expect(sessions.isConnected).toBe(false);
    click('恢复内置布局 · 主导航');
    expect(button('会话')).toBe(sessions);
    expect(button('设置')).toBe(settings);
    expect(invoke).not.toHaveBeenCalled();
  });
});
