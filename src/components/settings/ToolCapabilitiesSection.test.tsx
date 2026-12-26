// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SettingsActionsProvider } from '@/hooks/SettingsActionsContext';
import type { WebSearchApiProvider } from '@/lib/types';
import { MobileAgentToolsSection } from '@/mobile/settings/MobileAgentToolsSection';
import { DEFAULT_EXPERIMENTAL_SETTINGS, useSettingsStore } from '@/stores/settingsStore';
import { SearchRegistryProvider } from './helpers';
import { ToolCapabilitiesSection } from './ToolCapabilitiesSection';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const api = vi.hoisted(() => ({
  saveKeenableSearchApiKey: vi.fn(),
  deleteKeenableSearchApiKey: vi.fn(),
  saveTavilySearchApiKey: vi.fn(),
}));
vi.mock('@/lib/tauri', () => api);
vi.mock('@/stores/connectionStore', () => ({
  useConnectionStore: (select: (s: unknown) => unknown) =>
    select({ connections: [], fetchConnections: vi.fn() }),
}));

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  useSettingsStore.setState({ hasKeenableSearchApiKey: true, hasTavilySearchApiKey: false });
  for (const fn of Object.values(api)) fn.mockReset().mockResolvedValue(undefined);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});

function change(input: HTMLInputElement, value: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

describe.each([
  ['桌面', ToolCapabilitiesSection],
  ['手机', MobileAgentToolsSection],
] as const)('%s搜索 API Key', (_, Section) => {
  async function render(provider: WebSearchApiProvider = 'keenable') {
    const settings = {
      ...useSettingsStore.getState().settings,
      experimentalSettings: {
        ...DEFAULT_EXPERIMENTAL_SETTINGS,
        enableHttpFetch: false,
        webSearchV2: { mode: 'api' as const, provider },
      },
    };
    const value = {
      settings,
      update: vi.fn(),
      setPreview: vi.fn(),
      saving: false,
      saveError: null,
      validationErrors: [],
      registerValidator: () => () => {},
      clearValidationErrors: vi.fn(),
    };
    await act(async () => {
      root.render(
        <SettingsActionsProvider value={value}>
          <SearchRegistryProvider>
            <Section />
          </SearchRegistryProvider>
        </SettingsActionsProvider>,
      );
    });
    const input = host.querySelector<HTMLInputElement>('input[type=password]')!;
    input.focus();
    return input;
  }

  it('已保存状态仅作提示，退格失焦不覆盖，再输入可直接更换', async () => {
    const input = await render();
    expect(input.placeholder).toContain('已保存');
    change(input, input.value.slice(0, -3));
    await act(async () => input.blur());
    expect(api.saveKeenableSearchApiKey).not.toHaveBeenCalled();
    input.focus();
    change(input, input.value + 'new-value');
    await act(async () => input.blur());
    expect(api.saveKeenableSearchApiKey).toHaveBeenCalledWith('new-value');
    expect(input.value).toBe('');
    expect(input.placeholder).toContain('已保存');
  });

  it('切换搜索服务丢弃未提交草稿，不向另一个服务写入', async () => {
    const input = await render();
    change(input, 'keenable-draft');
    const next = await render('tavily');
    expect(next.value).toBe('');
    expect(next.placeholder).not.toContain('已保存');
    await act(async () => next.blur());
    expect(api.saveTavilySearchApiKey).not.toHaveBeenCalled();
  });

  it('保存失败会提示且可重试，错误内容不泄露到页面或控制台', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    api.saveKeenableSearchApiKey.mockRejectedValueOnce({ kind: 'Keychain', message: 'secret-draft' });
    const input = await render();
    change(input, 'secret-draft');
    await act(async () => input.blur());
    expect(host.querySelector('[role=alert]')?.textContent).toContain('保存失败');
    expect(host.textContent).not.toContain('secret-draft');
    expect(log).not.toHaveBeenCalled();
    input.focus();
    await act(async () => input.blur());
    expect(api.saveKeenableSearchApiKey).toHaveBeenCalledTimes(2);
    expect(input.value).toBe('');
    expect(host.querySelector('[role=alert]')).toBeNull();
  });

  it('前次失焦保存完成后保留刚输入的新值', async () => {
    let finish!: () => void;
    api.saveKeenableSearchApiKey.mockReturnValueOnce(new Promise<void>((resolve) => (finish = resolve)));
    const input = await render();
    change(input, 'previous');
    await act(async () => input.blur());
    input.focus();
    change(input, 'next');
    await act(async () => finish());
    expect(input.value).toBe('next');
    await act(async () => input.blur());
    expect(api.saveKeenableSearchApiKey).toHaveBeenLastCalledWith('next');
  });

  it('失焦保存还未完成就点清除，最终保持已清除', async () => {
    let finish!: () => void;
    api.saveKeenableSearchApiKey.mockReturnValueOnce(new Promise<void>((resolve) => (finish = resolve)));
    const input = await render();
    change(input, 'pending');
    await act(async () => input.blur());
    const clear = Array.from(host.querySelectorAll('button')).find((b) => b.textContent === '清除')!;
    await act(async () => clear.click());
    await act(async () => finish());
    expect(api.deleteKeenableSearchApiKey).toHaveBeenCalledTimes(1);
    expect(useSettingsStore.getState().hasKeenableSearchApiKey).toBe(false);
    expect(input.value).toBe('');
    expect(input.placeholder).not.toContain('已保存');
  });

  it('清除后马上重新填写，等清除完成再保存新 Key', async () => {
    let finish!: () => void;
    api.deleteKeenableSearchApiKey.mockReturnValueOnce(new Promise<void>((resolve) => (finish = resolve)));
    const input = await render();
    const clear = Array.from(host.querySelectorAll('button')).find((b) => b.textContent === '清除')!;
    await act(async () => clear.click());
    input.focus();
    change(input, 'replacement');
    await act(async () => input.blur());
    expect(api.saveKeenableSearchApiKey).not.toHaveBeenCalled();
    await act(async () => finish());
    expect(api.saveKeenableSearchApiKey).toHaveBeenCalledWith('replacement');
    expect(useSettingsStore.getState().hasKeenableSearchApiKey).toBe(true);
    expect(input.value).toBe('');
    expect(input.placeholder).toContain('已保存');
  });
});
