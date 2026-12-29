import { useEffect, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import { llmListModels } from '@/lib/tauri';
import type { ModelInfo } from '@/lib/types';
import type { useChannelEditor } from './useChannelEditor';

// 插件列模型只读取当前包，不使用渠道密钥或请求头。同一修订在宿主里排队时，
// 关闭再打开（手机会重建弹层）仍共用这一次调用；结束后不缓存结果或错误。
const pendingLists = new Map<string, Promise<ModelInfo[]>>();

function listPluginModels(channelId: string, address: string, revision: string) {
  const key = JSON.stringify([address, revision]);
  const existing = pendingLists.get(key);
  if (existing) return existing;
  const request = llmListModels(channelId, address, null).finally(() => {
    pendingLists.delete(key);
  });
  pendingLists.set(key, request);
  return request;
}

/** 旧请求在关闭选择器、切换渠道或更换插件时失效。插件列表由本机返回，不带渠道凭据。 */
export function useChannelModelList(editor: ReturnType<typeof useChannelEditor>) {
  const { draft, draftChannelId, fetchOpen, apiKeyInput, pluginMode, status, canFetch } = editor;
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [models, setModels] = useState<ModelInfo[]>([]);
  const [filter, setFilter] = useState('');
  const [attempt, setAttempt] = useState(0);
  const revision = status?.plugin?.revision;
  const issue = status?.issue;

  useEffect(() => {
    if (fetchOpen) setFilter('');
  }, [fetchOpen]);
  useEffect(() => {
    if (!fetchOpen) return;
    setModels([]);
    if (!canFetch || (pluginMode && !revision)) {
      setLoading(false);
      setError(issue ?? '当前渠道不可用');
      return;
    }
    let active = true;
    setLoading(true);
    setError(null);
    const request = pluginMode && revision
      ? listPluginModels(draftChannelId, draft.baseUrl, revision)
      : llmListModels(draftChannelId, draft.baseUrl.trim() || null, apiKeyInput.trim() || null);
    request
      .then((list) => {
        if (active) setModels([...list].sort((a, b) => a.id.localeCompare(b.id)));
      })
      .catch((err) => {
        if (active) setError(getErrorMessage(err));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => { active = false; };
  }, [fetchOpen, canFetch, issue, revision, attempt, draftChannelId, draft.baseUrl, pluginMode, apiKeyInput]);

  const filterText = filter.trim().toLowerCase();
  const filtered = filterText === ''
    ? models
    : models.filter((m) => m.id.toLowerCase().includes(filterText));
  return {
    loading, error, models, filter, setFilter, filtered, filterText,
    retry: pluginMode && !canFetch ? editor.catalog.reload : () => setAttempt((n) => n + 1),
    fetchingLabel: pluginMode ? '正在读取插件模型…' : '正在从供应商获取…',
    emptyLabel: pluginMode ? '插件未返回任何模型' : '供应商未返回任何模型',
  };
}
