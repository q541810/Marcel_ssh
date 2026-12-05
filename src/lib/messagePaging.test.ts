import { describe, expect, it } from 'vitest';
import type { AgentMessage } from './types';
import {
  mergeCompleteActiveWithCurrent,
  turnToKeepExpandedAfterPrepend,
} from './messagePaging';

function message(
  id: string,
  role: AgentMessage['role'] = 'assistant',
  persisted = true,
): AgentMessage {
  return {
    id: persisted ? `live-${id}` : id,
    dbId: persisted ? id : undefined,
    role,
    content: id,
    timestamp: '2026-01-01T00:00:00Z',
  };
}

describe('messagePaging', () => {
  it('补齐活跃段时只补当前尾部之前的前缀，实时行保留自身字段', () => {
    const liveTail = { ...message('a1'), content: '本地已更新', dbId: 'a1' };
    const liveUnsaved = message('draft', 'assistant', false);
    const merged = mergeCompleteActiveWithCurrent(
      [message('u1', 'user'), message('a1'), message('u2', 'user'), message('a2')],
      [liveTail, message('u2', 'user'), liveUnsaved],
      true,
      false,
    );
    expect(merged.messages.map((m) => m.dbId ?? m.id)).toEqual(['u1', 'a1', 'u2', 'draft']);
    expect(merged.messages[1].content).toBe('本地已更新');
    expect(merged.hasEarlier).toBe(true);
  });

  it('用户已读过的归档仍位于活跃段之前，不会被挪到压缩卡之后', () => {
    const card = { ...message('cp', 'system'), compaction: { status: 'done' as const } };
    const merged = mergeCompleteActiveWithCurrent(
      [card, message('u2', 'user'), message('a2')],
      [message('u1', 'user'), message('a1'), card, message('u2', 'user'), message('a2')],
      true,
      true,
    );
    expect(merged.messages.map((m) => m.dbId)).toEqual(['u1', 'a1', 'cp', 'u2', 'a2']);
    expect(merged.hasEarlier).toBe(true);
  });

  it('读取期间压缩边界改变时，不把旧落库前缀拼回新活跃段', () => {
    const liveUnsaved = message('new', 'assistant', false);
    const merged = mergeCompleteActiveWithCurrent(
      [message('cp', 'system'), message('u3', 'user')],
      [message('u1', 'user'), message('a1'), liveUnsaved],
      true,
      true,
    );
    expect(merged.messages.map((m) => m.dbId ?? m.id)).toEqual(['cp', 'u3', 'new']);
    expect(merged.hasEarlier).toBe(true);
  });

  it('超大回合补入回合头后继承展开状态', () => {
    const oldWindow = [message('a1'), message('a2')];
    const merged = [message('u1', 'user'), ...oldWindow];
    expect(turnToKeepExpandedAfterPrepend(oldWindow, merged)).toBe('u:live-u1');
  });

  it('补入更早回合时不改变当前完整回合的展开状态', () => {
    const oldWindow = [message('u2', 'user'), message('a2')];
    const merged = [message('u1', 'user'), message('a1'), ...oldWindow];
    expect(turnToKeepExpandedAfterPrepend(oldWindow, merged)).toBeNull();
  });
});
