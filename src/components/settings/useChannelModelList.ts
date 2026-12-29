import { useEffect, useRef, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import { newId } from '@/lib/llmRegistry';
import { cancelPendingPluginRequest } from '@/lib/localPlugins';
import { llmListModels } from '@/lib/tauri';
import type { ModelInfo } from '@/lib/types';
import type { useChannelEditor } from './useChannelEditor';

// 同一修订的列表共用一次调用，结束后不缓存结果或错误。旧版纯本机列表在关闭后
// 仍能被重开弹层复用；可访问服务的列表在最后一个使用者离开时撤销。
interface Listing {
  request: Promise<ModelInfo[]>;
  requestId?: string;
  users: number;
}
const pendingLists = new Map<string, Listing>();

function listPluginModels(channelId: string, address: string, revision: string, services: boolean) {
  // 服务插件还要核对本机渠道绑定，其他渠道不能沿用当前渠道的校验结果。
  const key = JSON.stringify(services ? [address, revision, channelId] : [address, revision]);
  let entry = pendingLists.get(key);
  if (!entry) {
    const requestId = services ? newId() : undefined;
    const pending = requestId
      ? llmListModels(channelId, address, null, { revision, requestId })
      : llmListModels(channelId, address, null);
    const request = pending.finally(() => {
      if (pendingLists.get(key) === entry) pendingLists.delete(key);
    });
    entry = { users: 0, request, requestId };
    pendingLists.set(key, entry);
  }
  const listing = entry;
  listing.users++;
  return {
    request: listing.request,
    release() {
      if (--listing.users || !listing.requestId) return;
      // 同一个提交里 React 严格模式会先清理再挂载，等这一轮结束后才发取消。
      queueMicrotask(() => {
        if (listing.users || pendingLists.get(key) !== listing || !listing.requestId) return;
        pendingLists.delete(key);
        cancelPendingPluginRequest(listing.requestId, listing.request);
      });
    },
  };
}

/** 旧请求在关闭选择器、切换渠道或更换插件时失效。 */
export function useChannelModelList(editor: ReturnType<typeof useChannelEditor>) {
  const { draft, draftChannelId, fetchOpen, apiKeyInput, pluginMode, status, canFetch } = editor;
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [models, setModels] = useState<ModelInfo[]>([]);
  const [filter, setFilter] = useState('');
  const [attempt, setAttempt] = useState(0);
  const last = useRef<{ target: string; services: boolean; attempt: number; interrupted: boolean } | null>(null);
  const revision = status?.plugin?.revision;
  const services = !!status?.plugin?.manifest.services;
  // 缺密钥或提示重新登录时仍允许读取无需账号的列表。提示变化不能触发重试。
  const issue = canFetch ? null : status?.issue;
  const recheckAccount = status?.plugin?.manifest.services?.accounts ? editor.catalog.recheckAccount : null;

  useEffect(() => {
    if (fetchOpen) setFilter('');
  }, [fetchOpen]);
  useEffect(() => {
    if (!fetchOpen) {
      last.current = null;
      return;
    }
    setModels([]);
    if (!canFetch || (pluginMode && !revision)) {
      if (last.current) last.current.interrupted = true;
      setLoading(false);
      setError(issue ?? '当前渠道不可用');
      return;
    }
    // 旧版列表是本机操作，允许在刷新配置后重读。涉及网络时，首次点击只授权当时
    // 的包和账号。即便面板仍开着，也不能自动向变更后的服务重新发起请求。
    const target = JSON.stringify([draftChannelId, draft.baseUrl, revision]);
    const previous = last.current;
    if (previous?.attempt === attempt && (previous.services || services) &&
        (previous.target !== target || previous.interrupted)) {
      setLoading(false);
      setError('插件或账号状态已更改，请核对服务后重试。');
      return;
    }
    last.current = pluginMode ? { target, services, attempt, interrupted: false } : null;
    let active = true;
    setLoading(true);
    setError(null);
    const listing = pluginMode && revision
      ? listPluginModels(draftChannelId, draft.baseUrl, revision, services)
      : null;
    const request = listing?.request ??
      llmListModels(draftChannelId, draft.baseUrl.trim() || null, apiKeyInput.trim() || null);
    request
      .then((list) => {
        if (active) setModels([...list].sort((a, b) => a.id.localeCompare(b.id)));
      })
      .catch((err) => {
        if (!active) return;
        setError(getErrorMessage(err));
        recheckAccount?.();
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
      listing?.release();
    };
  }, [fetchOpen, canFetch, issue, revision, attempt, draftChannelId, draft.baseUrl, pluginMode, apiKeyInput, recheckAccount, services]);

  const filterText = filter.trim().toLowerCase();
  const filtered = filterText === ''
    ? models
    : models.filter((m) => m.id.toLowerCase().includes(filterText));
  return {
    loading, error, models, filter, setFilter, filtered, filterText,
    retry: () => {
      if (pluginMode && !canFetch) editor.catalog.reload();
      setAttempt((n) => n + 1);
    },
    fetchingLabel: pluginMode ? '正在读取插件模型…' : '正在从供应商获取…',
    emptyLabel: pluginMode ? '插件未返回任何模型' : '供应商未返回任何模型',
  };
}
