// @vitest-environment jsdom
import { createRef } from 'react';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentMessage } from '@/lib/types';
import { cleanupStreamState, handleToolCallDelta, handleToolCallStart, handleToolResult } from '@/stores/agentStreamHandlers';
import { mockHandler } from '@/stores/streamHandlerMock';
import { storedMessageToAgentMessage } from '@/stores/messageConversion';
import { useTurnFoldStore } from '@/stores/turnFoldStore';
import AgentMessageList, { type AgentMessageListHandle } from './AgentMessageList';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

vi.mock('./AgentMessage', () => ({
  default: ({ message }: { message: AgentMessage }) => <p>{message.content}</p>,
}));
vi.mock('@/stores/memoryStore', () => ({
  useMemoryStore: Object.assign(
    (selector: (s: unknown) => unknown) => selector({ notes: {} }),
    { getState: () => ({ loadNotes: () => {} }) },
  ),
}));
vi.mock('./ToolCallCard', () => ({ default: ({ message }: { message: AgentMessage }) => <div data-testid="plain-tool-card">{message.id}</div> }));
vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: (selector: (s: unknown) => unknown) =>
    selector({ settings: { foldCompletedTurns: true } }),
}));

const ts = '2026-11-01T00:00:00Z';
const SUB = 'sub-1';
const sub = (id: string, args: Record<string, unknown>, metadata?: Record<string, unknown>): AgentMessage => ({
  id, role: 'tool', content: '', timestamp: ts,
  toolResult: { toolName: 'subagent', summary: '', result: 'r', success: true, blocked: false, toolCallId: `${id}-c`, arguments: args, metadata },
});
const MESSAGES: AgentMessage[] = [
  { id: 'u1', role: 'user', content: '开始', timestamp: ts, turnState: 'completed' },
  // 子 agent 交回（任务没做完）：后端走完成分支，结果里只多一个 kind
  sub('d1', { description: '查日志', prompt: 'p' }, { kind: 'subagentHandBack', subConversationId: SUB, subTaskId: 't', status: 'completed' }),
  { id: 'mid', role: 'assistant', content: '我来想想', timestamp: ts },
  // 主 agent 用普通的续派接着做
  sub('d2', { continue_id: SUB, prompt: '用阿里源，继续' }, { subTaskId: 't2', subConversationId: SUB, status: 'completed' }),
  { id: 'final', role: 'assistant', content: '最终答案', timestamp: ts },
];

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement('div');
  host.className = 'overflow-y-auto';
  document.body.appendChild(host);
  root = createRoot(host);
  Element.prototype.scrollIntoView = vi.fn() as unknown as typeof Element.prototype.scrollIntoView;
  Element.prototype.scrollBy = vi.fn() as unknown as typeof Element.prototype.scrollBy;
  useTurnFoldStore.setState({ expanded: {} });
});
afterEach(() => {
  cleanupStreamState('parent');
  act(() => root.unmount());
  host.remove();
});

