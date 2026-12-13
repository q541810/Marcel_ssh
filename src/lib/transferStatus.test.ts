import { describe, expect, it } from 'vitest';
import { resolveTransferTarget } from './transferStatus';
import type { Session } from './types';

const tab = (id: string, configId: string, status: Session['status'] = 'connected'): Session => ({
  id,
  configId,
  status,
  createdAt: '',
  connectionId: '同名服务器',
});

describe('传输中心定位', () => {
  const item = { sessionId: 'hidden', targetConnectionId: 'saved' };
  const tabs = { a: tab('a', 'other'), b: tab('b', 'saved'), c: tab('c', 'saved') };
  it('跨机后台通道只匹配正确的已保存连接，同名机器不能接手', () => {
    expect(resolveTransferTarget(item, { a: tabs.a }, 'a')).toBeUndefined();
    expect(resolveTransferTarget(item, tabs, 'a')).toBe(tabs.b);
    expect(resolveTransferTarget(item, tabs, 'c')).toBe(tabs.c);
  });
  it('原标签尚在时即使断开也等它重连，不换到同机的其他标签', () => {
    const hidden = tab('hidden', 'saved', 'disconnected');
    expect(resolveTransferTarget(item, { ...tabs, hidden }, 'b')).toBe(hidden);
  });
  it('没有连接 id 不会使用当前标签兜底', () => {
    expect(resolveTransferTarget({ sessionId: 'closed' }, tabs, 'b')).toBeUndefined();
  });
});
