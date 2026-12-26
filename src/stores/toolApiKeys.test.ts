import { beforeEach, describe, expect, it, vi } from 'vitest';

const tauriMock = vi.hoisted(() => ({
  getSettings: vi.fn(),
  saveWebSearchApiKey: vi.fn(),
  deleteWebSearchApiKey: vi.fn(),
  saveTavilySearchApiKey: vi.fn(),
  deleteTavilySearchApiKey: vi.fn(),
  saveKeenableSearchApiKey: vi.fn(),
  deleteKeenableSearchApiKey: vi.fn(),
  saveDeepseekToolsApiKey: vi.fn(),
  deleteDeepseekToolsApiKey: vi.fn(),
  saveCustomSearchApiKey: vi.fn(),
  deleteCustomSearchApiKey: vi.fn(),
  saveCustomFetchApiKey: vi.fn(),
  deleteCustomFetchApiKey: vi.fn(),
  saveTavilyFetchApiKey: vi.fn(),
  deleteTavilyFetchApiKey: vi.fn(),
}));
vi.mock('@/lib/tauri', () => tauriMock);

import { useSettingsStore } from '@/stores/settingsStore';
import { clearToolApiKey, saveToolApiKey, searchProviderKeySlot } from '@/stores/toolApiKeys';

beforeEach(() => {
  for (const fn of Object.values(tauriMock)) fn.mockReset().mockResolvedValue(undefined);
  useSettingsStore.setState({
    loaded: true,
    hasWebSearchApiKey: false,
    hasTavilySearchApiKey: false,
    hasKeenableSearchApiKey: false,
    hasDeepseekToolsApiKey: false,
    hasCustomSearchApiKey: false,
    hasCustomFetchApiKey: false,
    hasTavilyFetchApiKey: false,
  });
  vi.spyOn(console, 'error').mockImplementation(() => {});
});

describe('searchProviderKeySlot', () => {
  it('gives each provider its own slot', () => {
    expect(searchProviderKeySlot('brave')).toBe('search');
    expect(searchProviderKeySlot('tavily')).toBe('tavily');
    expect(searchProviderKeySlot('keenable')).toBe('keenable');
    expect(searchProviderKeySlot('deepseek')).toBe('deepseek');
    expect(searchProviderKeySlot('custom')).toBe('custom');
  });

  it('keeps a custom endpoint off every vendor slot so an official key can never be sent to it', () => {
    expect(searchProviderKeySlot('custom')).toBe('custom');
  });
});

describe('同步刷新与本机 Key 操作', () => {
  it.each([true, false])('慢刷新不能把操作后的已保存标记改回 %s', async (before) => {
    useSettingsStore.setState({ hasKeenableSearchApiKey: before });
    let finish!: () => void;
    tauriMock.getSettings.mockImplementationOnce(() => new Promise((resolve) => {
      finish = () => resolve({
        settings: useSettingsStore.getState().settings,
        hasApiKey: false,
        hasKeenableSearchApiKey: before,
      });
    }));
    const refresh = useSettingsStore.getState().refreshFromBackend();
    await vi.waitFor(() => expect(tauriMock.getSettings).toHaveBeenCalled());
    const edit = before ? clearToolApiKey('keenable') : saveToolApiKey('keenable', 'new');
    await Promise.resolve();
    finish();
    await Promise.all([refresh, edit]);
    expect(useSettingsStore.getState().hasKeenableSearchApiKey).toBe(!before);
  });
});

