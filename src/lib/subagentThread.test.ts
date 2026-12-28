import { describe, expect, it } from 'vitest';
import type { AgentMessage } from '@/lib/types';
import {
  deriveSubagentMessages,
  handBackOf,
  isAwaitingParent,
  resolveSubagentThreadMessageId,
  resolveToolCallMessageId,
  SUBAGENT_HAND_BACK_KIND,
  threadSummaryLabel,
} from '@/lib/subagentThread';
import { segmentTurns, turnStopVetoed } from '@/lib/agentTurnFold';
import { summarizeToolCalls } from '@/lib/toolCallSummary';
import { resolveJumpRequest } from '@/lib/jumpResolve';
import { subagentDisplayTitle } from '@/stores/subagentNav';

const ts = '2026-11-01T00:00:00Z';
const SUB = 'sub-conv-1';
const REPORT = '缺依赖装不上，需要你决定用哪个源。';
/** 旧会话在结果末尾附续派提示。 */
const HINT = `\n\n如需追问，或让它接着做（含失败/被取消后继续），用 continue_id="${SUB}" 再派发：它保留全部上下文，prompt 只需写追加的指令。`;

const user = (id: string): AgentMessage => ({ id, role: 'user', content: id, timestamp: ts });
const text = (id: string, content = '总结'): AgentMessage => ({ id, role: 'assistant', content, timestamp: ts });

function toolRow(
  id: string,
  name: string,
  arguments_: Record<string, unknown>,
  result: string,
  metadata?: Record<string, unknown>,
  over: Partial<AgentMessage> = {},
): AgentMessage {
  return {
    id, role: 'tool', content: '', timestamp: ts,
    toolResult: {
      toolName: name, summary: '', result, success: true, blocked: false,
      toolCallId: `${id}-call`, arguments: arguments_, metadata,
    },
    ...over,
  };
}
function dispatch(id: string, metadata?: Record<string, unknown>, over: Partial<AgentMessage> = {}, name = 'subagent'): AgentMessage {
  return toolRow(id, name, { description: '查日志', prompt: '去查 nginx 日志' }, '子任务结果', metadata, over);
}
/** 沿用旧格式覆盖历史会话，新格式另测。 */
const handed = (id: string, report = REPORT, name = 'subagent'): AgentMessage =>
  toolRow(
    id,
    name,
    { description: '查日志', prompt: '去查 nginx 日志' },
    report + HINT,
    { kind: SUBAGENT_HAND_BACK_KIND, subConversationId: SUB, subTaskId: 't', status: 'completed' },
    {},
  );
const cont = (
  id: string,
  prompt: string,
  metadata?: Record<string, unknown>,
  over: Partial<AgentMessage> = {},
): AgentMessage => ({
  ...dispatch(id, metadata, over),
  toolResult: {
    toolName: 'subagent', summary: '', result: '继续后的结果', success: true, blocked: false,
    toolCallId: `${id}-call`, arguments: { continue_id: SUB, prompt }, metadata,
  },
  ...over,
});
const done = { subTaskId: 't', subConversationId: SUB, status: 'completed' };

