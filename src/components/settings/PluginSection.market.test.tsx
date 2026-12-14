// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it, vi } from 'vitest';
import { SearchRegistryProvider } from './helpers';
import { PluginSection } from './PluginSection';
import { MarketSection } from '@/components/market/MarketSection';
import { useMarketStore } from '@/stores/marketStore';

const marketList = vi.hoisted(() => vi.fn());
vi.mock('@/lib/tauri', () => ({ marketList, getPluginDir: async () => 'plugins' }));
vi.mock('@/plugins/injection', () => ({
  getInjectionStatuses: () => [],
  onStatusChange: () => () => {},
}));
vi.mock('@/hooks/useAppVersion', () => ({ useAppVersion: () => '1.0.0' }));

describe('market loading in settings', () => {
  it('loads the restored default source, ignores the old failure and keeps an empty index ready', async () => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const host = document.createElement('div');
    const root = createRoot(host);
    const click = (text: string) => {
      const button = Array.from(host.querySelectorAll('button')).find((b) => b.textContent === text);
      expect(button).toBeDefined();
      button!.click();
    };
    try {
      let rejectOld!: (error: Error) => void;
      marketList.mockReturnValueOnce(new Promise((_, reject) => { rejectOld = reject; }))
        .mockResolvedValueOnce({ plugins: [] });
      useMarketStore.getState().setSource('https://mirror.example.com');
      await act(async () => root.render(<MarketSection />));
      await act(async () => click('自定义'));
      await act(async () => click('恢复默认源'));
      await act(async () => click('保存并刷新'));
      await act(async () => rejectOld(new Error('outdated')));
      expect(host.textContent).toContain('插件市场暂无插件');
      expect(host.textContent).not.toContain('outdated');
      await act(async () => root.render(<SearchRegistryProvider><PluginSection /></SearchRegistryProvider>));
      expect(marketList.mock.calls).toEqual([['https://mirror.example.com'], [undefined]]);
    } finally {
      await act(async () => root.unmount());
      useMarketStore.getState().setSource('');
      vi.unstubAllGlobals();
    }
  });
});
