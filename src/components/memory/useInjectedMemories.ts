import { useEffect, useMemo, useReducer, useState } from 'react';
import { getErrorMessage } from '@/lib/errors';
import { subscribePluginChanges } from '@/lib/localPlugins';
import * as memoryApi from '@/lib/memoryApi';
import type { InjectedMemories } from '@/lib/memory';
import { useMemoryStore } from '@/stores/memoryStore';
import { useSettingsStore } from '@/stores/settingsStore';

function indicator(data: InjectedMemories | null, error: string | null) {
  if (error) return { title: '无法读取记忆状态', label: '读取失败', badge: '!' };
  if (!data) return { title: '正在读取记忆状态', label: '读取中…', badge: '' };
  if (!data.enabled) return { title: '长期记忆已关闭', label: '已关闭', badge: '' };
  if (data.provider?.pluginId) {
    return data.provider.revision
      ? { title: '使用记忆插件', label: '插件记忆', badge: '插件' }
      : { title: '记忆插件已失效', label: '插件失效', badge: '失效' };
  }
  const count = data.items.length;
  return { title: `这段对话带着 ${count} 条记忆`, label: `${count} 条`, badge: count || '' };
}

/**
 * 预览只读宿主快照。切换会话、记忆库、账号或授权后，立即隐藏旧内容并丢弃晚到的响应。
 * 插件模式下宿主只返回绑定状态，不运行插件。
 */
export function useInjectedMemories(conversationId: string | null, sessionId: string | null) {
  const revision = useMemoryStore((s) => s.revision);
  const enabled = useSettingsStore((s) => s.settings.memorySettings?.enabled);
  const [generation, retry] = useReducer((n: number) => n + 1, 0);
  const request = useMemo(
    () => ({ conversationId, sessionId, enabled, generation }),
    [conversationId, sessionId, enabled, generation],
  );
  const [snapshot, setSnapshot] = useState<{
    request: typeof request;
    data: InjectedMemories | null;
    error: string | null;
  } | null>(null);

  useEffect(() => {
    useMemoryStore.getState().init();
    return subscribePluginChanges(() => retry());
  }, []);

  useEffect(() => {
    let alive = true;
    memoryApi
      .memoryConversationInjected(request.conversationId, request.sessionId)
      .then((data) => {
        if (!alive) return;
        if (data.providerUnavailable) {
          setSnapshot({ request, data: null, error: '暂时无法确认当前记忆库，请重新读取。' });
        } else {
          setSnapshot({ request, data, error: null });
        }
      })
      .catch((e) => {
        if (alive) setSnapshot({ request, data: null, error: getErrorMessage(e) });
      });
    return () => {
      alive = false;
    };
  }, [request, revision]);

  const { data, error } = snapshot?.request === request ? snapshot : { data: null, error: null };
  return { data, error, retry, indicator: indicator(data, error) };
}
