import { describe, expect, it } from 'vitest';
import fixtures from '../../src-tauri/tests/fixtures/llm_history.json';
import { createHistorySnapshot, type HistorySnapshot } from './historySnapshot';
import type { AgentMessage, StoredMessage } from './types';
import { storedMessageToAgentMessage } from '@/stores/messageConversion';

function message(fields: Partial<AgentMessage> = {}): AgentMessage {
  return { id: 'ui-message', role: 'user', content: '原文\r\n', timestamp: '2026-01-01T00:00:00Z', ...fields };
}

describe('createHistorySnapshot', () => {
  it('保留顺序、原角色、通知和骨架，投影规则交给后端', () => {
    const original = [
      message({ role: 'notice', content: '后台作业已完成' }),
      message({ role: 'system', content: '错误提示' }),
      message({ role: 'system', content: '', compaction: { status: 'done', summary: '摘要原文\n' } }),
      message({ role: 'assistant', content: '', isLoading: true }),
    ];
    expect(createHistorySnapshot(original)).toEqual({ entries: [
      { kind: 'transient', message: { role: 'notice', content: '后台作业已完成' } },
      { kind: 'transient', message: { role: 'system', content: '错误提示' } },
      { kind: 'transient', message: { role: 'system', content: '', compaction: { status: 'done', summary: '摘要原文\n' } } },
      { kind: 'transient', message: { role: 'assistant', content: '', isLoading: true } },
    ] });
  });

  it('DB引用带清除思考的明确覆盖和原始内容兜底', () => {
    expect(createHistorySnapshot([message({ dbId: 'row-1', reasoningContent: undefined })])).toEqual({ entries: [
      {
        kind: 'stored', id: 'row-1', reasoningContent: null,
        fallback: { role: 'user', content: '原文\r\n', dbId: 'row-1' },
      },
    ] });
  });

  it('已落库的长思考只传一份，缺行时仍有完整正文和思考覆盖值', () => {
    const reasoningContent = 'A'.repeat(1024 * 1024) + '\r\n最后一行🙂';
    const row = message({ dbId: 'row-2', role: 'assistant', reasoningContent });
    const wire = JSON.stringify(createHistorySnapshot([row]));
    expect(wire.length).toBeLessThan(reasoningContent.length + 512);
    expect(JSON.parse(wire)).toEqual({ entries: [{
      kind: 'stored', id: 'row-2', reasoningContent,
      fallback: { role: 'assistant', content: row.content, dbId: 'row-2' },
    }] });
  });

  it('显式空串覆盖库中思考，未落库的消息仍自带思考', () => {
    const stored = message({ dbId: 'row-3', role: 'assistant', reasoningContent: '' });
    const live = message({ role: 'assistant', reasoningContent: '完整思考' });
    expect(createHistorySnapshot([stored, live])).toStrictEqual({ entries: [
      { kind: 'stored', id: 'row-3', reasoningContent: '', fallback: { role: 'assistant', content: stored.content, dbId: 'row-3' } },
      { kind: 'transient', message: { role: 'assistant', content: live.content, reasoningContent: '完整思考' } },
    ] });
  });

  it('展示副本 reasoningDisplay 绝不进快照（协议行为不受界面改动影响）', () => {
    // live 工具轮会把 reasoningContent 清空、推理正文只留在展示副本里给界面看。
    // 快照必须仍按协议字段发 null —— 展示副本一旦漏进请求历史，就会改变发给模型的内容。
    const snapshot = createHistorySnapshot([
      message({ dbId: 'row-1', role: 'assistant', content: '', reasoningDisplay: '搬走的思考' }),
      message({ id: 'live', role: 'assistant', content: '', reasoningDisplay: '搬走的思考' }),
    ]);
    expect(JSON.stringify(snapshot)).not.toContain('reasoningDisplay');
    expect(JSON.stringify(snapshot)).not.toContain('搬走的思考');
    expect(snapshot.entries[0]).toMatchObject({ kind: 'stored', reasoningContent: null });
  });

  it('实时工具结果和缺行兜底对相同正文只传一份，保留参数、关联 ID 和图片', () => {
    const content = '命令输出\r\n';
    const tool = { toolName: 'view_image', toolCallId: 'call-1', arguments: { path: '/a.png' } };
    const row = message({
      role: 'tool', content, imagePaths: ['images/a.webp'],
      toolResult: { ...tool, result: content, summary: '', success: true, blocked: false },
    });
    const raw = { role: 'tool', content, imagePaths: row.imagePaths, toolResult: tool };
    expect(createHistorySnapshot([row, { ...row, dbId: 'row-1' }])).toStrictEqual({ entries: [
      { kind: 'transient', message: raw },
      { kind: 'stored', id: 'row-1', reasoningContent: null, fallback: { ...raw, dbId: 'row-1' } },
    ] });
    expect(row.toolResult?.result).toBe(content);
  });

  it('快照之后修改消息或嵌套工具参数不会改掉在途输入', () => {
    const original = message({
      role: 'tool', imagePaths: ['images/one.png'],
      toolResult: { toolName: 'read_file', toolCallId: 'call-1', arguments: { paths: ['/a'] }, result: '旧结果', summary: '', success: true, blocked: false },
    });
    const snapshot = createHistorySnapshot([original]);
    original.content = '新正文';
    original.imagePaths!.push('images/two.png');
    (original.toolResult!.arguments!.paths as string[]).push('/b');
    original.toolResult!.result = '新结果';
    expect(snapshot.entries[0]).toEqual({ kind: 'transient', message: {
      role: 'tool', content: '原文\r\n', imagePaths: ['images/one.png'],
      toolResult: { toolName: 'read_file', result: '旧结果', arguments: { paths: ['/a'] }, toolCallId: 'call-1' },
    } });
  });

  it('展示元数据不进入历史快照，附件正文仍完整保留', () => {
    const original = message({
      content: '问题\n\n===== 文件名: a.log =====\n日志\r\n\r\n',
      userInput: { version: 1, text: '问题', textAttachments: [{ id: 'file', name: 'a.log', content: '日志\r\n\r\n' }] },
      isThinking: false, turnState: 'failed',
    });
    expect(createHistorySnapshot([original])).toEqual({ entries: [
      { kind: 'transient', message: { role: 'user', content: original.content } },
    ] });
  });

  it('长正文和普通工具参数无需再序列化，快照独立于之后的修改', () => {
    const content = '正文\n'.repeat(100000);
    const call = { id: 'call', name: 'write_file', arguments: { path: '/a', content }, disposition: 'Allow' as const };
    const original = message({ role: 'assistant', content, dbId: 'saved', toolCalls: [call], toolCall: call });
    const snapshot = createHistorySnapshot([original]);
    call.arguments.content = '新内容';
    original.toolCalls!.length = 0;
    const frozen = { id: 'call', name: 'write_file', arguments: { path: '/a', content } };
    expect(snapshot.entries[0]).toMatchObject({
      kind: 'stored', fallback: { content, toolCalls: [frozen], toolCall: frozen },
    });
  });

  it('嵌套参数和非标准值与原有 JSON 取样一致，包含特殊的属性名', () => {
    const args = { nested: [{ value: 1 }, undefined], invalid: Infinity, omitted: undefined, offset: -0 };
    const special = JSON.parse('{"__proto__":"字符串","constructor":"原样"}');
    const calls = [args, special].map((arguments_, i) => ({
      id: 'call' + i, name: 'test', arguments: arguments_, disposition: 'Allow' as const,
    }));
    const row = message({ role: 'assistant', toolCalls: calls });
    const expected = JSON.parse(JSON.stringify(calls.map(({ id, name, arguments: a }) => ({ id, name, arguments: a }))));
    const snapshot = createHistorySnapshot([row]);
    args.nested[0]!.value = 2;
    special.constructor = '修改后';
    expect(snapshot.entries[0]).toStrictEqual({ kind: 'transient', message: {
      role: 'assistant', content: row.content, toolCalls: expected,
    } });
  });
});

interface HistoryFixture {
  name: string;
  snapshot: HistorySnapshot;
  storedMessages: StoredMessage[];
}

describe('与 Rust 共用的历史输入夹具', () => {
  // expected 模型输出由 Rust 验证；这里钉住 UI 重载/取样交给后端的原始输入。
  it.each(fixtures as unknown as HistoryFixture[])('$name', (fixture) => {
    const rows = new Map(fixture.storedMessages.map((row) => [row.id, row]));
    const messages = fixture.snapshot.entries.map((entry, index) => {
      const row = entry.kind === 'stored' ? rows.get(entry.id) : undefined;
      if (row && entry.kind === 'stored') {
        return { ...storedMessageToAgentMessage(row), reasoningContent: entry.reasoningContent ?? undefined };
      }
      const raw = entry.kind === 'stored' ? entry.fallback : entry.message;
      return { id: `fixture-${index}`, timestamp: '', ...raw } as AgentMessage;
    });
    // 与真实 IPC 一样省略 undefined；旧损坏 tool JSON 的缺字段也保持同一形状。
    expect(JSON.parse(JSON.stringify(createHistorySnapshot(messages)))).toEqual(fixture.snapshot);
  });
});