describe('saveToolApiKey', () => {
  it('stores a DeepSeek key in the DeepSeek slot only', async () => {
    expect(await saveToolApiKey('deepseek', '  sk-abc \n')).toBe(true);

    expect(tauriMock.saveDeepseekToolsApiKey).toHaveBeenCalledWith('sk-abc');
    expect(tauriMock.saveWebSearchApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasDeepseekToolsApiKey).toBe(true);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(false);
  });

  it('stores a Brave key in the legacy slot only', async () => {
    expect(await saveToolApiKey('search', 'brave-key')).toBe(true);

    expect(tauriMock.saveWebSearchApiKey).toHaveBeenCalledWith('brave-key');
    expect(tauriMock.saveTavilySearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveKeenableSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveDeepseekToolsApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasDeepseekToolsApiKey).toBe(false);
  });

  it('stores a Tavily key in its own slot, not the Brave one', async () => {
    expect(await saveToolApiKey('tavily', ' tv-key ')).toBe(true);

    expect(tauriMock.saveTavilySearchApiKey).toHaveBeenCalledWith('tv-key');
    expect(tauriMock.saveWebSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveKeenableSearchApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasTavilySearchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(false);
  });

  it('stores a Keenable key in its own slot', async () => {
    expect(await saveToolApiKey('keenable', ' kn-key ')).toBe(true);

    expect(tauriMock.saveKeenableSearchApiKey).toHaveBeenCalledWith('kn-key');
    expect(tauriMock.saveWebSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveTavilySearchApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasKeenableSearchApiKey).toBe(true);
  });

  it('stores a custom-endpoint key in the custom slot only', async () => {
    expect(await saveToolApiKey('custom', ' my-key ')).toBe(true);

    expect(tauriMock.saveCustomSearchApiKey).toHaveBeenCalledWith('my-key');
    expect(tauriMock.saveWebSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveDeepseekToolsApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasCustomSearchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(false);
    expect(useSettingsStore.getState().hasDeepseekToolsApiKey).toBe(false);
  });

  it('stores a custom fetch key in its own slot, never the search custom one', async () => {
    expect(await saveToolApiKey('customFetch', ' fetch-key ')).toBe(true);

    expect(tauriMock.saveCustomFetchApiKey).toHaveBeenCalledWith('fetch-key');
    expect(tauriMock.saveCustomSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveDeepseekToolsApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveWebSearchApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasCustomFetchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasCustomSearchApiKey).toBe(false);
  });

  it('stores a Tavily fetch key in its own slot, never the shared search one that may hold a Brave key', async () => {
    expect(await saveToolApiKey('tavilyFetch', ' tvly-key ')).toBe(true);

    expect(tauriMock.saveTavilyFetchApiKey).toHaveBeenCalledWith('tvly-key');
    expect(tauriMock.saveWebSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveCustomFetchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveDeepseekToolsApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasTavilyFetchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(false);
    expect(useSettingsStore.getState().hasCustomFetchApiKey).toBe(false);
  });

  it('ignores blanks, placeholders and partially erased masks for all providers', async () => {
    for (const slot of ['search', 'tavily', 'keenable', 'deepseek', 'custom', 'customFetch', 'tavilyFetch'] as const) {
      expect(await saveToolApiKey(slot, '')).toBe(false);
      expect(await saveToolApiKey(slot, '   ')).toBe(false);
      expect(await saveToolApiKey(slot, '********')).toBe(false);
      expect(await saveToolApiKey(slot, '*****')).toBe(false);
      expect(await saveToolApiKey(slot, ' * ')).toBe(false);
    }
    expect(tauriMock.saveKeenableSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveTavilySearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveWebSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveDeepseekToolsApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveCustomSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveCustomFetchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.saveTavilyFetchApiKey).not.toHaveBeenCalled();
  });

  it('does not claim a key is saved when the backend refused it', async () => {
    tauriMock.saveDeepseekToolsApiKey.mockRejectedValueOnce(new Error('keychain locked'));

    expect(await saveToolApiKey('deepseek', 'sk-abc')).toBe(false);
    expect(useSettingsStore.getState().hasDeepseekToolsApiKey).toBe(false);
  });
});

describe('clearToolApiKey', () => {
  it('clears only the requested slot', async () => {
    useSettingsStore.setState({ hasWebSearchApiKey: true, hasDeepseekToolsApiKey: true });

    expect(await clearToolApiKey('deepseek')).toBe(true);

    expect(tauriMock.deleteDeepseekToolsApiKey).toHaveBeenCalledTimes(1);
    expect(tauriMock.deleteWebSearchApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasDeepseekToolsApiKey).toBe(false);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(true);
  });

  it('clears the custom slot without touching the vendor ones', async () => {
    useSettingsStore.setState({
      hasWebSearchApiKey: true,
      hasTavilySearchApiKey: true,
      hasKeenableSearchApiKey: true,
      hasDeepseekToolsApiKey: true,
      hasCustomSearchApiKey: true,
    });

    expect(await clearToolApiKey('custom')).toBe(true);

    expect(tauriMock.deleteCustomSearchApiKey).toHaveBeenCalledTimes(1);
    expect(tauriMock.deleteWebSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.deleteTavilySearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.deleteKeenableSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.deleteDeepseekToolsApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasCustomSearchApiKey).toBe(false);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasDeepseekToolsApiKey).toBe(true);
  });

  it('clears the Tavily slot without touching Brave or Keenable', async () => {
    useSettingsStore.setState({
      hasWebSearchApiKey: true,
      hasTavilySearchApiKey: true,
      hasKeenableSearchApiKey: true,
    });

    expect(await clearToolApiKey('tavily')).toBe(true);

    expect(tauriMock.deleteTavilySearchApiKey).toHaveBeenCalledTimes(1);
    expect(tauriMock.deleteWebSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.deleteKeenableSearchApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasTavilySearchApiKey).toBe(false);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasKeenableSearchApiKey).toBe(true);
  });

  it('clears the custom fetch slot without touching the search ones', async () => {
    useSettingsStore.setState({
      hasCustomSearchApiKey: true,
      hasDeepseekToolsApiKey: true,
      hasCustomFetchApiKey: true,
      hasTavilyFetchApiKey: false,
    });

    expect(await clearToolApiKey('customFetch')).toBe(true);

    expect(tauriMock.deleteCustomFetchApiKey).toHaveBeenCalledTimes(1);
    expect(tauriMock.deleteCustomSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.deleteDeepseekToolsApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasCustomFetchApiKey).toBe(false);
    expect(useSettingsStore.getState().hasCustomSearchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasDeepseekToolsApiKey).toBe(true);
  });

  it('clears the Tavily fetch slot without touching the shared search key', async () => {
    useSettingsStore.setState({
      hasWebSearchApiKey: true,
      hasCustomFetchApiKey: true,
      hasTavilyFetchApiKey: true,
    });

    expect(await clearToolApiKey('tavilyFetch')).toBe(true);

    expect(tauriMock.deleteTavilyFetchApiKey).toHaveBeenCalledTimes(1);
    expect(tauriMock.deleteWebSearchApiKey).not.toHaveBeenCalled();
    expect(tauriMock.deleteCustomFetchApiKey).not.toHaveBeenCalled();
    expect(useSettingsStore.getState().hasTavilyFetchApiKey).toBe(false);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(true);
    expect(useSettingsStore.getState().hasCustomFetchApiKey).toBe(true);
  });

  it('keeps the saved flag when the backend failed to delete', async () => {
    useSettingsStore.setState({ hasWebSearchApiKey: true });
    tauriMock.deleteWebSearchApiKey.mockRejectedValueOnce(new Error('nope'));

    expect(await clearToolApiKey('search')).toBe(false);
    expect(useSettingsStore.getState().hasWebSearchApiKey).toBe(true);
  });
});
