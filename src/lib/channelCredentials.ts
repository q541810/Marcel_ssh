import { isPluginChannel } from './llmRegistry';
import type { AppSettings, ChannelCredentialChange, LlmRegistry } from './types';

/** 只在当前设置页保留。编辑目标地址与机密一起记住，防止同步改址后交给另一个服务。 */
interface ChannelEditOrigin {
  /** 编辑器打开时的版本。即使后台刷新，也不能用新版本替旧操作授权。 */
  credentialVersion?: number;
  /** 桌面草稿打开后可能经历多轮同步。记住原渠道，防止同步删除后旧草稿复活它。 */
  originalBaseUrl?: string;
}

export interface ChannelCredentialDraft extends ChannelCredentialChange, ChannelEditOrigin {
  baseUrl: string;
  apiKey?: string;
}

/** 只有用户在编辑器里确认删除时生成，不能从缺失的设置项反推。 */
export type ChannelEdit = ChannelCredentialDraft | (ChannelEditOrigin & { channelId: string; removed: true });

/** 编辑器每次交回本渠道的完整凭据草稿。空草稿表示撤销上次编辑，删除渠道也要丢弃它。 */
export function stageChannelEdits(
  current: ChannelEdit[],
  registry: LlmRegistry,
  stored: LlmRegistry | undefined,
  edits: readonly ChannelEdit[] = [],
): ChannelEdit[] {
  const byId = new Map(current.map((item) => [item.channelId, item]));
  for (const edit of edits) {
    const prior = byId.get(edit.channelId);
    const original = stored?.channels.find((ch) => ch.id === edit.channelId);
    byId.set(edit.channelId, {
      ...edit,
      originalBaseUrl: prior?.originalBaseUrl ?? original?.baseUrl,
      credentialVersion: prior?.credentialVersion ?? edit.credentialVersion,
    });
  }
  return [...byId.values()].filter((edit) => {
    const exists = registry.channels.some((ch) => ch.id === edit.channelId);
    if ('removed' in edit) {
      return edit.originalBaseUrl !== undefined;
    }
    const moved = edit.originalBaseUrl !== undefined && edit.originalBaseUrl !== edit.baseUrl;
    return exists && !!(moved || edit.apiKey || edit.clearApiKey || edit.headers !== undefined);
  });
}

/** 普通设置和凭据共用一次提交。请求头不进设置，Key 只在提交副本里出现一次。 */
export function prepareChannelSave({
  latest, next, drafts, status, versions, base, mine,
}: {
  latest: AppSettings;
  next: AppSettings;
  drafts: readonly ChannelEdit[];
  status: Record<string, boolean>;
  versions: Record<string, number>;
  base?: AppSettings;
  mine: AppSettings;
}) {
  const edited = new Map(drafts.map((item) => [item.channelId, item]));
  const expectedChannels = (latest.llmRegistry?.channels ?? []).map(({ id, baseUrl }) => {
    const version = edited.get(id)?.credentialVersion ?? versions[id];
    return { id, baseUrl, ...(version !== undefined ? { credentialVersion: version } : {}) };
  });
  const nextChannels = next.llmRegistry?.channels ?? [];
  const channelCredentials: ChannelCredentialChange[] = [];
  const removedChannelIds: string[] = [];
  const keys = new Map<string, string>();
  for (const edit of drafts) {
    if ('removed' in edit) {
      const { channelId } = edit;
      // 改动压过删除时渠道会保留，模型和槽位却可能已被本地删除。必须整体重试。
      if (nextChannels.some((ch) => ch.id === channelId)) {
        throw new Error('要删除的渠道已在其他位置更改，请重置草稿后重新确认删除。');
      }
      if (base?.llmRegistry?.channels.some((ch) => ch.id === channelId)
        && !mine.llmRegistry?.channels.some((ch) => ch.id === channelId)
        && expectedChannels.some((ch) => ch.id === channelId)) {
        removedChannelIds.push(channelId);
      }
      continue;
    }
    const { channelId, baseUrl, apiKey, clearApiKey, headers } = edit;
    const target = nextChannels.find((ch) => ch.id === channelId);
    const original = edit.originalBaseUrl ?? base?.llmRegistry?.channels.find((ch) => ch.id === channelId)?.baseUrl;
    const stored = expectedChannels.find((ch) => ch.id === channelId);
    if (!target || isPluginChannel(target) || target.baseUrl !== baseUrl
      || (original !== undefined && original !== stored?.baseUrl)) {
      throw new Error('渠道已删除或地址已更改，请重置草稿后重新编辑该渠道。');
    }
    if (apiKey) keys.set(channelId, apiKey);
    if (clearApiKey || headers !== undefined) {
      channelCredentials.push({
        channelId,
        ...(clearApiKey ? { clearApiKey: true } : {}),
        ...(headers !== undefined ? { headers } : {}),
      });
    }
  }
  const channelKeyStatus: Record<string, boolean> = {};
  const channels = nextChannels.map((ch) => {
    if (isPluginChannel(ch)) return ch;
    const key = keys.get(ch.id);
    const clear = channelCredentials.some((item) => item.channelId === ch.id && item.clearApiKey);
    if (clear) channelKeyStatus[ch.id] = false;
    else if (key || ch.apiKey) channelKeyStatus[ch.id] = true;
    else if (Object.prototype.hasOwnProperty.call(status, ch.id)) channelKeyStatus[ch.id] = status[ch.id];
    return key ? { ...ch, apiKey: key } : ch;
  });
  return {
    settings: keys.size ? { ...next, llmRegistry: { ...next.llmRegistry, channels } } : next,
    expectedChannels,
    channelCredentials: channelCredentials.length ? channelCredentials : undefined,
    removedChannelIds: removedChannelIds.length ? removedChannelIds : undefined,
    channelKeyStatus,
  };
}
