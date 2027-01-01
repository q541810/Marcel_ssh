import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { useSettingsActions } from '@/hooks/SettingsActionsContext';
import { useSettingsStore } from '@/stores/settingsStore';
import { type HeaderPair, headersToPairs, pairsToHeaders } from '@/lib/channelHeaders';
import type { ChannelCredentialDraft } from '@/lib/channelCredentials';
import { getErrorMessage } from '@/lib/errors';
import { deepEqual } from '@/lib/settingsMerge';
import {
  API_PROTOCOL_PLUGIN,
  channelApiProtocol,
  duplicateChannelName,
  isPluginAddress,
  isPluginChannel,
  mergeChannelModels,
  modelsOfChannel,
  newId,
  pluginChannelId,
  pluginChannelUrl,
  removeChannel,
} from '@/lib/llmRegistry';
import { getLlmChannelHeaders } from '@/lib/tauri';
import type { ApiProtocol, ChannelConfig, LlmRegistry, ModelEntry } from '@/lib/types';
import { modelPluginOptions, pluginChannelStatus, useModelPlugins } from '@/lib/useModelPlugins';

interface ChannelDraft {
  name: string;
  baseUrl: string;
  apiProtocol: ApiProtocol;
  responsesWs?: ChannelConfig['responsesWs'];
  enabled: boolean;
  models: ModelEntry[];
}

export interface ChannelEditActions {
  onSave: (channel: ChannelConfig, models: ModelEntry[], edit?: ChannelCredentialDraft) => void | Promise<void>;
  onDelete?: (channel: ChannelConfig, credentialVersion?: number) => void | Promise<void>;
}

/** 桌面、手机和引导共用提交入口。只有明确确认删除才附带删除意图。 */
export function channelEditActions(
  registry: LlmRegistry,
  update: ReturnType<typeof useSettingsActions>['update'],
): Required<ChannelEditActions> {
  return {
    onSave: (channel, models, edit) =>
      update({ llmRegistry: mergeChannelModels(registry, channel, models) }, edit ? [edit] : []),
    onDelete: ({ id }, credentialVersion) =>
      update({ llmRegistry: removeChannel(registry, id) }, [{ channelId: id, removed: true, credentialVersion }]),
  };
}

