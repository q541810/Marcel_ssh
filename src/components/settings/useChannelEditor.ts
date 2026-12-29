import { useEffect, useRef, useState } from 'react';
import { type HeaderPair, headersToPairs, pairsToHeaders } from '@/lib/channelHeaders';
import { getErrorMessage } from '@/lib/errors';
import {
  API_PROTOCOL_PLUGIN,
  channelApiProtocol,
  duplicateChannelName,
  isPluginAddress,
  isPluginChannel,
  modelsOfChannel,
  newId,
  pluginChannelId,
  pluginChannelUrl,
} from '@/lib/llmRegistry';
import { isModelPluginEnabled } from '@/lib/localPlugins';
import { deleteLlmChannelApiKey, getLlmChannelHeaders, saveLlmChannelHeaders } from '@/lib/tauri';
import type { ApiProtocol, ChannelConfig, LlmRegistry, ModelEntry } from '@/lib/types';
import { pluginChannelStatus, useModelPlugins } from '@/lib/useModelPlugins';
import { useSettingsStore } from '@/stores/settingsStore';

interface ChannelDraft {
  name: string;
  baseUrl: string;
  apiProtocol: ApiProtocol;
  responsesWs?: ChannelConfig['responsesWs'];
  enabled: boolean;
  models: ModelEntry[];
}

interface EditorProps {
  open: boolean;
  channel?: ChannelConfig;
  registry: LlmRegistry;
  hasKey: boolean;
  onSave: (channel: ChannelConfig, models: ModelEntry[]) => void;
  onClose: () => void;
}

function initialDraft(channel?: ChannelConfig): ChannelDraft {
  return {
    name: channel?.name ?? '',
    baseUrl: channel?.baseUrl ?? '',
    apiProtocol: channelApiProtocol(channel),
    responsesWs: channel?.responsesWs,
    enabled: channel?.enabled ?? true,
    models: [],
  };
}

/** 桌面和手机的渠道草稿。直接连接和每个本机插件各保留一份模型草稿，避免切换
 * 来源后把前一个服务的模型参数带过去。普通渠道的密钥和请求头只走直接连接分支。 */
