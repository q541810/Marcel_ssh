// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Session } from '@/lib/types';
import { resetBackHandlers } from '@/lib/backHandler';
import { PluginUiRuntime, type PluginPage } from '@/components/plugins/pluginUiRuntime';
import { buildUiRegistry } from '@/lib/pluginUiRegistry';
import type { UiRegistration } from '@/lib/pluginUi';
import MobileSessionHeader from './MobileSessionHeader';
import MobileQuickCommandBar from './MobileQuickCommandBar';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

const show = vi.fn<(page: PluginPage) => void>();
const entries: UiRegistration[] = [
  ['terminal.tab', '查表'],
  ['terminal.menu', '查词'],
  ['terminal.toolbar', '快捷笔记'],
].map(([slot, label]) => ({
  pluginId: 'example.manual', pluginName: '离线手册', revision: 'r1',
  contribution: { slot, id: slot, label, view: { kind: 'text', text: '手册' } },
}));

let root: Root;
let host: HTMLDivElement;
const more = () => host.querySelector<HTMLButtonElement>('[aria-label="更多终端操作"]');
const sheet = () => document.querySelector('[role="dialog"]');

function render({ enabled = true, visible = true, connected = true } = {}) {
  const session: Session = {
    id: 'live',
    connectionId: 'host',
    createdAt: '2026-01-01',
    status: connected ? 'connected' : 'disconnected',
  };
  const registry = buildUiRegistry(enabled ? entries : [], 'android');
  act(() => {
    root.render(
      <PluginUiRuntime.Provider value={{ registry, show, mobile: true, reload: vi.fn() }}>
        <MobileSessionHeader session={session} onDisconnect={vi.fn()} onReconnect={vi.fn()} visible={visible} />
        <MobileQuickCommandBar
          commands={[{ id: 'cmd', label: '快捷命令', lines: ['date'], intervalMs: 0, insertOnly: false }]}
          sessionId={connected ? session.id : null}
          visible={visible}
        />
      </PluginUiRuntime.Provider>,
    );
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.unstubAllGlobals();
});

describe('手机终端扩展', () => {
  it('未授权不占位置，启用后从更多菜单分别打开标签与操作，保留原快捷命令', () => {
    render({ enabled: false });
    expect(more()).toBeNull();
    render();
    const commands = host.querySelector('.mono-phone-commands')!;
    expect(commands.textContent).toContain('快捷笔记');
    expect(commands.textContent).toContain('快捷命令');
    for (const label of ['查表', '查词']) {
      act(() => more()!.click());
      const button = [...sheet()!.querySelectorAll('button')].find((b) => b.textContent?.includes(label));
      expect(button?.textContent).toContain('离线手册');
      act(() => button!.click());
      expect(more()!.getAttribute('aria-expanded')).toBe('false');
      expect(window.__marcelHandleBack?.()).toBe(false);
    }
    expect(show.mock.calls.map(([page]) => page.entry.contribution.slot)).toEqual(['terminal.tab', 'terminal.menu']);
    expect(show.mock.calls.map(([page]) => page.context)).toEqual([{}, {}]);
  });

  it('断开时只留标签，隐藏或撤销授权同步释放返回键', () => {
    render({ connected: false });
    act(() => more()!.click());
    expect(sheet()?.textContent).toContain('查表');
    expect(sheet()?.textContent).not.toContain('查词');
    expect(host.textContent).not.toContain('快捷笔记');
    render({ visible: false });
    expect(sheet()).toBeNull();
    expect(window.__marcelHandleBack?.()).toBe(false);
    render();
    act(() => more()!.click());
    act(() => { expect(window.__marcelHandleBack?.()).toBe(true); });
    expect(more()!.getAttribute('aria-expanded')).toBe('false');
    act(() => more()!.click());
    render({ enabled: false });
    expect(more()).toBeNull();
    expect(sheet()).toBeNull();
    expect(window.__marcelHandleBack?.()).toBe(false);
  });
});