interface EditorProps extends ChannelEditActions {
  open: boolean;
  channel?: ChannelConfig;
  registry: LlmRegistry;
  hasKey: boolean;
  pending?: ChannelCredentialDraft;
  persisted?: boolean;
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

/** 桌面和手机的渠道草稿。直接连接和每个插件供应商各保留一份模型草稿，避免切换
 * 来源后把前一个服务的模型参数带过去。普通渠道的密钥和请求头只走直接连接分支。 */
export function useChannelEditor({
  open, channel, registry, hasKey, onSave, onDelete, onClose, pending, persisted = true,
}: EditorProps) {
  const [draft, setDraft] = useState(() => initialDraft(channel));
  const [draftChannelId, setDraftChannelId] = useState(channel?.id ?? '');
  const drafts = useRef(new Map<string, ChannelDraft>());
  const [apiKeyInput, setApiKeyInput] = useState('');
  const [clearKey, setClearKey] = useState(false);
  const [headerPairs, setHeaderPairs] = useState<HeaderPair[]>([]);
  const [headerState, setHeaderState] = useState<'loading' | 'failed' | 'ready'>('ready');
  const headersRead = useRef(false);
  const headerRequest = useRef<symbol | null>(null);
  const savedHeaders = useRef<Record<string, string> | undefined>({});
  const [error, setError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [saving, setSaving] = useState(false);
  const submitting = useRef<symbol | null>(null);
  // 别的渠道有更新时不要丢掉正在输入的值，只在本次打开时取一份起始快照。
  const source = useRef({ registry, pending, persisted });
  source.current = { registry, pending, persisted };
  const initialModels = useRef<ModelEntry[]>([]);
  const initialVersion = useRef<number>();
  const [modelEditor, setModelEditor] = useState<{ open: boolean; initial?: ModelEntry; preset?: string }>({
    open: false,
  });
  const [fetchOpen, setFetchOpen] = useState(false);

  const pluginMode = isPluginChannel(channel) || draft.apiProtocol === API_PROTOCOL_PLUGIN;
  const recovery = useSettingsStore((s) => (
    open && channel && persisted && !pluginMode ? s.channelRecovery[channel.id] : undefined
  ));
  const needConfirmKey = !!recovery?.needConfirmKey;
  const needConfirmHeaders = !!recovery?.needConfirmHeaders;
  const currentVersion = useSettingsStore((s) => channel ? s.channelCredentialVersions[channel.id] ?? 0 : 0);
  const recoveryConflict = recovery && initialVersion.current !== undefined && initialVersion.current !== currentVersion
    ? pending ? '凭据已变化。请在设置页点「撤销」放弃未保存的更改，再重新编辑渠道。'
      : '凭据已变化。请关闭后重新打开此渠道，再核对凭据。'
    : null;
  const catalog = useModelPlugins(open && pluginMode);
  const pluginOptions = useMemo(() => modelPluginOptions(channel ? null : catalog.plugins), [channel, catalog.plugins]);
  const status = pluginMode && (channel || draft.baseUrl) ? pluginChannelStatus(draft, catalog) : null;
  const reserved = !pluginMode && isPluginAddress(draft.baseUrl);
  const canFetch = pluginMode ? !!status?.canList : !reserved;

  const loadHeaders = useCallback((id: string) => {
    const token = Symbol();
    headerRequest.current = token;
    headersRead.current = false;
    setHeaderState('loading');
    getLlmChannelHeaders(id)
      .then((headers) => {
        if (headerRequest.current !== token) return;
        // 只有确实读到一个头映射时，空对象才可代表明确的「没有自定义头」。
        if (!headers || typeof headers !== 'object' || Array.isArray(headers)
          || Object.values(headers).some((value) => typeof value !== 'string')) {
          setHeaderState('failed');
          return;
        }
        headersRead.current = true;
        savedHeaders.current = headers;
        setHeaderPairs(headersToPairs(savedHeaders.current));
        setHeaderState('ready');
      })
      .catch(() => {
        if (headerRequest.current === token) setHeaderState('failed');
      });
  }, []);

  useEffect(() => {
    if (!open) return;
    const { registry: current, pending: edit, persisted: saved } = source.current;
    initialModels.current = channel ? modelsOfChannel(current, channel.id) : [];
    initialVersion.current = channel && saved
      ? edit?.credentialVersion ?? useSettingsStore.getState().channelCredentialVersions[channel.id] ?? 0
      : undefined;
    setDraft({ ...initialDraft(channel), models: initialModels.current });
    setDraftChannelId(channel?.id ?? newId());
    setError(null);
    setConfirmDelete(false);
    setModelEditor({ open: false });
    setFetchOpen(false);
    setSaving(false);
    if (channel && !isPluginChannel(channel)) {
      const changes = edit?.channelId === channel.id && edit.baseUrl === channel.baseUrl ? edit : undefined;
      setApiKeyInput(changes?.apiKey ?? '');
      setClearKey(!!changes?.clearApiKey);
      if (changes?.headers !== undefined) {
        // 暂存过的请求头必须继续提交，包含用户已明确清空的 {}。
        headersRead.current = changes.credentialVersion !== undefined;
        savedHeaders.current = undefined;
        setHeaderPairs(headersToPairs(changes.headers));
      } else if (saved) {
        loadHeaders(channel.id);
      }
    }
    const cache = drafts.current;
    return () => {
      headerRequest.current = null;
      headersRead.current = false;
      submitting.current = null;
      cache.clear();
      setApiKeyInput('');
      setClearKey(false);
      savedHeaders.current = {};
      setHeaderPairs([]);
      setHeaderState('ready');
    };
  }, [open, channel, loadHeaders]);

  function switchSource(plugin: boolean, id?: string) {
    if (channel) return;
    const selected = pluginOptions.find((option) => option.value === id);
    if (id && !selected) return;
    // 切回「本机插件」时恢复上次选择。同一插件的不同供应商也各自保留名称和模型。
    drafts.current.set(pluginMode ? 'plugin' : 'direct', draft);
    if (pluginMode && draft.baseUrl) drafts.current.set(draft.baseUrl, draft);
    if (plugin && id && selected) {
      const address = pluginChannelUrl(id);
      // 首次选择插件前，用户可能已经手填了名称或模型，绑定时保留。
      const source = pluginMode && !draft.baseUrl ? draft : initialDraft();
      setDraft(drafts.current.get(address) ?? {
        ...source, apiProtocol: API_PROTOCOL_PLUGIN, baseUrl: address,
        name: source.name || selected.label,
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

  async function submit(change: () => void | Promise<void>) {
    if (submitting.current) return;
    if (recoveryConflict) return setError(recoveryConflict);
    if (channel && (
      !deepEqual(channel, registry.channels.find((item) => item.id === channel.id))
      || !deepEqual(initialModels.current, modelsOfChannel(registry, channel.id))
    )) {
      setError('此渠道已在其他位置更改，请关闭后重新打开。');
      return;
    }
    const request = Symbol();
    submitting.current = request;
    setSaving(true);
    setError(null);
    try {
      await change();
      if (submitting.current === request) onClose();
    } catch (err) {
      if (submitting.current === request) setError(getErrorMessage(err));
    } finally {
      if (submitting.current === request) {
        submitting.current = null;
        setSaving(false);
      }
    }
  }

  function handleDelete() {
    if (!channel || !onDelete) return;
    if (!confirmDelete) {
      setError(null);
      return setConfirmDelete(true);
    }
    void submit(() => onDelete(channel, initialVersion.current));
  }

  function handleSave() {
    setConfirmDelete(false);
    if (recoveryConflict) return setError(recoveryConflict);
    const name = draft.name.trim();
    const baseUrl = pluginMode ? draft.baseUrl : draft.baseUrl.trim();
    if (!name) return setError('渠道名称不能为空');
    const dup = duplicateChannelName(registry, name, channel?.id);
    if (dup) return setError(`渠道名「${dup}」已存在`);
    const next: ChannelConfig = {
      ...(channel ?? { id: draftChannelId }),
      name, baseUrl, enabled: draft.enabled, apiProtocol: draft.apiProtocol,
    };
    if (pluginMode) {
      if (draft.apiProtocol !== API_PROTOCOL_PLUGIN || !pluginChannelId(baseUrl)) {
        return setError(channel ? '插件绑定无效，请重新添加渠道' : '请选择模型插件');
      }
      // 已配置渠道允许在其他设备未安装插件时改名、停用和管理原有模型。
      if (!channel && !status?.canList) return setError(status?.issue ?? '请先选择可用插件');
      return submit(() =>
        onSave({ id: next.id, name, baseUrl, enabled: next.enabled, apiProtocol: API_PROTOCOL_PLUGIN }, draft.models),
      );
    }
    if (reserved) return setError('这是本机插件的保留地址，请新建插件渠道');
    if (!baseUrl) return setError('Base URL 不能为空，请填写 OpenAI 兼容端点');
    if (!/^https?:\/\//.test(baseUrl)) return setError('Base URL 须以 http:// 或 https:// 开头');
    next.responsesWs = draft.responsesWs;
    const newKey = apiKeyInput.trim();
    if (needConfirmKey && !newKey && !clearKey) {
      return setError('请重新输入 API Key，或点击「清空密钥」。');
    }
    if (needConfirmHeaders && (headerState !== 'ready' || !headersRead.current)) {
      return setError('请先读取并核对自定义请求头。');
    }
    delete next.apiKey;
    // 仅在用户点「保存渠道」且已读到原值时，才允许以未修改的请求头确认上次中断。
    const edit: ChannelCredentialDraft = { channelId: next.id, baseUrl };
    if (initialVersion.current !== undefined) edit.credentialVersion = initialVersion.current;
    if (newKey) edit.apiKey = newKey;
    else if (clearKey && (hasKey || needConfirmKey)) edit.clearApiKey = true;
    if (headerState === 'ready') {
      const headers = pairsToHeaders(headerPairs);
      if (needConfirmHeaders || !deepEqual(headers, savedHeaders.current)) edit.headers = headers;
    }
    return submit(() => onSave(next, draft.models, edit));
  }

  return {
    draft, setDraft, draftChannelId, setLocalModels, modelEditor, setModelEditor,
    fetchOpen: open && fetchOpen, setFetchOpen, canFetch, error, setError, confirmDelete, setConfirmDelete, handleSave,
    isNew: !channel, pluginMode, pluginOptions, catalog, status, reserved, switchSource, saving, handleDelete,
    deleteNotice: confirmDelete && persisted && !pluginMode
      ? '删除生效后，该渠道的模型、密钥和自定义请求头都会被删除。其他同步设备也会清理，即使没开机密同步。'
      : null,
    // 插件来源的调用方拿不到普通渠道的 Key 或请求头草稿。
    apiKeyInput: pluginMode ? '' : apiKeyInput,
    headerPairs: pluginMode ? [] : headerPairs,
    setApiKeyInput, clearKey, setClearKey, hasKey: !pluginMode && hasKey,
    headerState, setHeaderPairs, needConfirmKey, needConfirmHeaders, recoveryConflict,
    retryHeaders: () => {
      if (channel && !pluginMode && headerState === 'failed') {
        setError(null);
        loadHeaders(channel.id);
      }
    },
  };
}
