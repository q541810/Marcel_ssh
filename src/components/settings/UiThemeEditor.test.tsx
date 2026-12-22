// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it, vi } from 'vitest';
import { getUiThemePreset, normalizeUiTheme } from '@/lib/uiTheme';
import { UiThemeEditor } from './UiThemeEditor';

describe('应用外观', () => {
  it('原有配色和自定义都能直接选择黑白主题，切换时一起更新终端', () => {
    const container = document.createElement('div');
    const root = createRoot(container);
    const change = vi.fn();
    const obsidian = getUiThemePreset('obsidian')!;
    const pair = () => container.querySelectorAll<HTMLButtonElement>('[aria-label="黑白主题"] button');
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    try {
      for (const presetId of ['obsidian', 'custom', 'mono-light']) {
        const value = normalizeUiTheme({ presetId });
        act(() => root.render(
          <UiThemeEditor value={value} terminalColors={obsidian.terminal} onChange={change} />,
        ));
        expect([...pair()].map((button) => button.textContent)).toEqual(['素白', '墨黑']);
        expect(pair()[0].getAttribute('aria-pressed')).toBe(String(presetId === 'mono-light'));
      }
      expect(change).not.toHaveBeenCalled();
      act(() => pair()[1].click());
      const dark = getUiThemePreset('mono-dark')!;
      expect(change).toHaveBeenCalledTimes(1);
      expect(change).toHaveBeenCalledWith({ presetId: dark.id, zones: dark.zones }, dark.terminal);
      expect(container.querySelector('[aria-expanded="false"]')?.textContent).toContain('其他主题');
    } finally {
      act(() => root.unmount());
      vi.unstubAllGlobals();
    }
  });
});