export function useChannelEditor({ open, channel, registry, hasKey, onSave, onClose }: EditorProps) {
  const [draft, setDraft] = useState(() => initialDraft(channel));
  const [draftChannelId, setDraftChannelId] = useState(channel?.id ?? '');
  const drafts = useRef(new Map<string, ChannelDraft>());
  const [apiKeyInput, setApiKeyInput] = useState('');
  const [clearKey, setClearKey] = useState(false);
  const [headerPairs, setHeaderPairs] = useState<HeaderPair[]>([]);
  const headersEdited = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [modelEditor, setModelEditor] = useState<{ open: boolean; initial?: ModelEntry; preset?: string }>({
    open: false,
  });
  const [fetchOpen, setFetchOpen] = useState(false);

  const pluginMode = isPluginChannel(channel) || draft.apiProtocol === API_PROTOCOL_PLUGIN;
  const catalog = useModelPlugins(open && pluginMode);
  const status = pluginMode && (channel || draft.baseUrl) ? pluginChannelStatus(draft, catalog) : null;
  const reserved = !pluginMode && isPluginAddress(draft.baseUrl);
  const canFetch = pluginMode ? !!status?.canList : !reserved;

  useEffect(() => {
    if (!open) return;
    setDraft({
      ...initialDraft(channel),
      models: channel ? modelsOfChannel(registry, channel.id) : [],
    });
    setDraftChannelId(channel?.id ?? newId());
    setError(null);
    setConfirmDelete(false);
    setModelEditor({ open: false });
    setFetchOpen(false);
    let alive = true;
    if (channel && !isPluginChannel(channel)) {
      getLlmChannelHeaders(channel.id)
        .then((headers) => {
          if (alive && !headersEdited.current) setHeaderPairs(headersToPairs(headers ?? {}));
        })
        .catch(() => {
          if (alive) console.warn('读取渠道自定义请求头失败');
        });
    }
    const cache = drafts.current;
    return () => {
      alive = false;
      cache.clear();
      setApiKeyInput('');
      setClearKey(false);
      headersEdited.current = false;
      setHeaderPairs([]);
    };
  }, [open, channel, registry]);

  function switchSource(plugin: boolean, id?: string) {
    if (channel) return;
    const selected = catalog.plugins?.find((p) => p.manifest.id === id);
    if (id && (!selected || !isModelPluginEnabled(selected))) return;
    // 切回「本机插件」时恢复上次选择。每个插件仍有自己的名称和模型。
    drafts.current.set(pluginMode ? 'plugin' : 'direct', draft);
    if (pluginMode && draft.baseUrl) drafts.current.set(draft.baseUrl, draft);
    if (plugin && id && selected) {
      const address = pluginChannelUrl(id);
      // 首次选择插件前，用户可能已经手填了名称或模型，绑定时保留。
      const source = pluginMode && !draft.baseUrl ? draft : initialDraft();
      setDraft(drafts.current.get(address) ?? {
        ...source, apiProtocol: API_PROTOCOL_PLUGIN, baseUrl: address,
        name: source.name || selected.manifest.name,
      });
    } else {
      setDraft(drafts.current.get(plugin ? 'plugin' : 'direct') ?? {
        ...initialDraft(), ...(plugin ? { apiProtocol: API_PROTOCOL_PLUGIN } : {}),
      });
    }
    setError(null);
  }

  function setLocalModels(update: (models: ModelEntry[]) => ModelEntry[]) {
    setDraft((current) => ({ ...current, models: update(current.models) }));
  }

  async function handleSave() {
    const name = draft.name.trim();
    const baseUrl = pluginMode ? draft.baseUrl : draft.baseUrl.trim();
    if (!name) return setError('渠道名称不能为空');
    const dup = duplicateChannelName(registry, name, channel?.id);
    if (dup) return setError(`渠道名「${dup}」已存在`);
    const next: ChannelConfig = {
      ...(channel ?? { id: draftChannelId, apiKey: '' }),
      name, baseUrl, enabled: draft.enabled, apiProtocol: draft.apiProtocol,
    };
    if (pluginMode) {
      if (draft.apiProtocol !== API_PROTOCOL_PLUGIN || !pluginChannelId(baseUrl)) {
        return setError(channel ? '插件绑定无效，请重新添加渠道' : '请选择模型插件');
      }
      // 已配置渠道允许在其他设备未安装插件时改名、停用和管理原有模型。
      if (!channel && !status?.canList) return setError(status?.issue ?? '请先选择可用插件');
      onSave({ id: next.id, name, baseUrl, enabled: next.enabled, apiProtocol: API_PROTOCOL_PLUGIN }, draft.models);
      onClose();
      return;
    }
    if (reserved) return setError('这是本机插件的保留地址，请新建插件渠道');
    if (!baseUrl) return setError('Base URL 不能为空，请填写 OpenAI 兼容端点');
    if (!/^https?:\/\//.test(baseUrl)) return setError('Base URL 须以 http:// 或 https:// 开头');
    next.responsesWs = draft.responsesWs;
    const newKey = apiKeyInput.trim();
    if (newKey || (clearKey && hasKey)) {
      if (!newKey) {
        try {
          await deleteLlmChannelApiKey(next.id);
        } catch (err) {
          return setError(`删除已保存的密钥失败：${getErrorMessage(err)}`);
        }
      }
      next.apiKey = newKey;
      useSettingsStore.setState((s) => ({
        channelKeyStatus: { ...s.channelKeyStatus, [next.id]: !!newKey },
      }));
    }
    // 读头还没返回或密钥链暂时不可用时，保存其他字段不能清空原有请求头。
    if (headersEdited.current) {
      saveLlmChannelHeaders(next.id, pairsToHeaders(headerPairs)).catch(() => {
        // IPC 错误可能包含请求头原文。
        console.error('保存渠道自定义请求头失败');
      });
    }
    onSave(next, draft.models);
    onClose();
  }

  return {
    draft, setDraft, draftChannelId, setLocalModels, modelEditor, setModelEditor,
    fetchOpen: open && fetchOpen, setFetchOpen, canFetch, error, setError, confirmDelete, setConfirmDelete, handleSave,
    isNew: !channel, pluginMode, catalog, status, reserved, switchSource,
    // 插件来源的调用方拿不到普通渠道的 Key 或请求头草稿。
    apiKeyInput: pluginMode ? '' : apiKeyInput,
    headerPairs: pluginMode ? [] : headerPairs,
    setApiKeyInput, clearKey, setClearKey, hasKey: !pluginMode && hasKey,
    setHeaderPairs: (pairs: HeaderPair[]) => {
      headersEdited.current = true;
      setHeaderPairs(pairs);
    },
  };
}
