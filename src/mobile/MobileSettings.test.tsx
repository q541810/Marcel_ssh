// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { getLlmChannelHeaders, getSettings, saveSettings } from '@/lib/tauri';
import { useSettingsStore } from '@/stores/settingsStore';
import MobileSettings from './MobileSettings';

vi.mock('@/lib/tauri', async (original) => ({
  ...(await original<typeof import('@/lib/tauri')>()),
  saveSettings: vi.fn(async () => {}),
  getSettings: vi.fn(),
  getLlmChannelHeaders: vi.fn(async () => ({})),
  getConnections: vi.fn(async () => []),
  quickCommandList: vi.fn(async () => []),
}));

afterEach(() => {
  useSettingsStore.setState(useSettingsStore.getInitialState());
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('外观与终端可以直接选择 SSH 连接后打开的页面，并自动保存', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // jsdom 没有画布，字体选择器按不支持字体探测处理。
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
  useSettingsStore.setState({ loaded: true });
  const host = document.createElement('div');
  const root = createRoot(host);
  try {
    await act(async () => root.render(<MobileSettings initialCategory="appearance" />));
    const options = [...host.querySelectorAll<HTMLButtonElement>(
      '[role="radiogroup"][aria-label="SSH 连接后打开"] [role="radio"]',
    )];
    expect(options.map((el) => el.textContent)).toEqual(['终端', 'Agent']);
    const [terminal, agent] = options;
    expect(terminal.getAttribute('aria-checked')).toBe('true');

    await act(async () => agent.click());
    expect(saveSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ mobileTabAfterConnect: 'agent' }), [], undefined, undefined,
    );
    expect(agent.getAttribute('aria-checked')).toBe('true');

    await act(async () => terminal.click());
    expect(saveSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ mobileTabAfterConnect: 'terminal' }), [], undefined, undefined,
    );
    expect(terminal.getAttribute('aria-checked')).toBe('true');
  } finally {
    act(() => root.unmount());
  }
});

it('手机端渠道清除失败后保留编辑器和原密钥状态，重试成功才更新', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  const channel = { id: 'one', name: '手机示例', enabled: true, baseUrl: 'https://example.invalid' };
  const initial = useSettingsStore.getState().settings;
  useSettingsStore.setState({
    loaded: true,
    settings: { ...initial, llmRegistry: { ...initial.llmRegistry, channels: [channel] } },
    channelKeyStatus: { one: true },
    channelCredentialVersions: { one: 4 },
  });
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  const click = async (label: string) => {
    const button = [...document.querySelectorAll('button')].find((el) => el.textContent?.includes(label))!;
    await act(async () => button.click());
  };
  try {
    await act(async () => root.render(<MobileSettings initialCategory="model" />));
    await click(channel.name);
    expect(getLlmChannelHeaders).toHaveBeenCalledWith(channel.id);
    await click('清除');
    expect(saveSettings).not.toHaveBeenCalled();
    vi.mocked(saveSettings).mockRejectedValueOnce({ kind: 'Io', message: '模拟保存失败' });
    await click('保存渠道');
    expect(document.body.textContent).toContain('模拟保存失败');
    expect(document.body.textContent).toContain('撤销');
    expect(useSettingsStore.getState().channelKeyStatus.one).toBe(true);
    vi.mocked(saveSettings).mockResolvedValueOnce([{ channelId: channel.id, hasKey: false, credentialVersion: 5 }]);
    await click('保存渠道');
    expect(saveSettings).toHaveBeenCalledTimes(2);
    expect(saveSettings).toHaveBeenLastCalledWith(
      expect.anything(), [{ id: channel.id, baseUrl: channel.baseUrl, credentialVersion: 4 }],
      [{ channelId: channel.id, clearApiKey: true }], undefined,
    );
    expect(useSettingsStore.getState().channelKeyStatus.one).toBe(false);
    expect(useSettingsStore.getState().channelCredentialVersions.one).toBe(5);
  } finally {
    act(() => root.unmount());
    host.remove();
  }
});

it('手机保存失败后即时发现中断，关闭重开再核对，未读到请求头时不会清空', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  const channel = { id: 'one', name: '手机示例', enabled: true, baseUrl: 'https://example.invalid' };
  const initial = useSettingsStore.getState().settings;
  useSettingsStore.setState({
    loaded: true,
    settings: { ...initial, llmRegistry: { ...initial.llmRegistry, channels: [channel] } },
    channelKeyStatus: { one: true },
    channelCredentialVersions: { one: 4 },
  });
  const host = document.createElement('div');
  document.body.append(host);
  const root = createRoot(host);
  const click = async (label: string) => {
    const button = [...document.querySelectorAll('button')].find((el) => el.textContent?.includes(label))!;
    await act(async () => button.click());
  };
  try {
    const headers = { 'X-Example': 'fake-mobile-header' };
    vi.mocked(getLlmChannelHeaders).mockResolvedValueOnce({})
      .mockRejectedValueOnce({ kind: 'Io', message: '模拟读取失败' })
      .mockResolvedValueOnce(headers);
    await act(async () => root.render(<MobileSettings initialCategory="model" />));
    await click(channel.name);
    await click('清除');
    vi.mocked(saveSettings).mockRejectedValueOnce({ kind: 'Io', message: '模拟回滚失败' });
    vi.mocked(getSettings).mockResolvedValueOnce({
      settings: useSettingsStore.getState().settings, hasApiKey: false,
      channelKeyStatus: [{
        channelId: 'one', hasKey: false, credentialVersion: 5, needConfirmKey: true, needConfirmHeaders: true,
      }],
    });
    await click('保存渠道');
    expect(saveSettings).toHaveBeenCalledOnce();
    expect(document.body.textContent).toContain('模拟回滚失败');
    expect(document.body.textContent).toContain('请关闭后重新打开此渠道');
    await click('保存渠道');
    expect(saveSettings).toHaveBeenCalledOnce();
    await click('关闭');
    vi.mocked(saveSettings).mockClear();
    expect(document.body.textContent).toContain('凭据待确认');
    await click(channel.name);
    expect(document.body.textContent).toContain('已暂停使用和同步这些凭据。请先核对服务地址。');
    expect(document.body.textContent).toContain('请重新输入 API Key');
    expect(document.body.textContent).toContain('自定义请求头读取失败');
    await click('清空密钥');
    await click('保存渠道');
    expect(saveSettings).not.toHaveBeenCalled();
    await click('重试读取');
    expect(saveSettings).not.toHaveBeenCalled();
    vi.mocked(saveSettings).mockResolvedValueOnce([{ channelId: channel.id, hasKey: false, credentialVersion: 6 }]);
    await click('保存渠道');
    expect(saveSettings).toHaveBeenCalledOnce();
    expect(saveSettings).toHaveBeenCalledWith(
      expect.anything(), [{ id: channel.id, baseUrl: channel.baseUrl, credentialVersion: 5 }],
      [{ channelId: channel.id, clearApiKey: true, headers }], undefined,
    );
    expect(useSettingsStore.getState().channelRecovery).toEqual({});
    expect(JSON.stringify(useSettingsStore.getState().settings)).not.toContain('fake-mobile-header');
  } finally {
    act(() => root.unmount());
    host.remove();
  }
});
