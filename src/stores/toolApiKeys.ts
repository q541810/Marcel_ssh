import { useRef, useState, type ChangeEvent } from 'react';
import * as tauri from '@/lib/tauri';
import { serializeSettings, useSettingsStore } from '@/stores/settingsStore';
import type { WebSearchApiProvider } from '@/lib/types';

/**
 * 联网工具的 API Key 槽位——桌面与移动端设置页共用这一份，后端 keychain 的槽位与之一一对应。
 *
 * - `search`：Brave 搜索的 Key（后端 `web_search_api_key`，历史账号名不变）。
 * - `tavily`：Tavily 搜索的 Key（后端 `tavily_search_api_key`）。**留空** = 走官方 keyless 免 Key 额度。
 * - `keenable`：Keenable 搜索的 Key（后端 `keenable_search_api_key`）。**留空** = 走官方公开接口（按 IP 限速）。
 * - `deepseek`：DeepSeek 的网页搜索与网页获取共用的 Key（后端 `deepseek_tools_api_key`）。
 * - `custom`：用户自备搜索服务的 Key（后端 `custom_search_api_key`），**可以不填**。
 * - `customFetch`：用户自备网页获取服务的 Key（后端 `custom_fetch_api_key`），**可以不填**；
 *   与 `custom` 分开，两个服务各指向各的地址，共用就是把一个服务的凭据发给另一个。
 * - `tavilyFetch`：Tavily 官方网页提取的 Key（后端 `tavily_fetch_api_key`）。**留空时**后端只在
 *   搜索提供商恰好是 Tavily 时沿用 `tavily` 槽位的那把。
 *
 * 槽位分开是刻意的：每家提供商的 Key 独立存放，切换提供商不需要重新填。
 * 「搜索提供商」与「网页获取方式」是两个互不相干的设置，若共用一份，
 * 选了 Brave 搜索 + DeepSeek 获取的人，Brave 的 Key 会被原样发给 DeepSeek；自定义地址同理，
 * 它的 Key 绝不能是别家官方的 Key，否则切到自定义就等于把官方 Key 交给一个任意主机。
 */
export type ToolApiKeySlot =
  | 'search'
  | 'tavily'
  | 'keenable'
  | 'deepseek'
  | 'custom'
  | 'customFetch'
  | 'tavilyFetch';

/** 搜索 API 提供商用哪个槽位。与后端 `web_search::search_api_key` 必须一致。 */
export function searchProviderKeySlot(provider: WebSearchApiProvider): ToolApiKeySlot {
  switch (provider) {
    case 'brave':
      return 'search';
    case 'tavily':
      return 'tavily';
    case 'keenable':
      return 'keenable';
    case 'deepseek':
      return 'deepseek';
    case 'custom':
      return 'custom';
  }
}

/** 该槽位当前是否已存了 Key（只是布尔，原始 Key 永不回传前端）。 */
export function useHasToolApiKey(slot: ToolApiKeySlot): boolean {
  return useSettingsStore((s) => {
    if (slot === 'tavily') return s.hasTavilySearchApiKey;
    if (slot === 'keenable') return s.hasKeenableSearchApiKey;
    if (slot === 'deepseek') return s.hasDeepseekToolsApiKey;
    if (slot === 'custom') return s.hasCustomSearchApiKey;
    if (slot === 'customFetch') return s.hasCustomFetchApiKey;
    if (slot === 'tavilyFetch') return s.hasTavilyFetchApiKey;
    return s.hasWebSearchApiKey;
  });
}