describe('deriveSubagentMessages 分组', () => {
  it.each(['subagent', 'local_subagent'])('%s 交回时间线只展示原报告，主模型提示不进入正文', (name) => {
    const row = handed('d', REPORT, name);
    row.toolResult!.result = `已交回（未完成），续派用 continue_id="${SUB}"\n\n${REPORT}`;
    expect(handBackOf(row)).toEqual({ report: REPORT });
    expect(row.toolResult!.result).toContain('已交回（未完成）');
  });

  it('单次派发（没有交回、没有续派）原样返回，工具卡不受影响', () => {
    const m = [user('u'), dispatch('d1', done), text('a')];
    const r = deriveSubagentMessages(m, { tailActive: false });
    expect(r.threads.size).toBe(0);
    expect(r.messages).toEqual(m);
    expect(r.messages[1]).toBe(m[1]);
  });

  it('续派完成后原位保留本次指令和结果，首次派发仍汇总完整时间线', () => {
    const d1 = handed('d1');
    const d2 = cont('d2', '用阿里源，继续', done);
    const r = deriveSubagentMessages([user('u'), d1, text('mid'), d2, text('end')], { tailActive: false });
    expect(r.messages.map((m) => m.id)).toEqual(['u', 'd1', 'mid', 'd2', 'end']);
    const thread = r.messages[1].subagentThread!;
    expect(r.messages[3].subagentContinuation).toMatchObject({
      title: '查日志', state: 'completed', items: thread.items.slice(2),
    });
    expect(d2.subagentContinuation).toBeUndefined();
    expect(thread.subConversationId).toBe(SUB);
    expect(thread.title).toBe('查日志');
    expect(thread.handBackCount).toBe(1);
    expect(thread.state).toBe('completed');
    expect(thread.items.map((i) => i.kind)).toEqual(['dispatch', 'handBack', 'followUp', 'outcome']);
    const handBack = thread.items[1];
    // 只展示交回的内容本身，不带后端附在末尾的续派提示
    expect(handBack.kind === 'handBack' && handBack.report).toBe(REPORT);
    expect(handBack.kind === 'handBack' && handBack.state).toBe('continued');
    const followUp = thread.items[2];
    expect(followUp.kind === 'followUp' && followUp.text).toBe('用阿里源，继续');
  });

  it('续派跟在正常完成之后（不是交回）→ 普通续派，不计入交回次数', () => {
    const r = deriveSubagentMessages([user('u'), dispatch('d1', done), cont('d2', '再查下 error', done)], { tailActive: false });
    const thread = r.messages[1].subagentThread!;
    expect(thread.items.map((i) => i.kind)).toEqual(['dispatch', 'outcome', 'followUp', 'outcome']);
    expect(thread.handBackCount).toBe(0);
    expect(r.messages[2].subagentContinuation?.state).toBe('completed');
    expect(threadSummaryLabel(thread)).toBeNull();
  });

  it('多次交回：交回过 N 次，摘要标签里带上', () => {
    const d1 = handed('d1', '第一次交回');
    const d2 = handed('d2', '第二次交回');
    const d3 = cont('d3', '继续', done);
    const r = deriveSubagentMessages([user('u'), d1, d2, d3], { tailActive: false });
    const thread = r.messages[1].subagentThread!;
    expect(thread.handBackCount).toBe(2);
    expect(thread.items.map((i) => i.kind)).toEqual(['dispatch', 'handBack', 'followUp', 'handBack', 'followUp', 'outcome']);
    expect(threadSummaryLabel(thread)).toBe('子 Agent · 查日志（交回过 2 次）');
    expect(r.messages[2].subagentContinuation?.items[1]).toMatchObject({
      kind: 'handBack', report: '第二次交回', state: 'continued',
    });
  });

  it('分组只看子对话 id：两个不同子 agent 互不吞并', () => {
    const other: AgentMessage = dispatch('x1', { subConversationId: 'sub-2', status: 'completed' });
    const r = deriveSubagentMessages([user('u'), handed('d1'), other], { tailActive: true });
    expect(r.messages.map((m) => m.id)).toEqual(['u', 'd1', 'x1']);
    expect(r.messages[2]).toBe(other);
  });

  it('local_subagent 与 subagent 通过同一个子对话 id 也能并组', () => {
    const d1 = handed('d1', REPORT, 'local_subagent');
    const d2 = cont('d2', '用阿里源', done, {});
    const r = deriveSubagentMessages([user('u'), d1, d2], { tailActive: false });
    expect(r.messages).toHaveLength(3);
    expect(r.messages[2].subagentContinuation?.title).toBe('查日志');
    expect(r.messages[1].subagentThread!.items.map((i) => i.kind)).toEqual(['dispatch', 'handBack', 'followUp', 'outcome']);
  });

  it('同一次续派从执行到结束都留在原位', () => {
    const d1 = handed('d1');
    const live = cont('d2', '用阿里源', undefined, { isExecuting: true });
    const r = deriveSubagentMessages([user('u'), d1, text('mid'), live], { tailActive: true });

    // 位置不动：执行中的续派仍是一条可见消息，锚点卡留在 d1
    expect(r.messages.map((m) => m.id)).toEqual(['u', 'd1', 'mid', 'd2']);

    // 锚点照旧是「继续中」，时间线里也看得见这次续派
    const anchor = r.messages[1];
    expect(anchor.isExecuting).toBe(true);
    expect(anchor.subagentThread!.state).toBe('running');
    expect(anchor.subagentThread!.items[anchor.subagentThread!.items.length - 1]).toMatchObject({ kind: 'outcome', state: 'running' });

    // 原位那条只带「我是续派」的标记，不画第二张时间线卡
    const { subagentContinuation, subagentThread } = r.messages[3];
    expect(subagentThread).toBeUndefined();
    expect(subagentContinuation!.subConversationId).toBe(SUB);
    expect(subagentContinuation!.title).toBe('查日志');

    const after = deriveSubagentMessages([user('u'), d1, text('mid'), cont('d2', '用阿里源', done)], { tailActive: false });
    expect(after.messages.map((m) => m.id)).toEqual(['u', 'd1', 'mid', 'd2']);
    expect(after.messages[3].subagentContinuation?.state).toBe('completed');
  });

  it('只加载到续派所在的回合时也保留原位记录，补齐历史后仍是同一次续派', () => {
    const recent = [user('u2'), cont('d2', '重试', { ...done, status: 'cancelled' }), text('end')];
    for (const source of [recent, [user('u1'), handed('d1'), text('a1'), ...recent]]) {
      const { messages } = deriveSubagentMessages(source, { tailActive: false });
      const row = messages.find((m) => m.id === 'd2');
      expect(row?.subagentContinuation?.state).toBe('cancelled');
      const turns = segmentTurns(messages);
      expect(turns[turns.length - 1]).toMatchObject({ toolCallCount: 1, subagentCount: 1 });
    }
  });

  it('找不到子对话的续派保留工具报错，不用未经确认的参数生成查看入口', () => {
    const missing = toolRow('bad', 'subagent', { continue_id: 'missing' }, '找不到子对话');
    missing.toolResult!.success = false;
    const { messages } = deriveSubagentMessages([user('u'), missing], { tailActive: false });
    expect(messages[1]).toBe(missing);
  });

  it('上一回合的锚点 + 新回合执行中的续派：锚点不变成执行中（不顶开已折叠的旧回合）', () => {
    const d1 = handed('d1');
    const live = cont('d2', '用阿里源', undefined, { isExecuting: true });
    const r = deriveSubagentMessages([user('u1'), d1, text('a1'), user('u2'), live], { tailActive: true });

    const anchor = r.messages[1];
    expect(anchor.subagentThread).toBeTruthy();
    // 锚点与执行中的续派不在同一回合：旧回合不能被标成执行中（否则折叠被顶开）
    expect(anchor.isExecuting).toBeUndefined();
    // 续派仍留在原位，由它自己那条「续派agent」行显示执行中
    expect(r.messages.map((m) => m.id)).toEqual(['u1', 'd1', 'a1', 'u2', 'd2']);
    expect(r.messages[4].subagentContinuation!.subConversationId).toBe(SUB);
  });
});