describe('AgentMessageList 里的子 agent 时间线卡', () => {
  it('从续派开始到收到结果，同一行从实时入口变为可展开的本次记录', () => {
    const handler = mockHandler({ c1: MESSAGES.slice(0, 3) });
    const args = { continue_id: SUB, prompt: '换源后重试' };
    handleToolCallStart(handler, 'parent', 'c1', { type: 'toolCallStart', id: 'call2', name: 'subagent' });
    handleToolCallDelta(handler, 'parent', 'c1', { type: 'toolCallDelta', id: 'call2', argumentsDelta: JSON.stringify(args) });
    const render = () => act(() => root.render(<AgentMessageList messages={handler.getMessages('c1')} conversationId="c1" />));
    render();
    const row = host.querySelector('[data-testid="subagent-continuation"]')!;
    expect(row.textContent).toContain('查看实时调研过程');
    handleToolResult(handler, 'parent', 'c1', '', {
      type: 'toolResult', toolCallId: 'call2', toolName: 'subagent', arguments: args,
      summary: '', result: '重试成功', success: true, blocked: false,
      metadata: { subConversationId: SUB, status: 'completed' },
    });
    render();
    expect(host.querySelector('[data-testid="subagent-continuation"]')).toBe(row);
    expect(row.querySelector('.animate-spin')).toBeNull();
    expect(row.textContent).toContain('已完成');
    expect(row.textContent).not.toContain('查看实时调研过程');
    act(() => row.querySelector('button')!.click());
    expect(row.textContent).toContain('续派：换源后重试');
    expect(row.textContent).toContain('重试成功');
    expect(row.textContent).toContain('查看完整调研过程');
    expect(row.textContent).not.toContain('派活：');
  });

  it('重载后首张卡保留完整时间线，续派行仍在当时的消息位置', () => {
    const history = MESSAGES.map(({ id, role, content, timestamp, turnState, toolResult }) =>
      storedMessageToAgentMessage({
        id, role, content: toolResult?.result ?? content, timestamp, turnState, createdAt: ts, conversationId: 'c1',
        toolCallsJson: toolResult && JSON.stringify({
          id: toolResult.toolCallId, name: toolResult.toolName, arguments: toolResult.arguments, metadata: toolResult.metadata,
        }),
      }));
    act(() => root.render(<AgentMessageList messages={history} conversationId="c1" />));
    expect(host.querySelectorAll('[data-testid="subagent-thread"]')).toHaveLength(1);
    expect(host.querySelector('[data-message-id="d1"] [data-testid="subagent-thread"]')).not.toBeNull();
    expect(host.querySelector('[data-message-id="d2"] [data-testid="subagent-continuation"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="plain-tool-card"]')).toBeNull();
    // 顺序：卡在「我来想想」之前
    const order = Array.from(host.querySelectorAll('[data-message-id]')).map((n) => n.getAttribute('data-message-id'));
    expect(order).toEqual(['u1', 'd1', 'mid', 'd2', 'final']);
    act(() => host.querySelector<HTMLButtonElement>('[data-testid="subagent-thread"] button')!.click());
    expect(host.querySelector('[data-testid="subagent-thread"]')?.textContent).toContain('续派：用阿里源，继续');
  });

  it('紧挨其他工具时也保留续派行，后续续派不覆盖前一次结果', () => {
    const second = sub('d3', { continue_id: SUB, prompt: '再试一次' }, { subConversationId: SUB, status: 'failed' });
    const messages = [MESSAGES[0], MESSAGES[1], MESSAGES[3], second, MESSAGES[4]];
    act(() => root.render(<AgentMessageList messages={messages} conversationId="c1" />));
    const rows = host.querySelectorAll('[data-testid="subagent-continuation"]');
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).not.toContain('失败');
    expect(rows[1].textContent).toContain('失败');
    act(() => rows[0].querySelector('button')!.click());
    expect(rows[0].textContent).toContain('用阿里源，继续');
    expect(rows[0].textContent).not.toContain('再试一次');
  });

  it('按这次调用的数据库 id 跳转时，展开长回合并定位到续派行本身', async () => {
    const handle = createRef<AgentMessageListHandle>();
    const messages = MESSAGES.map((m) => m.id === 'd2' ? { ...m, dbId: 'db-d2' } : m);
    messages.splice(3, 0, sub('t1', {}, { subConversationId: 'other1' }), sub('t2', {}, { subConversationId: 'other2' }));
    act(() => root.render(<AgentMessageList messages={messages} conversationId="c1" listRef={handle} />));
    expect(host.querySelector('[data-message-id="d2"]')).toBeNull();
    let ok = false;
    act(() => { ok = handle.current!.jumpToMessage('db-d2'); });
    expect(ok).toBe(true);
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 500)); });
    expect(host.querySelector('.jump-flash')?.getAttribute('data-message-id')).toBe('d2');
  });

  it('单次派发（没交回、没续派）仍是原来的通用工具卡', () => {
    const single: AgentMessage[] = [MESSAGES[0], sub('x1', { description: 'a', prompt: 'b' }, { subTaskId: 't', subConversationId: 'other', status: 'completed' })];
    act(() => root.render(<AgentMessageList messages={single} conversationId="c1" foldTurns={false} />));
    expect(host.querySelector('[data-testid="subagent-thread"]')).toBeNull();
    expect(host.querySelector('[data-testid="plain-tool-card"]')).not.toBeNull();
  });
});