/** 空白、旧版掩码和退格后剩下的星号都不能覆盖已保存的 Key。 */
export async function saveToolApiKey(slot: ToolApiKeySlot, raw: string): Promise<boolean> {
  const trimmed = raw.trim();
  if (!trimmed || /^\*+$/.test(trimmed) || trimmed.includes('******')) return false;
  return serializeSettings(async () => {
    try {
      if (slot === 'tavily') {
        await tauri.saveTavilySearchApiKey(trimmed);
        useSettingsStore.setState({ hasTavilySearchApiKey: true });
      } else if (slot === 'keenable') {
        await tauri.saveKeenableSearchApiKey(trimmed);
        useSettingsStore.setState({ hasKeenableSearchApiKey: true });
      } else if (slot === 'deepseek') {
        await tauri.saveDeepseekToolsApiKey(trimmed);
        useSettingsStore.setState({ hasDeepseekToolsApiKey: true });
      } else if (slot === 'customFetch') {
        await tauri.saveCustomFetchApiKey(trimmed);
        useSettingsStore.setState({ hasCustomFetchApiKey: true });
      } else if (slot === 'tavilyFetch') {
        await tauri.saveTavilyFetchApiKey(trimmed);
        useSettingsStore.setState({ hasTavilyFetchApiKey: true });
      } else if (slot === 'custom') {
        await tauri.saveCustomSearchApiKey(trimmed);
        useSettingsStore.setState({ hasCustomSearchApiKey: true });
      } else {
        await tauri.saveWebSearchApiKey(trimmed);
        useSettingsStore.setState({ hasWebSearchApiKey: true });
      }
      return true;
    } catch {
      // 不打印或回显可能包含输入内容的密钥链错误，交给输入框提示。
      return false;
    }
  });
}

/** 清除该槽位的 Key。返回是否真的清除了。 */
export async function clearToolApiKey(slot: ToolApiKeySlot): Promise<boolean> {
  return serializeSettings(async () => {
    try {
      if (slot === 'tavily') {
        await tauri.deleteTavilySearchApiKey();
        useSettingsStore.setState({ hasTavilySearchApiKey: false });
      } else if (slot === 'keenable') {
        await tauri.deleteKeenableSearchApiKey();
        useSettingsStore.setState({ hasKeenableSearchApiKey: false });
      } else if (slot === 'deepseek') {
        await tauri.deleteDeepseekToolsApiKey();
        useSettingsStore.setState({ hasDeepseekToolsApiKey: false });
      } else if (slot === 'customFetch') {
        await tauri.deleteCustomFetchApiKey();
        useSettingsStore.setState({ hasCustomFetchApiKey: false });
      } else if (slot === 'tavilyFetch') {
        await tauri.deleteTavilyFetchApiKey();
        useSettingsStore.setState({ hasTavilyFetchApiKey: false });
      } else if (slot === 'custom') {
        await tauri.deleteCustomSearchApiKey();
        useSettingsStore.setState({ hasCustomSearchApiKey: false });
      } else {
        await tauri.deleteWebSearchApiKey();
        useSettingsStore.setState({ hasWebSearchApiKey: false });
      }
      return true;
    } catch {
      return false;
    }
  });
}

/** 桌面和手机共用。已保存状态只放在提示文字里，输入框里只有用户这次输入的内容。 */
export function useToolApiKeyInput(slot: ToolApiKeySlot, placeholder: string) {
  const hasKey = useHasToolApiKey(slot);
  const [draft, setDraft] = useState('');
  const [error, setError] = useState('');
  const revision = useRef(0);

  async function commit(clear: boolean) {
    if (!clear && !draft.trim()) {
      setDraft('');
      return;
    }
    const current = ++revision.current;
    if (clear) setDraft('');
    setError('');
    // 保存、清除和同步刷新共用设置队列。延迟返回的旧状态不能盖掉后一次操作。
    const success = await (clear ? clearToolApiKey(slot) : saveToolApiKey(slot, draft));
    // 写入期间用户可能已经开始输入下一把 Key。
    if (current !== revision.current) return;
    if (success) setDraft('');
    else setError(clear ? '清除失败，请重试' : '保存失败，请检查 API Key 后重试');
  }

  return {
    hasKey,
    error,
    clear: () => void commit(true),
    input: {
      value: draft,
      placeholder: hasKey ? '已保存，输入新 Key 可覆盖' : placeholder,
      'aria-invalid': !!error,
      onChange: (event: ChangeEvent<HTMLInputElement>) => {
        revision.current++;
        setError('');
        setDraft(event.target.value);
      },
      onBlur: () => void commit(false),
    },
  };
}