describe('交回之后的状态：等续派 / 未续派', () => {
  it('主 Agent 这一轮还在跑 → 等待续派', () => {
    const r = deriveSubagentMessages([user('u'), handed('d1')], { tailActive: true });
    const t = r.messages[1].subagentThread!;
    expect(t.state).toBe('waiting');
    expect(t.items[1]).toMatchObject({ kind: 'handBack', state: 'waiting' });
  });

  it('主 Agent 这一轮结束了还没续派 → 未续派（不是「运行中」）', () => {
    const r = deriveSubagentMessages([user('u'), handed('d1'), text('end', '我先停在这')], { tailActive: false });
    const t = r.messages[1].subagentThread!;
    expect(t.state).toBe('unanswered');
    expect(t.items[1]).toMatchObject({ state: 'unanswered' });
  });

  it('旧回合里没续派的交回，即使现在有新一轮在跑，也是未续派', () => {
    const r = deriveSubagentMessages([user('u1'), handed('d1'), text('a1'), user('u2'), text('a2')], { tailActive: true });
    expect(r.messages[1].subagentThread!.state).toBe('unanswered');
  });

  it('只有带 kind 的结果才算交回：正常完成的结果不是交回', () => {
    expect(handBackOf(dispatch('d1', done))).toBeNull();
    expect(handBackOf(handed('d1'))).toEqual({ report: REPORT });
    // 执行中的那次调用还没出结果，不当作交回
    expect(handBackOf({ ...handed('d1'), isExecuting: true })).toBeNull();
  });

  it('子对话侧：最后一轮的锚点记着 awaiting_parent 才算在等续派，续派开了新回合就不算', () => {
    const anchor = { ...user('u1'), turnState: 'awaiting_parent' as const };
    expect(isAwaitingParent([anchor, text('a1')])).toBe(true);
    expect(isAwaitingParent([anchor, text('a1'), user('u2'), text('a2')])).toBe(false);
    expect(isAwaitingParent([{ ...user('u1'), turnState: 'completed' }, text('a1')])).toBe(false);
    expect(isAwaitingParent([])).toBe(false);
  });
});

