// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import type { AppSettings } from '@/lib/types';
import { useSettingsStore } from '@/stores/settingsStore';
import MobileOnboarding from '@/mobile/MobileOnboarding';
import OnboardingWizard from './OnboardingWizard';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

it.each(['桌面', '手机'])('%s首次引导一次提交新渠道、密钥和请求头，失败可重试，跳过后续步骤不会重复提交', async (platform) => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  const ipc = vi.mocked(invoke).mockReset();
  useSettingsStore.setState({ loaded: true });
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  const click = async (label: string) => {
    const button = [...document.querySelectorAll('button')].find((el) => el.textContent === label)!;
    await act(async () => button.click());
  };
  const fill = (placeholder: string, value: string) => {
    const input = [...document.querySelectorAll('input')].find((el) => el.placeholder.startsWith(placeholder))!;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };
  try {
    const mobile = platform === '手机';
    await act(async () => root.render(mobile
      ? <MobileOnboarding onComplete={vi.fn()} />
      : <OnboardingWizard open onComplete={vi.fn()} />));
    await click(mobile ? '下一步' : '开始使用');
    await click('+ 添加渠道');
    const baseUrl = 'https://example.invalid';
    fill('DeepSeek 官方', '示例');
    fill('https://api.deepseek', baseUrl);
    fill('输入 API Key', 'fake-key');
    await click('添加');
    await click('+ 添加一条');
    fill('头名', 'X-Example');
    fill('值', 'fake-header');
    expect(ipc).not.toHaveBeenCalled();
    ipc.mockRejectedValueOnce({ kind: 'Io', message: '模拟保存失败' }).mockResolvedValueOnce({ channelKeyStatus: [] });
    await click('保存渠道');
    expect(document.body.textContent).toContain('模拟保存失败');
    expect(ipc).toHaveBeenLastCalledWith('config_get_settings');
    expect(useSettingsStore.getState().settings.llmRegistry.channels).toEqual([]);
    const request = ipc.mock.calls[0][1] as { settings: AppSettings };
    const { id } = request.settings.llmRegistry.channels[0];
    expect(request.settings.llmRegistry.channels[0].apiKey).toBe('fake-key');
    expect(JSON.stringify(request.settings)).not.toContain('fake-header');
    ipc.mockResolvedValueOnce([{ channelId: id, hasKey: true, credentialVersion: 1 }]);
    await click('保存渠道');
    expect(ipc).toHaveBeenLastCalledWith('config_save_settings', {
      settings: request.settings,
      expectedChannels: [],
      channelCredentials: [{ channelId: id, headers: { 'X-Example': 'fake-header' } }],
    });
    expect(useSettingsStore.getState().settings.llmRegistry.channels[0]).not.toHaveProperty('apiKey');
    expect(document.body.textContent).toContain('已配置密钥');
    await click('跳过');
    expect(ipc).toHaveBeenCalledTimes(4);
    expect(ipc).toHaveBeenLastCalledWith('config_save_settings', {
      settings: useSettingsStore.getState().settings,
      expectedChannels: [{ id, baseUrl, credentialVersion: 1 }],
    });
  } finally {
    act(() => root.unmount());
    host.remove();
    useSettingsStore.setState(useSettingsStore.getInitialState());
    vi.unstubAllGlobals();
  }
});
