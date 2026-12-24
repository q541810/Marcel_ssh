import type { AgentMessage, StoredMessage } from './types';
import { isTurnStart, segmentTurns } from './agentTurnFold';

/** UI 一次读取 / 展开的消息页长。模型历史的完整活跃段不受此值影响。 */
export const MESSAGE_PAGE_SIZE = 50;

/**
 * 当前前端消息桶对模型历史的覆盖程度。
 * - unloaded：尚未读取，或只有尚未落库的实时骨架；
 * - partial：活跃段前缀仍未载入，发任务 / 压缩前必须补齐；
 * - complete：最新压缩卡之后的活跃段完整，压缩卡之前的归档不影响此判定。
 */
export type HistoryCoverage = 'unloaded' | 'partial' | 'complete';

export function coverageForDisplayResult(activeTruncated: boolean | undefined): HistoryCoverage {
  return activeTruncated ? 'partial' : 'complete';
}

/** 与后端历史投影一致。只有已完成的系统压缩卡能划出归档边界。 */
export function isHistoryCheckpoint(message: AgentMessage): boolean {
  return message.role === 'system' && message.compaction?.status === 'done';
}

/**
 * 将数据库读出的完整活跃段与当前界面尾部合并。
 *
 * 已载入尾部的顺序和实时字段以 current 为准，full 只补它之前的前缀。若 DB 在
 * 读取期间改变了历史边界（例如另一端提交了新压缩卡），没有任何锚点能对上时，
 * 丢弃 current 里的旧落库行，只保留实时行，避免把已经归档的旧前缀重新拼回活跃段。
 */
export interface CompleteHistoryMerge {
  messages: AgentMessage[];
  hasEarlier: boolean;
}

export function mergeCompleteActiveWithCurrent(
  full: readonly AgentMessage[],
  current: readonly AgentMessage[],
  fullHasEarlier: boolean,
  currentHasEarlier: boolean,
): CompleteHistoryMerge {
  if (!current.length) return { messages: [...full], hasEarlier: fullHasEarlier };
  if (!full.length) {
    return { messages: current.filter((message) => !message.dbId), hasEarlier: false };
  }

  const fullIndexById = new Map(full.map((message, index) => [message.dbId ?? message.id, index]));
  const currentAnchorIndex = current.findIndex((message) => {
    const id = message.dbId;
    return !!id && fullIndexById.has(id);
  });
  if (currentAnchorIndex < 0) {
    return {
      messages: [...full, ...current.filter((message) => !message.dbId)],
      hasEarlier: fullHasEarlier,
    };
  }

  const anchor = current[currentAnchorIndex];
  const fullAnchorIndex = fullIndexById.get(anchor.dbId!)!;
  const currentPrefix = current.slice(0, currentAnchorIndex);
  return {
    // currentPrefix 是用户已经翻到的归档，必须继续位于完整活跃段之前。
    messages: [
      ...currentPrefix,
      ...full.slice(0, fullAnchorIndex),
      ...current.slice(currentAnchorIndex),
    ],
    hasEarlier: currentPrefix.length ? currentHasEarlier : fullHasEarlier,
  };
}

/**
 * 翻页前窗口从回合中间开始、这次前插又补入了该回合的 user / notice 头时，
 * 返回正式回合 key。调用方将它默认展开，避免“拼齐即折叠”打断正在阅读的内容。
 */
export function turnToKeepExpandedAfterPrepend(
  before: readonly AgentMessage[],
  merged: readonly AgentMessage[],
): string | null {
  const previousFirst = before[0];
  if (!previousFirst || previousFirst.role === 'system' || isTurnStart(previousFirst)) return null;
  const segment = segmentTurns(merged).find(
    (candidate) =>
      candidate.messages[0] &&
      isTurnStart(candidate.messages[0]) &&
      candidate.messages.some((message) => message.id === previousFirst.id),
  );
  return segment?.key ?? null;
}

/** 向前翻页只认数据库游标；实时临时 id 永远不会被当成锚点。 */
export function prependStoredPage(
  stored: readonly StoredMessage[],
  existing: readonly AgentMessage[],
  convert: (stored: StoredMessage) => AgentMessage,
): { messages: AgentMessage[]; expandedTurn: string | null; added: number } {
  const known = new Set(existing.map((message) => message.dbId).filter(Boolean));
  const page = stored.filter((message) => !known.has(message.id)).map(convert);
  if (!page.length) return { messages: [...existing], expandedTurn: null, added: 0 };
  const messages = [...page, ...existing];
  return {
    messages,
    expandedTurn: turnToKeepExpandedAfterPrepend(existing, messages),
    added: page.length,
  };
}

/** 向后翻页同样按数据库 id 去重，保证窗口可以接续而不会重复画工具结果。 */
export function appendStoredPage(
  stored: readonly StoredMessage[],
  existing: readonly AgentMessage[],
  convert: (stored: StoredMessage) => AgentMessage,
): AgentMessage[] {
  const known = new Set(existing.map((message) => message.dbId).filter(Boolean));
  return [...existing, ...stored.filter((message) => !known.has(message.id)).map(convert)];
}