describe('折叠与计数', () => {
  it('时间线卡在回合折叠里只算一个过程项（subagentCount 1）', () => {
    const msgs = [
      user('u'),
      dispatch('t1', done, {}, 'bash'),
      dispatch('t2', done, {}, 'bash'),
      handed('d1'),
      cont('d2', '用阿里源', done),
      text('end'),
    ];
    const r = deriveSubagentMessages(msgs, { tailActive: false });
    const [seg] = segmentTurns(r.messages, { tailActive: false });
    expect(seg.toolCallCount).toBe(3);
    expect(seg.subagentCount).toBe(1);
    expect(seg.foldable).toBe(true);
  });

  it('折叠摘要里写「子 Agent · 标题（交回过 N 次）」', () => {
    const r = deriveSubagentMessages([user('u'), handed('d1'), cont('d2', '用阿里源', done)], { tailActive: false });
    expect(summarizeToolCalls(r.messages)).toEqual([{ toolName: '子 Agent · 查日志（交回过 1 次）', count: 1 }]);
  });

  it('没有交回过的子 agent 摘要仍叫 subagent', () => {
    const r = deriveSubagentMessages([user('u'), dispatch('d1', done)], { tailActive: false });
    expect(summarizeToolCalls(r.messages)).toEqual([{ toolName: 'subagent', count: 1 }]);
  });

  it('awaiting_parent 的回合不折叠（任务没做完，不是正常结束）', () => {
    expect(turnStopVetoed('awaiting_parent')).toBe(true);
  });
});

describe('跳转解析', () => {
  it('tool：按调用 id 找 tool 行；找不到返回 null', () => {
    const t = dispatch('d1', done);
    expect(resolveToolCallMessageId([t], 'd1-call')).toBe('d1');
    expect(resolveToolCallMessageId([t], 'nope')).toBeNull();
    expect(resolveToolCallMessageId([t], '')).toBeNull();
  });

  it('thread：按子对话 id 找原始消息里最早的那条（= 时间线卡锚点）', () => {
    const msgs = [user('u'), handed('d1'), cont('d2', '用阿里源', done)];
    expect(resolveSubagentThreadMessageId(msgs, SUB)).toBe('d1');
    expect(resolveSubagentThreadMessageId(msgs, 'zzz')).toBeNull();
  });

  it('resolveJumpRequest 两种 kind；找不到返回 null', () => {
    const msgs = [user('u'), handed('d1')];
    expect(resolveJumpRequest(msgs, { kind: 'thread', toolCallId: SUB })).toEqual({ id: 'd1' });
    expect(resolveJumpRequest(msgs, { kind: 'tool', toolCallId: 'd1-call' })).toEqual({ id: 'd1' });
    expect(resolveJumpRequest(msgs, { kind: 'tool', toolCallId: 'q-none' })).toBeNull();
  });
});

describe('子对话标题', () => {
  it('展示标题去掉登记时加的（子agent）后缀', () => {
    expect(subagentDisplayTitle('查日志（子agent）')).toBe('查日志');
    expect(subagentDisplayTitle('')).toBe('子 Agent');
  });
});
