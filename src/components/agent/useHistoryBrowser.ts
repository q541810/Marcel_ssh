import { useCallback, useEffect, useMemo, useState } from 'react';
import { useConnectionStore } from '@/stores/connectionStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useConversationStore } from '@/stores/conversationStore';
import { useConversationHistoryStore as useHistory } from '@/stores/conversationHistoryManager';
import { useLinuxStore } from '@/stores/linuxStore';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { formatNameWithAddress } from '@/lib/privacy';
import { orphanSearchLabel } from '@/lib/orphanConversations';
import { hasSearch } from '@/stores/historySearch';

// 只在打开的历史界面挂载。设置页、Agent 和其他保活页不能互相清空搜索。
export function useHistoryBrowser(fromAgent: boolean, currentOnly = false) {
  const connections = useConnectionStore((s) => s.connections);
  const environments = useLinuxStore((s) => s.runtime?.environments);
  const privacy = usePrivacyMode();
  const orphans = useHistory((s) => s.orphanGroups);
  const filter = useHistory((s) => s.filter);
  const query = useHistory((s) => s.searchInput);
  const results = useHistory((s) => s.searchResults);
  const more = useHistory((s) => s.moreResults);
  const busy = useHistory((s) => s.loadingSearch);
  const error = useHistory((s) => s.searchError);
  const archived = useHistory((s) => s.showArchived);
  const [origin] = useState(() => {
    const session = useSessionStore.getState();
    const current = session.sessions[session.activeSessionId ?? ''];
    const activeId = useConversationStore.getState().activeConversationId;
    const active = useConversationStore.getState().conversations[activeId ?? ''];
    const host = fromAgent && current?.status === 'connected' ? current.configId : undefined;
    return {
      host,
      conversation:
        host && active && !active.parentConversationId && active.connectionId === current?.configId
          ? active.id
          : undefined,
    };
  });
  const hosts = useMemo(() => {
    const labels = new Map<string, string>();
    for (const c of connections)
      labels.set(c.id, formatNameWithAddress(c.name, c.host, c.port, privacy));
    for (const env of environments ?? []) labels.set('linux:' + env.id, env.name + ' · 本机 Linux');
    if (origin.host && !labels.has(origin.host)) labels.set(origin.host, '当前服务器');
    return labels;
  }, [connections, environments, origin.host, privacy]);
  const names = useMemo(() => {
    const labels = new Map(hosts);
    for (const group of orphans) labels.set(group.connectionId, orphanSearchLabel(group, privacy));
    return labels;
  }, [hosts, orphans, privacy]);
  useEffect(() => {
    const h = useHistory.getState();
    h.reset();
    h.setFilter({
      connectionId: origin.host,
      conversationId: currentOnly ? origin.conversation : undefined,
    });
    if (currentOnly) return h.reset;
    if (!useConnectionStore.getState().connections.length)
      void useConnectionStore.getState().fetchConnections();
    void h.loadOrphanGroups();
    return h.reset;
  }, [origin, currentOnly]);

  const reload = useCallback(() => {
    if (currentOnly || filter.conversationId) return;
    const ids = filter.connectionId ? [filter.connectionId] : [...hosts.keys()];
    void useHistory.getState().loadAllConnections(ids.map((id) => ({ id })));
    if (archived)
      for (const id of ids) void useConversationStore.getState().loadArchivedConversations(id);
  }, [hosts, currentOnly, filter.connectionId, filter.conversationId, archived]);

  useEffect(() => {
    // 进入时先设置默认范围，再读取列表，避免短暂查询全部服务器。
    const active = useHistory.getState().filter;
    if (
      active.connectionId === filter.connectionId &&
      active.conversationId === filter.conversationId
    )
      reload();
  }, [reload, filter.connectionId, filter.conversationId]);

  return {
    reload,
    origin,
    hosts,
    names,
    filter,
    query,
    results,
    more,
    busy,
    error,
    searching: hasSearch(query, filter),
    archived,
  };
}
export type HistoryBrowser = ReturnType<typeof useHistoryBrowser>;
