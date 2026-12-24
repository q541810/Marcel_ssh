// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AppSettings } from '@/lib/types';
import { emptyRegistry } from '@/lib/llmRegistry';
import { SettingsActionsProvider } from '@/hooks/SettingsActionsContext';
import { MobileModelSection } from './MobileModelSection';

vi.mock('@/lib/tauri', () => ({
  llmListModels: vi.fn(async () => [{ id: 'kimi-k3' }, { id: 'openai/gpt-6-luna:latest' }]),
  getLlmChannelHeaders: vi.fn(async () => ({})),
  saveLlmChannelHeaders: vi.fn(async () => undefined),
}));

let root: Root;
let host: HTMLDivElement;
beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  document.body.querySelectorAll('[role="dialog"]').forEach((el) => el.remove());
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('Android 新增模型自动填充', () => {
  it.each([
    { apiProtocol: 'chat-completions', modelName: 'kimi-k3', contextWindow: 1_048_576, reasoningEfforts: ['low', 'high', 'max'] },
    { apiProtocol: 'responses', modelName: 'openai/gpt-6-luna:latest', contextWindow: 1_050_000, reasoningEfforts: ['none', 'low', 'medium', 'high', 'xhigh', 'max'] },
  ] as const)('$apiProtocol 从模型列表预选时立即填表', async ({ apiProtocol, modelName, contextWindow, reasoningEfforts }) => {
    const updates: Partial<AppSettings>[] = [];
    const registry = emptyRegistry();
    registry.channels.push({ id: 'channel', name: '测试渠道', baseUrl: 'https://example.com/v1', enabled: true, apiProtocol });
    await act(async () => root.render(
      <SettingsActionsProvider value={{
        settings: { llmRegistry: registry } as AppSettings,
        update: (patch) => updates.push(patch),
        setPreview: () => {}, saving: false, saveError: null, validationErrors: [],
        registerValidator: () => () => {}, clearValidationErrors: () => {},
      }}>
        <MobileModelSection />
      </SettingsActionsProvider>,
    ));
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent?.includes('测试渠道'))!.click());
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent === '获取列表')!.click());
    await act(async () => { await Promise.resolve(); });
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent === modelName)!.click());
    await act(async () => { vi.advanceTimersByTime(450); });
    const dialog = [...document.body.querySelectorAll('[role="dialog"]')].find((el) => el.textContent?.includes('API 模型名'))!;
    const context = dialog.querySelector<HTMLInputElement>('input[inputmode="numeric"]');
    expect(context?.value).toBe(String(contextWindow));
    await act(async () => [...dialog.querySelectorAll('button')].find((el) => el.textContent === '保存')!.click());
    // 模型先进入渠道草稿，保存渠道时才进入既有设置更新链路。
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent === '保存渠道')!.click());
    const model = updates[updates.length - 1]?.llmRegistry?.models[0];
    expect(model).toMatchObject({ modelName, contextWindow, vision: true, reasoningEfforts });
  });
});

describe('渠道接口协议', () => {
  it('手机端可把渠道切到 Responses，保存后写进设置；默认协议在渠道列表里不打标', async () => {
    const updates: Partial<AppSettings>[] = [];
    const registry = emptyRegistry();
    registry.channels.push({ id: 'channel', name: 'OpenAI', baseUrl: 'https://api.openai.com/v1', enabled: true });
    await act(async () => root.render(
      <SettingsActionsProvider value={{
        settings: { llmRegistry: registry } as AppSettings,
        update: (patch) => updates.push(patch),
        setPreview: () => {}, saving: false, saveError: null, validationErrors: [],
        registerValidator: () => () => {}, clearValidationErrors: () => {},
      }}>
        <MobileModelSection />
      </SettingsActionsProvider>,
    ));
    // 渠道列表：默认的 Chat Completions 不打标，界面上不出现「Responses」字样
    expect(document.body.textContent).not.toContain('Responses');

    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent?.includes('OpenAI'))!.click());
    await act(async () => { vi.advanceTimersByTime(450); });

    const trigger = () =>
      document.body.querySelector<HTMLButtonElement>('button[aria-haspopup="dialog"][aria-label^="接口协议"]')!;
    expect(trigger().textContent).toContain('Chat Completions');
    expect(document.body.textContent).toContain('https://api.openai.com/v1/chat/completions');

    await act(async () => { trigger().click(); });
    await act(async () => { vi.advanceTimersByTime(450); });
    const radios = [...document.body.querySelectorAll<HTMLButtonElement>('[role="radio"]')];
    expect(radios).toHaveLength(2);
    const responses = radios.find((el) => el.textContent?.startsWith('Responses'))!;
    await act(async () => { responses.click(); });
    expect(trigger().textContent).toContain('Responses');
    expect(document.body.textContent).toContain('https://api.openai.com/v1/responses');
    const advanced = document.body.querySelector('details:has([aria-label="Lite 工具增量声明"])')!;
    await act(async () => { advanced.querySelector('summary')!.click(); });
    for (const label of ['Lite 工具增量声明', '连接预热']) {
      const toggle = advanced.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!;
      expect(toggle.getAttribute('aria-checked')).toBe('false');
      await act(async () => { toggle.click(); });
    }

    await act(async () => { vi.advanceTimersByTime(450); });
    await act(async () => [...document.body.querySelectorAll('button')].find((el) => el.textContent === '保存渠道')!.click());
    const savedChannel = updates[updates.length - 1]?.llmRegistry?.channels[0];
    expect(savedChannel).toMatchObject({ id: 'channel', apiProtocol: 'responses' });
    expect(savedChannel?.responsesWs).toEqual({ liteTools: true, prewarm: true });
  });
});
