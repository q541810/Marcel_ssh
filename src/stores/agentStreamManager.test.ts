import { describe, it, expect, afterEach, beforeEach, vi } from 'vitest';
import { useTaskStore } from '@/stores/taskStore';
import { useConversationStore } from '@/stores/conversationStore';
import {
  handleSubTaskStart,
  handleSubTaskFallback,
  extractSubTaskMeta,
  cleanupTaskListeners,
} from '@/stores/agentStreamManager';
import { handleAwaitingParent, handleToolResult } from '@/stores/agentStreamHandlers';
import { createDefaultStreamHandler } from '@/stores/storeStreamAdapter';
import type { ToolResultPayload } from '@/lib/types';

const { agentLoadConversation, agentGetConversation } = vi.hoisted(() => ({
  agentLoadConversation: vi.fn(),
  agentGetConversation: vi.fn(),
}));

vi.mock('@/lib/tauri', () => ({
  agentLoadConversation,
  agentGetConversation,
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => vi.fn()),
}));

function makeToolResult(overrides: Partial<ToolResultPayload> = {}): ToolResultPayload {
  return {
    type: 'toolResult',
    toolCallId: 'call-1',
    toolName: 'subagent',
    summary: '子agent完成：x',
    result: 'done',
    success: true,
    blocked: false,
    arguments: { description: 'x', prompt: 'p' },
    ...overrides,
  };
}

function seedParentTask(parentTaskId = 'parent-1', conversationId = 'main-conv') {
  useTaskStore.setState({
    tasks: {
      [parentTaskId]: {
        id: parentTaskId,
        sessionId: 's1',
        conversationId,
        prompt: 'main',
        mode: 'agent',
        status: 'executing',
        createdAt: new Date().toISOString(),
      },
    },
    activeTaskId: parentTaskId,
  });
  useConversationStore.setState({
    conversations: {
      [conversationId]: {
        id: conversationId,
        connectionId: 'conn-1',
        title: 'main',
        createdAt: new Date().toISOString(),
        updatedAt: new Date().toISOString(),
      },
    },
    messages: {},
    activeConversationId: conversationId,
  });
}

