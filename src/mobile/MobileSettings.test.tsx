// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { saveSettings } from '@/lib/tauri';
import { useSettingsStore } from '@/stores/settingsStore';
import MobileSettings from './MobileSettings';

vi.mock('@/lib/tauri', async (original) => ({
  ...(await original<typeof import('@/lib/tauri')>()),
  saveSettings: vi.fn(async () => {}),
  getConnections: vi.fn(async () => []),
  quickCommandList: vi.fn(async () => []),
}));

afterEach(() => {
  useSettingsStore.setState(useSettingsStore.getInitialState());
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
      expect.objectContaining({ mobileTabAfterConnect: 'agent' }),
    );
    expect(agent.getAttribute('aria-checked')).toBe('true');

    await act(async () => terminal.click());
    expect(saveSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ mobileTabAfterConnect: 'terminal' }),
    );
    expect(terminal.getAttribute('aria-checked')).toBe('true');
  } finally {
    act(() => root.unmount());
  }
});
