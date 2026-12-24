import { beforeEach, describe, expect, it, vi } from 'vitest';
import { agentCompactConversation, agentStartTask } from './tauri';
import { createHistorySnapshot, type HistorySnapshot } from './historySnapshot';
import { composeUserInput } from './userInput';

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));

const snapshot: HistorySnapshot = {
  entries: [{ kind: 'transient', message: { role: 'user', content: '本轮原文', imagePaths: ['conversation/image.webp'] } }],
};

describe('Agent历史快照IPC', () => {
  beforeEach(() => vi.clearAllMocks());

  it('任务入口只发送原始快照，保留模型、来源与附件展示元数据', async () => {
    invoke.mockResolvedValue('task');
    const userInput = { version: 1 as const, text: '本轮原文', textAttachments: [] };
    expect(await agentStartTask('session', '本轮原文', 'agent', 'conversation', snapshot, 'task', 'model', undefined, userInput)).toBe('task');
    expect(invoke).toHaveBeenCalledWith('agent_start_task', {
      sessionId: 'session', prompt: '本轮原文', mode: 'agent', conversationId: 'conversation',
      historySnapshot: snapshot, taskId: 'task', modelId: 'model', origin: null, userInput,
    });
    expect(invoke.mock.calls[0][1]).not.toHaveProperty('history');
  });

  it('发送大附件只传两份正文，重试和手动压缩仍使用原快照', async () => {
    const content = 'A'.repeat(4 * 1024 * 1024) + '\r\n最后一行🙂\n';
    const input = {
      version: 1 as const, text: '看看',
      textAttachments: [{ id: 'log', name: 'build.log', content }],
    };
    const prompt = composeUserInput(input);
    const original = createHistorySnapshot([
      { id: 'new', role: 'user', content: prompt, timestamp: '', imagePaths: ['c/image.png'] },
      { id: 'pending', role: 'assistant', content: '', timestamp: '', isLoading: true },
    ]);
    await agentStartTask('s', prompt, 'agent', 'c', original, 'task', null, undefined, input);
    const wire = JSON.stringify(invoke.mock.calls[0][1]);
    expect(wire.length).toBeLessThan(content.length * 2 + 1024);
    const sent = JSON.parse(wire);
    expect(sent.prompt).toBeNull();
    expect(sent.historySnapshot).toEqual(original);
    expect(sent.historySnapshot.entries[0].message.content).toBe(prompt);
    expect(sent.userInput).toEqual(input);
    await agentCompactConversation('c', original, 'compact');
    expect(invoke.mock.calls[1][1].historySnapshot).toEqual(sent.historySnapshot);
  });

  it('不从同文旧消息、已落库消息、不同正文或通知中复用输入', async () => {
    const pending = { kind: 'transient' as const, message: { role: 'assistant' as const, content: '', isLoading: true } };
    const old = { kind: 'transient' as const, message: { role: 'user' as const, content: '旧消息' } };
    for (const entries of [
      [old, pending], [snapshot.entries[0], old, pending],
      [{ ...old, message: { ...old.message, content: '本轮原文', dbId: 'row' } }, pending],
    ]) {
      await agentStartTask('s', '本轮原文', 'agent', 'c', { entries });
      expect(invoke).toHaveBeenLastCalledWith('agent_start_task', expect.objectContaining({ prompt: '本轮原文' }));
    }
    await agentStartTask('s', '旧消息', 'auto', 'c', { entries: [old, pending] }, 'task', null, 'job_notice');
    expect(invoke).toHaveBeenLastCalledWith('agent_start_task', expect.objectContaining({ prompt: '旧消息' }));
  });

  it('作业唤醒仍保留原来的来源标记和缺省字段', async () => {
    await agentStartTask('session', '结算告知', 'auto', 'conversation', snapshot, 'task', null, 'job_notice');
    expect(invoke.mock.calls[0][1]).toMatchObject({ origin: 'job_notice', modelId: null, userInput: null });
  });

  it('手动压缩使用相同快照契约与已有事件通道id', async () => {
    await agentCompactConversation('conversation', snapshot, 'compact-task');
    expect(invoke).toHaveBeenCalledWith('agent_compact_conversation', {
      conversationId: 'conversation', taskId: 'compact-task', historySnapshot: snapshot,
    });
  });
});