describe('subagent wiring', () => {
  beforeEach(() => {
    useTaskStore.setState({ tasks: {}, activeTaskId: null });
    useConversationStore.setState({ conversations: {}, messages: {}, activeConversationId: null });
    vi.clearAllMocks();
  });
  afterEach(() => {
    for (const id of Object.keys(useTaskStore.getState().tasks)) cleanupTaskListeners(id);
  });

  it('extractSubTaskMeta returns null for non-subtask results', () => {
    expect(extractSubTaskMeta(makeToolResult({ toolName: 'execute_command' }))).toBeNull();
    expect(extractSubTaskMeta(makeToolResult({ metadata: { foo: 1 } }))).toBeNull();
    expect(
      extractSubTaskMeta(
        makeToolResult({ metadata: { subTaskId: 't', subConversationId: 'c', status: 'running' } }),
      ),
    ).toBeNull();
  });

  it('extractSubTaskMeta parses completed metadata', () => {
    const meta = extractSubTaskMeta(
      makeToolResult({
        metadata: { subTaskId: 't1', subConversationId: 'c1', status: 'completed' },
      }),
    );
    expect(meta).toEqual({ subTaskId: 't1', subConversationId: 'c1', status: 'completed' });
  });

  it('subTaskStart registers conversation skeleton, task record and returns loading id', () => {
    const handler = createDefaultStreamHandler();
    seedParentTask();
    handleSubTaskStart(handler, 'parent-1', {
      type: 'subTaskStart',
      toolCallId: 'call-1',
      subTaskId: 'sub-1',
      subConversationId: 'sub-conv-1',
      description: 'explore nginx',
      prompt: 'look at /etc/nginx',
      parentConversationId: 'main-conv',
    });

    const taskStore = useTaskStore.getState();
    expect(taskStore.tasks['sub-1']).toMatchObject({
      id: 'sub-1',
      conversationId: 'sub-conv-1',
      mode: 'plan',
      status: 'planning',
      parentTaskId: 'parent-1',
      sessionId: 's1',
      prompt: 'look at /etc/nginx',
    });

    const convStore = useConversationStore.getState();
    expect(convStore.conversations['sub-conv-1']).toMatchObject({
      connectionId: 'conn-1',
      title: 'explore nginx（子agent）',
    });
    const msgs = convStore.messages['sub-conv-1'];
    expect(msgs).toHaveLength(2);
    expect(msgs[0].content).toBe('look at /etc/nginx');
    expect(msgs[1].isLoading).toBe(true);
  });

  it('subTaskStart with resumed=true reuses the sub-conversation: follow-up + new skeleton, new task record', () => {
    const handler = createDefaultStreamHandler();
    seedParentTask();
    const base = {
      type: 'subTaskStart' as const,
      toolCallId: 'call-1',
      subConversationId: 'sub-conv-1',
      description: 'explore nginx',
      parentConversationId: 'main-conv',
    };
    handleSubTaskStart(handler, 'parent-1', { ...base, subTaskId: 'sub-1', prompt: 'look at /etc/nginx' });
    // 第一轮失败收尾：骨架被清掉
    useConversationStore.setState((s) => ({
      messages: {
        ...s.messages,
        'sub-conv-1': s.messages['sub-conv-1'].filter((m) => !m.isLoading),
      },
    }));

    handleSubTaskStart(handler, 'parent-1', {
      ...base,
      toolCallId: 'call-2',
      subTaskId: 'sub-2',
      prompt: '接着查 upstream',
      resumed: true,
    });

    const taskStore = useTaskStore.getState();
    expect(taskStore.tasks['sub-2']).toMatchObject({ conversationId: 'sub-conv-1', parentTaskId: 'parent-1' });
    const msgs = useConversationStore.getState().messages['sub-conv-1'];
    expect(msgs.map((m) => m.content)).toEqual(['look at /etc/nginx', '接着查 upstream', '']);
    expect(msgs[2].isLoading).toBe(true);
  });

  it('重启后第一次续派：先把子对话已落库的历史补到最前面，再接这一轮', async () => {
    const handler = createDefaultStreamHandler();
    seedParentTask();
    // 重启后的样子：子对话只有元数据，消息桶是空的
    useConversationStore.setState((s) => ({
      conversations: {
        ...s.conversations,
        'sub-conv-1': {
          id: 'sub-conv-1',
          connectionId: 'conn-1',
          title: 'explore nginx（子agent）',
          createdAt: '2026-01-01T00:00:00Z',
          updatedAt: '2026-01-01T00:00:00Z',
          parentConversationId: 'main-conv',
        },
      },
      messages: {},
    }));
    agentLoadConversation.mockResolvedValue([
      {
        id: 'm1',
        conversationId: 'sub-conv-1',
        role: 'user',
        content: 'look at /etc/nginx',
        timestamp: '2026-01-01T00:00:00Z',
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        id: 'm2',
        conversationId: 'sub-conv-1',
        role: 'assistant',
        content: 'nginx listens on 80',
        timestamp: '2026-01-01T00:00:01Z',
        createdAt: '2026-01-01T00:00:01Z',
      },
    ]);

    handleSubTaskStart(handler, 'parent-1', {
      type: 'subTaskStart',
      toolCallId: 'call-2',
      subTaskId: 'sub-2',
      subConversationId: 'sub-conv-1',
      description: 'explore nginx',
      prompt: '接着查 upstream',
      parentConversationId: 'main-conv',
      resumed: true,
    });
    // 补历史是异步读库：等一拍
    await Promise.resolve();
    await Promise.resolve();

    const msgs = useConversationStore.getState().messages['sub-conv-1'];
    // 历史在前，本轮追问与骨架在后 —— 点开子对话看到的是完整上下文
    expect(msgs.map((m) => m.content)).toEqual([
      'look at /etc/nginx',
      'nginx listens on 80',
      '接着查 upstream',
      '',
    ]);
    expect(agentLoadConversation).toHaveBeenCalledWith('sub-conv-1');
  });

  it('重启后第一次续派补水：同文历史只丢库里最后一条（本轮追问的副本）', async () => {
    const handler = createDefaultStreamHandler();
    seedParentTask();
    // 重启后的样子：子对话只有元数据，消息桶是空的
    useConversationStore.setState((s) => ({
      conversations: {
        ...s.conversations,
        'sub-conv-1': {
          id: 'sub-conv-1',
          connectionId: 'conn-1',
          title: '继续（子agent）',
          createdAt: '2026-01-01T00:00:00Z',
          updatedAt: '2026-01-01T00:00:00Z',
          parentConversationId: 'main-conv',
        },
      },
      messages: {},
    }));
    const stored = [
      ['m1', 'user', '继续'],
      ['m2', 'assistant', '第一轮结论'],
      ['m3', 'user', '继续'],
      ['m4', 'assistant', '第二轮结论'],
      // 库里刚落下的本轮追问：与实时那条重复，补水时只丢这一条
      ['m5', 'user', '继续'],
    ].map(([id, role, content]) => ({
      id,
      conversationId: 'sub-conv-1',
      role,
      content,
      timestamp: '2026-01-01T00:00:00Z',
      createdAt: '2026-01-01T00:00:00Z',
    }));
    agentLoadConversation.mockResolvedValue(stored);

    handleSubTaskStart(handler, 'parent-1', {
      type: 'subTaskStart',
      toolCallId: 'call-2',
      subTaskId: 'sub-2',
      subConversationId: 'sub-conv-1',
      description: '继续',
      prompt: '继续',
      parentConversationId: 'main-conv',
      resumed: true,
    });
    await Promise.resolve();
    await Promise.resolve();

    const msgs = useConversationStore.getState().messages['sub-conv-1'];
    // 两条同文历史都保留；库里第三条（本轮追问的副本）被丢掉，实时追问留下
    expect(msgs.filter((m) => m.role === 'user').map((m) => m.id)).toEqual([
      'm1',
      'm3',
      'sub-user-sub-2',
    ]);
    expect(msgs.map((m) => m.id)).not.toContain('m5');
  });

  it('subTaskStart 续派：主 agent 的指令落成新的 user 消息，上一轮「已交回」的旧任务被收掉', () => {
    const handler = createDefaultStreamHandler();
    seedParentTask();
    const base = {
      type: 'subTaskStart' as const,
      toolCallId: 'call-1',
      subConversationId: 'sub-conv-1',
      description: 'explore nginx',
      parentConversationId: 'main-conv',
    };
    handleSubTaskStart(handler, 'parent-1', { ...base, subTaskId: 'sub-1', prompt: 'look at /etc/nginx' });
    // 子 agent 交回：骨架被清掉，最后一条是交回的内容，任务记 awaiting_parent
    useConversationStore.setState((s) => ({
      messages: {
        ...s.messages,
        'sub-conv-1': [
          ...s.messages['sub-conv-1'].filter((m) => !m.isLoading),
          { id: 'hand-back', role: 'assistant' as const, content: '缺依赖，需要你决定用哪个源。', timestamp: '' },
        ],
      },
    }));
    useTaskStore.getState().updateTaskStatus('sub-1', 'awaiting_parent');
    expect(useTaskStore.getState().tasks['sub-1'].prompt).toBe('look at /etc/nginx');

    handleSubTaskStart(handler, 'parent-1', {
      ...base,
      toolCallId: 'call-2',
      subTaskId: 'sub-2',
      prompt: '用阿里源，继续',
      resumed: true,
    });

    const msgs = useConversationStore.getState().messages['sub-conv-1'];
    // 普通续派：原有消息之后接一条新的 user 消息（主 agent 的指令）和新骨架
    expect(msgs.map((m) => m.role)).toEqual(['user', 'assistant', 'user', 'assistant']);
    expect(msgs[2].content).toBe('用阿里源，继续');
    expect(msgs[3].isLoading).toBe(true);
    const tasks = useTaskStore.getState().tasks;
    expect(tasks['sub-1']).toMatchObject({ status: 'completed', prompt: '' });
    expect(msgs[0].content).toBe('look at /etc/nginx');
    expect(tasks['sub-2']).toMatchObject({ conversationId: 'sub-conv-1', status: 'planning', prompt: '用阿里源，继续' });
  });

  it.each(['收到结果后续派', '旧历史返回前续派'])('子 agent 交回后本轮已完成，%s也保留交回内容和新骨架', async (timing) => {
    seedParentTask();
    const handler = createDefaultStreamHandler();
    const first = {
      type: 'subTaskStart' as const, toolCallId: 'call-1', subTaskId: 'sub-1',
      subConversationId: 'sub-conv-1', parentConversationId: 'main-conv',
      description: '调查', prompt: '查一下依赖',
    };
    const report = '缺依赖，请决定用哪个源。';
    handleSubTaskStart(handler, 'parent-1', first);
    handleAwaitingParent(handler, first.subTaskId, first.subConversationId, 'sub-loading-sub-1', {
      toolCallId: 'hand-back', report,
    });
    expect(handler.getTask(first.subTaskId)?.status).toBe('awaiting_parent');
    const result = makeToolResult({
      result: report,
      metadata: {
        subConversationId: first.subConversationId, subTaskId: first.subTaskId,
        status: 'completed', kind: 'subagentHandBack',
      },
    });
    const meta = extractSubTaskMeta(result)!;
    agentGetConversation.mockResolvedValue(null);
    let release!: () => void;
    agentLoadConversation.mockReturnValue(new Promise((resolve) => {
      release = () => resolve([
        { id: 'db-user', role: 'user', content: first.prompt, timestamp: '' },
        { id: 'db-answer', role: 'assistant', content: report, timestamp: '' },
      ]);
    }));
    const fallback = handleSubTaskFallback(handler, 'parent-1', meta, first.description, first.prompt);
    handleToolResult(handler, 'parent-1', 'main-conv', '', result);
    await vi.waitFor(() => expect(handler.getTask(first.subTaskId)?.status).toBe('completed'));
    if (timing === '收到结果后续派') {
      release();
      await fallback;
    }
    expect(handler.getMessages('main-conv')[0].toolResult?.metadata).toEqual(result.metadata);
    expect(handler.getMessages(first.subConversationId)[0].turnState).toBe('awaiting_parent');
    handleSubTaskStart(handler, 'parent-1', {
      ...first, toolCallId: 'call-2', subTaskId: 'sub-2', prompt: '用默认源，继续', resumed: true,
    });
    release();
    await fallback;
    expect(handler.getMessages(first.subConversationId).map((m) => m.content)).toEqual([
      first.prompt, report, '用默认源，继续', '',
    ]);
    expect(handler.getMessages(first.subConversationId)[3]).toMatchObject({ id: 'sub-loading-sub-2', isLoading: true });
    expect(handler.getTask('sub-2')?.status).toBe('planning');
  });

  it('subTaskStart attaches sub-conversation link to the running task tool card', () => {
    const handler = createDefaultStreamHandler();
    seedParentTask();
    useConversationStore.setState({
      conversations: {
        'main-conv': {
          id: 'main-conv',
          connectionId: 'conn-1',
          title: 'main',
          createdAt: new Date().toISOString(),
          updatedAt: new Date().toISOString(),
        },
      },
      messages: {
        'main-conv': [
          {
            id: 'tool-msg-1',
            role: 'tool',
            content: '',
            timestamp: new Date().toISOString(),
            isExecuting: true,
            toolResult: {
              toolName: 'subagent',
              summary: '',
              result: '',
              success: true,
              blocked: false,
              toolCallId: 'call-1',
            },
          },
        ],
      },
      activeConversationId: 'main-conv',
    });

    handleSubTaskStart(handler, 'parent-1', {
      type: 'subTaskStart',
      toolCallId: 'call-1',
      subTaskId: 'sub-1',
      subConversationId: 'sub-conv-1',
      description: 'explore nginx',
      prompt: 'look at /etc/nginx',
      parentConversationId: 'main-conv',
    });

    const msg = useConversationStore.getState().messages['main-conv'][0];
    expect(msg.toolResult?.metadata).toEqual({
      subTaskId: 'sub-1',
      subConversationId: 'sub-conv-1',
      status: 'running',
    });
    // 不匹配 toolCallId 的消息不被触碰
    useConversationStore.setState({
      messages: {
        'main-conv': [
          {
            id: 'tool-msg-2',
            role: 'tool',
            content: '',
            timestamp: new Date().toISOString(),
            isExecuting: true,
            toolResult: {
              toolName: 'execute_command',
              summary: '',
              result: '',
              success: true,
              blocked: false,
              toolCallId: 'other-call',
            },
          },
        ],
      },
    });
    handleSubTaskStart(handler, 'parent-1', {
      type: 'subTaskStart',
      toolCallId: 'call-1',
      subTaskId: 'sub-9',
      subConversationId: 'sub-conv-9',
      description: 'x',
      prompt: 'p',
      parentConversationId: 'main-conv',
    });
    const other = useConversationStore.getState().messages['main-conv'][0];
    expect(other.toolResult?.metadata).toBeUndefined();
  });

  it('subTaskStart is idempotent for already registered subtask', () => {
    const handler = createDefaultStreamHandler();
    seedParentTask();
    handleSubTaskStart(handler, 'parent-1', {
      type: 'subTaskStart',
      toolCallId: 'call-1',
      subTaskId: 'sub-1',
      subConversationId: 'sub-conv-1',
      description: 'explore nginx',
      prompt: 'look at /etc/nginx',
      parentConversationId: 'main-conv',
    });
    handleSubTaskStart(handler, 'parent-1', {
      type: 'subTaskStart',
      toolCallId: 'call-1',
      subTaskId: 'sub-1',
      subConversationId: 'sub-conv-1',
      description: 'explore nginx',
      prompt: 'look at /etc/nginx',
      parentConversationId: 'main-conv',
    });

    const convStore = useConversationStore.getState();
    expect(convStore.messages['sub-conv-1']).toHaveLength(2);
  });

  it('toolResult fallback loads full messages from DB when subtask was never registered', async () => {
    seedParentTask();
    const handler = createDefaultStreamHandler();
    agentGetConversation.mockResolvedValue({
      id: 'sub-conv-2',
      connectionId: 'conn-1',
      title: 'explore nginx（子agent）',
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-01-01T00:00:00Z',
      parentConversationId: 'main-conv',
    });
    agentLoadConversation.mockResolvedValue([
      {
        id: 'm1',
        conversationId: 'sub-conv-1',
        role: 'user',
        content: 'look at /etc/nginx',
        timestamp: '2026-01-01T00:00:00Z',
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        id: 'm2',
        conversationId: 'sub-conv-1',
        role: 'assistant',
        content: 'nginx listens on 80',
        timestamp: '2026-01-01T00:00:01Z',
        createdAt: '2026-01-01T00:00:01Z',
      },
    ]);

    await handleSubTaskFallback(
      handler,
      'parent-1',
      { subTaskId: 'sub-2', subConversationId: 'sub-conv-2', status: 'completed' },
      'explore nginx',
      'look at /etc/nginx',
    );

    const taskStore = useTaskStore.getState();
    expect(taskStore.tasks['sub-2']).toMatchObject({ status: 'completed', prompt: '' });
    expect(taskStore.tasks['sub-2'].parentTaskId).toBe('parent-1');

    const convStore = useConversationStore.getState();
    // 兜底注册时从 DB 补齐 parentConversationId（"返回主对话"可用）
    expect(convStore.conversations['sub-conv-2'].parentConversationId).toBe('main-conv');
    const msgs = convStore.messages['sub-conv-2'];
    expect(msgs).toHaveLength(2);
    expect(msgs[0].content).toBe('look at /etc/nginx');
    expect(msgs[1].content).toBe('nginx listens on 80');
    expect(agentLoadConversation).toHaveBeenCalledWith('sub-conv-2');
  });

  it('toolResult fallback maps cancelled status', async () => {
    seedParentTask();
    const handler = createDefaultStreamHandler();
    agentLoadConversation.mockResolvedValue([]);

    await handleSubTaskFallback(
      handler,
      'parent-1',
      { subTaskId: 'sub-3', subConversationId: 'sub-conv-3', status: 'cancelled' },
      'x',
      'p',
    );

    expect(useTaskStore.getState().tasks['sub-3']).toMatchObject({ status: 'cancelled', prompt: '' });
  });

  it('toolResult fallback converges terminal status for already-registered subtask', async () => {
    const handler = createDefaultStreamHandler();
    // 子任务已由 subTaskStart 注册（planning）但 done 事件在 listener 挂载前
    // 丢失：fallback 必须把状态收敛为终态，而不是因为「已注册」直接跳过。
    seedParentTask();
    handleSubTaskStart(handler, 'parent-1', {
      type: 'subTaskStart',
      toolCallId: 'call-1',
      subTaskId: 'sub-4',
      subConversationId: 'sub-conv-4',
      description: 'explore nginx',
      prompt: 'look at /etc/nginx',
      parentConversationId: 'main-conv',
    });
    agentGetConversation.mockResolvedValue({
      id: 'sub-conv-4',
      connectionId: 'conn-1',
      title: 'explore nginx（子agent）',
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-01-01T00:00:00Z',
      parentConversationId: 'main-conv',
    });
    agentLoadConversation.mockResolvedValue([
      {
        id: 'm1',
        conversationId: 'sub-conv-4',
        role: 'user',
        content: 'look at /etc/nginx',
        timestamp: '2026-01-01T00:00:00Z',
        createdAt: '2026-01-01T00:00:00Z',
      },
      {
        id: 'm2',
        conversationId: 'sub-conv-4',
        role: 'assistant',
        content: 'nginx listens on 80',
        timestamp: '2026-01-01T00:00:01Z',
        createdAt: '2026-01-01T00:00:01Z',
      },
    ]);

    await handleSubTaskFallback(
      handler,
      'parent-1',
      { subTaskId: 'sub-4', subConversationId: 'sub-conv-4', status: 'completed' },
      'explore nginx',
      'look at /etc/nginx',
    );

    expect(useTaskStore.getState().tasks['sub-4'].status).toBe('completed');
    // 骨架 loading 还在 → 从 DB 全量替换，骨架被清理
    const msgs = useConversationStore.getState().messages['sub-conv-4'];
    expect(msgs.some((m) => m.isLoading)).toBe(false);
    expect(msgs).toHaveLength(2);
    expect(msgs[1].content).toBe('nginx listens on 80');
  });

  it.each(['补注册元数据', '补终态消息', '补终态时续派已落库'])('旧轮%s晚到，不抹掉续派指令，不接管新轮骨架', async (stage) => {
    seedParentTask();
    const handler = createDefaultStreamHandler();
    const old = {
      type: 'subTaskStart' as const, toolCallId: 'call-old', subTaskId: 'old',
      subConversationId: 'sub-conv', parentConversationId: 'main-conv',
      description: '调查', prompt: '查依赖',
    };
    const history = [
      { id: 'db-user', role: 'user', content: old.prompt, timestamp: '' },
      { id: 'db-answer', role: 'assistant', content: '查完了', timestamp: '' },
    ];
    let release!: () => void;
    const delay = new Promise<void>((resolve) => { release = resolve; });
    agentLoadConversation.mockResolvedValue(history);
    if (stage === '补注册元数据') {
      agentGetConversation.mockReturnValueOnce(delay.then(() => ({ connectionId: 'conn-1' })));
    } else {
      handleSubTaskStart(handler, 'parent-1', old);
      agentGetConversation.mockResolvedValue(null);
      agentLoadConversation.mockReturnValueOnce(delay.then(() => stage === '补终态时续派已落库'
        ? [...history, { id: 'db-new', role: 'user', content: '继续查版本', timestamp: '' }]
        : history));
    }
    const fallback = handleSubTaskFallback(handler, 'parent-1', {
      subTaskId: old.subTaskId, subConversationId: old.subConversationId, status: 'completed',
    }, old.description, old.prompt);
    if (stage !== '补注册元数据') await vi.waitFor(() => expect(agentLoadConversation).toHaveBeenCalled());
    handleSubTaskStart(handler, 'parent-1', {
      ...old, toolCallId: 'call-new', subTaskId: 'new', prompt: '继续查版本', resumed: true,
    });
    release();
    await fallback;
    const msgs = handler.getMessages(old.subConversationId);
    expect(msgs.map((m) => m.content)).toEqual([old.prompt, '查完了', '继续查版本', '']);
    expect(msgs.filter((m) => m.isLoading).map((m) => m.id)).toEqual(['sub-loading-new']);
    expect(handler.getTask('new')?.status).toBe('planning');
  });

  it('toolResult fallback does not overwrite live-streamed messages when skeleton is gone', async () => {
    // 正常 live 路径：骨架已被流事件消费（无 isLoading），fallback 不应覆盖
    // 已有的实时消息（工具结果到达时子任务已终态，但避免无谓的全量重载）。
    seedParentTask();
    const handler = createDefaultStreamHandler();
    useConversationStore.setState({
      conversations: {
        'sub-conv-5': {
          id: 'sub-conv-5',
          connectionId: 'conn-1',
          title: 'x（子agent）',
          createdAt: new Date().toISOString(),
          updatedAt: new Date().toISOString(),
          parentConversationId: 'main-conv',
        },
      },
      messages: {
        'sub-conv-5': [
          {
            id: 'live-1',
            role: 'user',
            content: 'p',
            timestamp: new Date().toISOString(),
          },
          {
            id: 'live-2',
            role: 'assistant',
            content: 'live streamed conclusion',
            timestamp: new Date().toISOString(),
          },
        ],
      },
    });
    useTaskStore.setState({
      tasks: {
        'sub-5': {
          id: 'sub-5',
          sessionId: 's1',
          conversationId: 'sub-conv-5',
          prompt: 'p',
          mode: 'plan',
          status: 'planning',
          createdAt: new Date().toISOString(),
          parentTaskId: 'parent-1',
        },
      },
    });
    agentLoadConversation.mockResolvedValue([
      {
        id: 'db-1',
        conversationId: 'sub-conv-5',
        role: 'assistant',
        content: 'db version of conclusion',
        timestamp: '2026-01-01T00:00:00Z',
        createdAt: '2026-01-01T00:00:00Z',
      },
    ]);

    await handleSubTaskFallback(
      handler,
      'parent-1',
      { subTaskId: 'sub-5', subConversationId: 'sub-conv-5', status: 'failed' },
      'x',
      'p',
    );

    expect(useTaskStore.getState().tasks['sub-5'].status).toBe('failed');
    const msgs = useConversationStore.getState().messages['sub-conv-5'];
    // 无 isLoading 骨架 → 保留实时消息
    expect(msgs[1].content).toBe('live streamed conclusion');
  });

  it('toolResult fallback fills connectionId from conversation meta when parent task is missing', async () => {
    // 重启恢复场景：父任务不在前端内存（tasks 为空），connectionId 从
    // agentGetConversation 补齐，子对话条目不落空。
    const handler = createDefaultStreamHandler();
    agentGetConversation.mockResolvedValue({
      id: 'sub-conv-6',
      connectionId: 'conn-9',
      title: 'x（子agent）',
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-01-01T00:00:00Z',
      parentConversationId: 'main-conv',
    });
    agentLoadConversation.mockResolvedValue([]);

    await handleSubTaskFallback(
      handler,
      'parent-1',
      { subTaskId: 'sub-6', subConversationId: 'sub-conv-6', status: 'completed' },
      'x',
      'p',
    );

    expect(
      useConversationStore.getState().conversations['sub-conv-6'].connectionId,
    ).toBe('conn-9');
    expect(
      useConversationStore.getState().conversations['sub-conv-6'].parentConversationId,
    ).toBe('main-conv');
  });
});
