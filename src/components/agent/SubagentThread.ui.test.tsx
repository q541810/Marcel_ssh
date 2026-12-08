// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentMessage } from '@/lib/types';
import { deriveSubagentMessages, SUBAGENT_HAND_BACK_KIND } from '@/lib/subagentThread';
import { useConversationStore } from '@/stores/conversationStore';
import { useMessageJumpStore } from '@/stores/messageJumpStore';
import { getToolView } from './toolViews';
import SubagentThreadCard, { SubagentContinuationRow } from './SubagentThreadCard';
import SubagentAwaitingNotice from './SubagentAwaitingNotice';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const ts = '2026-11-01T00:00:00Z';
const SUB = 'sub-1';
const REPORT = '缺依赖装不上，需要你决定用哪个源。';

const openConversation = vi.fn(async () => {});
vi.mock('@/stores/sessionConversationBindingManager', () => ({
  sessionConversationBindingManager: { openConversation: (...a: unknown[]) => (openConversation as (...x: unknown[]) => Promise<void>)(...a) },
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  openConversation.mockClear();
  useMessageJumpStore.setState({ request: null });
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const user: AgentMessage = { id: 'u', role: 'user', content: 'go', timestamp: ts };
function sub(id: string, args: Record<string, unknown>, metadata?: Record<string, unknown>, result = '结果'): AgentMessage {
  return {
    id, role: 'tool', content: '', timestamp: ts,
    toolResult: { toolName: 'subagent', summary: '', result, success: true, blocked: false, toolCallId: `${id}-c`, arguments: args, metadata },
  };
}
/** 子 agent 交回：后端照常走完成分支，结果里只多一个 kind。 */
const handed = sub('d1', { description: '查日志', prompt: 'p' }, {
  kind: SUBAGENT_HAND_BACK_KIND, subTaskId: 't', subConversationId: SUB, status: 'completed',
}, REPORT);
/** 主 agent 续派（普通的续派，不带任何特殊标记）。 */
const followed = sub('d2', { continue_id: SUB, prompt: '用阿里源，继续' }, { subTaskId: 't2', subConversationId: SUB, status: 'completed' }, '最终报告');

function mountThread(msgs: AgentMessage[], tailActive = false) {
  const anchor = deriveSubagentMessages(msgs, { tailActive }).messages.find((m) => m.subagentThread)!;
  act(() => root.render(<SubagentThreadCard message={anchor} thread={anchor.subagentThread!} />));
}

/** 点开折叠行（卡片的标题行是第一个按钮）。 */
function expand() {
  act(() => { container.querySelector('button')!.click(); });
}

describe('时间线卡', () => {
  it('默认折叠成一行：和普通子 agent 工具行同一副骨架，只多一个「交回过 N 次」小标记', () => {
    mountThread([user, handed, followed]);
    const text = container.textContent ?? '';
    expect(text).toContain('查日志');
    expect(text).toContain('交回过 1 次');
    // 过程细节都收着：交回内容、续派指令、结果、查看入口都不在
    expect(container.querySelector('[data-testid="thread-hand-back"]')).toBeNull();
    expect(text).not.toContain(REPORT);
    expect(text).not.toContain('查看完整调研过程');
    // 不带彩色：没有绿徽标 / 蓝徽标 / 气泡底
    expect(container.innerHTML).not.toMatch(/emerald|bg-sky-500\/10|bg-indigo-500\/10/);
    // 完成了就什么状态字都不说（和普通工具行一个口径）
    expect(text).not.toContain('已完成');
  });

  it('展开：缩进的纯文字时间线「派活 / 交回 / 续派 / 已完成」，没有气泡', () => {
    mountThread([user, handed, followed]);
    expand();
    const text = container.textContent ?? '';
    expect(text).toContain('派活：');
    expect(text).toContain('查日志');
    expect(container.querySelector('[data-testid="thread-hand-back"]')?.textContent).toContain(`交回：${REPORT}`);
    expect(text).toContain('续派：用阿里源，继续');
    expect(text).toContain('已完成');
    expect(text).toContain('查看完整调研过程');
    expect(container.innerHTML).not.toMatch(/rounded-xl|emerald|bg-sky-500\/10|bg-indigo-500\/10/);
  });

  it('主 Agent 这轮还在跑、还没续派 → 折叠行末尾一小段灰字「等待续派」', () => {
    mountThread([user, handed], true);
    expect(container.textContent).toContain('等待续派');
    expect(container.textContent).not.toContain('未续派');
    const badge = Array.from(container.querySelectorAll('span')).find((s) => s.textContent === '等待续派')!;
    expect(badge.className).toContain('text-fg-tertiary');
    // 折叠时不出交回正文
    expect(container.querySelector('[data-testid="thread-hand-back"]')).toBeNull();
    // 展开后交回内容下面也是灰字
    expand();
    expect(container.querySelector('[data-testid="thread-hand-back"]')?.textContent).toContain('等待主 Agent 续派');
  });

  it('主 Agent 这轮结束仍没续派 → 「未续派」，不显示运行中', () => {
    mountThread([user, handed, { id: 'end', role: 'assistant', content: '先这样', timestamp: ts }], false);
    expect(container.textContent).toContain('未续派');
    expect(container.textContent).not.toContain('继续中');
    expect(container.textContent).not.toContain('等待续派');
  });

  it('续派在执行中 → 转圈 + 实时过程入口不用展开就在', () => {
    useConversationStore.setState({
      messages: {
        [SUB]: [
          { id: 's1', role: 'tool', content: '', timestamp: ts, toolResult: { toolName: 'bash', summary: '', result: '', success: true, blocked: false } },
          { id: 's2', role: 'tool', content: '', timestamp: ts, toolResult: { toolName: 'job_list', summary: '', result: '', success: true, blocked: false } },
        ],
      },
    });
    mountThread([user, handed, { ...followed, isExecuting: true }], true);
    expect(container.querySelector('svg.animate-spin')).not.toBeNull();
    expect(container.textContent).toContain('查看实时调研过程');
  });

  it('执行中的续派留在原位，渲染成一条「续派agent」行：转圈 + 实时过程入口', async () => {
    const msgs = [user, handed, { ...followed, isExecuting: true }];
    const derived = deriveSubagentMessages(msgs, { tailActive: true });
    // 执行中的续派不在锚点上，而是一条独立消息（渲染器据此画「续派agent」行）
    const live = derived.messages.find((m) => m.subagentContinuation)!;
    expect(live).toBeTruthy();
    expect(live.subagentThread).toBeUndefined();
    act(() => root.render(<SubagentContinuationRow message={live} thread={live.subagentContinuation!} />));

    const text = container.textContent ?? '';
    expect(text).toContain('续派agent');
    expect(text).toContain('查日志');
    expect(container.querySelector('svg.animate-spin')).not.toBeNull();
    // 执行中不展开，也没有「交回过 N 次」（那是锚点卡的摘要标记）
    expect(text).toContain('查看实时调研过程');
    expect(text).not.toContain('交回过');

    const btn = Array.from(container.querySelectorAll('button')).find((b) => b.textContent?.includes('查看实时调研过程'))!;
    await act(async () => { btn.click(); });
    expect(openConversation).toHaveBeenCalledWith(SUB);
  });

  it('失败 / 中断才有颜色字（和普通工具行一致），完成不说话', () => {
    const failed = sub('d2', { continue_id: SUB, prompt: 'p' }, { subTaskId: 't', subConversationId: SUB, status: 'failed' }, '出错');
    failed.toolResult!.success = false;
    mountThread([user, handed, failed]);
    const badge = Array.from(container.querySelectorAll('span')).find((s) => s.textContent === '失败');
    expect(badge?.className).toContain('text-red-400');
  });

  it('展开后点「查看完整调研过程」打开子对话', async () => {
    mountThread([user, handed, followed]);
    expand();
    const btn = Array.from(container.querySelectorAll('button')).find((b) => b.textContent?.includes('查看完整调研过程'))!;
    await act(async () => { btn.click(); });
    expect(openConversation).toHaveBeenCalledWith(SUB);
  });
});

describe('交回不再有专属视图', () => {
  it('hand_back 的调用不落库，只用通用工具卡；旧的 ask_parent 气泡视图已删除', () => {
    expect(getToolView('hand_back', false)).toBeUndefined();
    expect(getToolView('ask_parent', false)).toBeUndefined();
  });
});

describe('子对话底部「已交回主 Agent，等待续派」', () => {
  /** 子对话里以交回收尾的一轮：锚点记着 awaiting_parent，最后一条 assistant 就是交回的内容。 */
  const pendingMsgs: AgentMessage[] = [
    { ...user, turnState: 'awaiting_parent' },
    { id: 'a1', role: 'assistant', content: REPORT, timestamp: ts },
  ];

  it('最后一轮以交回收尾时出现，「回到主对话」打开父对话并提交跳到时间线卡的请求', async () => {
    useConversationStore.setState({
      conversations: { [SUB]: { id: SUB, connectionId: 'c', title: 't', createdAt: ts, updatedAt: ts, parentConversationId: 'main' } },
    });
    act(() => root.render(<SubagentAwaitingNotice conversationId={SUB} messages={pendingMsgs} />));
    expect(container.textContent).toContain('已交回主 Agent，等待续派');
    const btn = Array.from(container.querySelectorAll('button')).find((b) => b.textContent === '回到主对话')!;
    await act(async () => { btn.click(); });
    expect(openConversation).toHaveBeenCalledWith('main');
    expect(useMessageJumpStore.getState().request).toMatchObject({ conversationId: 'main', toolCallId: SUB, kind: 'thread' });
  });

  it('主 agent 续派之后（开了新回合）就消失', () => {
    useConversationStore.setState({
      conversations: { [SUB]: { id: SUB, connectionId: 'c', title: 't', createdAt: ts, updatedAt: ts, parentConversationId: 'main' } },
    });
    act(() => root.render(
      <SubagentAwaitingNotice conversationId={SUB} messages={[...pendingMsgs, { ...user, id: 'u2' }, { id: 'a2', role: 'assistant', content: '继续', timestamp: ts }]} />,
    ));
    expect(container.textContent).toBe('');
  });

  it('不是子对话 / 最后一轮正常完成时不出现', () => {
    useConversationStore.setState({ conversations: { [SUB]: { id: SUB, connectionId: 'c', title: 't', createdAt: ts, updatedAt: ts } } });
    act(() => root.render(<SubagentAwaitingNotice conversationId={SUB} messages={pendingMsgs} />));
    expect(container.textContent).toBe('');

    useConversationStore.setState({
      conversations: { [SUB]: { id: SUB, connectionId: 'c', title: 't', createdAt: ts, updatedAt: ts, parentConversationId: 'main' } },
    });
    act(() => root.render(
      <SubagentAwaitingNotice conversationId={SUB} messages={[{ ...user, turnState: 'completed' }, pendingMsgs[1]]} />,
    ));
    expect(container.textContent).toBe('');
  });
});
