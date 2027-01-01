// @vitest-environment jsdom
// 需要 jsdom：sessionStore 间接引入终端单例（xterm 在 import 期就取 `self`）。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { listenMock, agentStartTask, agentDeleteMessageImage, agentStopTask } = vi.hoisted(() => ({
  listenMock: vi.fn(),
  agentStartTask: vi.fn(),
  agentDeleteMessageImage: vi.fn(),
  agentStopTask: vi.fn(),
}));

vi.mock('@tauri-apps/api/event', () => ({ listen: listenMock }));
const { agentRequestInterjection, agentChangeInterjection } = vi.hoisted(() => ({
  agentRequestInterjection: vi.fn(),
  agentChangeInterjection: vi.fn(),
}));
vi.mock('@/lib/tauri', () => ({
  agentRequestInterjection,
  agentChangeInterjection,
  agentStartTask,
  agentStopTask,
  agentDeleteMessageImage,
  // 发任务前补齐完整活跃段；这些用例的会话没有落库历史。
  agentLoadFullActiveMessages: vi
    .fn()
    .mockResolvedValue({ messages: [], hasEarlier: false, activeTruncated: false }),
  agentSaveUserMessage: vi.fn().mockResolvedValue(undefined),
  agentSaveMessageImages: vi.fn().mockResolvedValue(['/saved/new.webp']),
  agentReadMessageImage: vi.fn(),
  agentGetLocalFileName: vi.fn(),
  agentReadLocalFile: vi.fn(),
}));

import {
  MAX_QUEUED_MESSAGES,
  drainQueue,
  initAgentQueue,
  useAgentQueueStore,
} from '@/stores/agentQueueStore';
import { draftKeyFor, resetAgentDrafts, useAgentDraftStore } from '@/stores/agentDraftStore';
import { useConversationStore } from '@/stores/conversationStore';
import { useSessionStore } from '@/stores/sessionStore';
import { finalizeTaskLocally, useTaskStore } from '@/stores/taskStore';
import { attachStreamListener, cleanupTaskListeners } from './agentStreamManager';
import { useSettingsStore } from './settingsStore';
import { createModel } from '@/lib/llmRegistry';
import type { AgentTask } from '@/lib/types';
import type { DetachedDraft } from '@/stores/agentDraftStore';

const CONV = 'conv-a';
const SESSION = 's1';

function detached(text: string, extra: Partial<DetachedDraft> = {}): DetachedDraft {
  return {
    text,
    images: [],
    textAttachments: [],
    skills: [],
    userInput: { version: 1, text, textAttachments: [] },
    ...extra,
  };
}

function queue(text: string, extra: Partial<DetachedDraft> = {}) {
  return useAgentQueueStore.getState().enqueue({
    conversationId: CONV,
    sessionId: SESSION,
    connectionId: 'cfg-1',
    draft: detached(text, extra),
  });
}

function seedConversation() {
  useConversationStore.setState((s) => ({
    conversations: {
      ...s.conversations,
      [CONV]: {
        id: CONV,
        connectionId: 'cfg-1',
        title: '会话',
        createdAt: new Date().toISOString(),
        updatedAt: new Date().toISOString(),
      },
    },
    messages: {
      ...s.messages,
      [CONV]: [
        { id: 'm1', role: 'user', content: '开头', timestamp: new Date().toISOString() },
      ],
    },
    activeConversationId: CONV,
  }));
}

function seedSession(status: 'connected' | 'disconnected' = 'connected') {
  useSessionStore.setState((s) => ({
    sessions: {
      ...s.sessions,
      [SESSION]: {
        id: SESSION,
        connectionId: 'conn-1',
        configId: 'cfg-1',
        status,
        createdAt: new Date().toISOString(),
      },
    },
  }));
}

function seedRunningTask(id = 'task-1'): AgentTask {
  const task: AgentTask = {
    id,
    sessionId: SESSION,
    conversationId: CONV,
    prompt: '正在跑',
    mode: 'agent',
    status: 'executing',
    createdAt: new Date().toISOString(),
  };
  useTaskStore.setState((s) => ({ tasks: { ...s.tasks, [id]: task } }));
  return task;
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

let detach: () => void;

beforeEach(() => {
  vi.clearAllMocks();
  listenMock.mockResolvedValue(() => {});
  agentStartTask.mockResolvedValue(undefined);
  agentStopTask.mockResolvedValue(undefined);
  agentRequestInterjection.mockResolvedValue(true);
  agentChangeInterjection.mockResolvedValue(true);
  agentDeleteMessageImage.mockResolvedValue(undefined);
  useAgentQueueStore.setState({ items: {}, paused: {} });
  useTaskStore.setState({ tasks: {}, activeTaskId: null, compacting: {} });
  resetAgentDrafts();
  seedConversation();
  seedSession();
  detach = initAgentQueue();
});

afterEach(() => detach());

describe('运行中插话', () => {
  const originalSettings = useSettingsStore.getState().settings;
  const store = () => useAgentQueueStore.getState();
  const items = () => store().items[CONV] ?? [];
  const selected = () => items()[1];
  const insert = () => store().insert(CONV, selected().id);
  const change = (force: boolean) => store().changeInsert(CONV, selected().id, force);
  let emit: (payload: object) => void;

  beforeEach(async () => {
    // 强制插入会通过正常开轮入口再次校验模型视觉能力。
    useSettingsStore.setState(({ settings }) => ({
      settings: { ...settings, llmRegistry: { ...settings.llmRegistry, models: [
        { ...createModel('fixture', 'vision'), vision: true },
      ] } },
    }));
    seedRunningTask();
    await attachStreamListener('task-1', CONV, 'loader');
    const callback = listenMock.mock.calls[0][1];
    emit = (payload) => callback({ payload });
    queue('仍然排队');
    queue('先做这个', {
      images: [{ id: 'i', name: '图.png', dataUrl: 'data:image/png;base64,AA==', persistedPath: 'old.webp' }],
    });
  });
  afterEach(() => {
    cleanupTaskListeners('task-1');
    useSettingsStore.setState({ settings: originalSettings });
  });

  it('保留输出尾字、图片和下一段回复，匹配落库事件后才移除，原任务继续跑', async () => {
    emit({ type: 'textDelta', text: '原回复尾字' });
    await insert();
    expect(agentRequestInterjection).toHaveBeenCalledWith(expect.objectContaining({
      taskId: 'task-1', prompt: '先做这个', imagesBase64: ['data:image/png;base64,AA=='],
    }));
    expect(selected().interjection?.phase).toBe('waiting');
    expect(agentDeleteMessageImage).not.toHaveBeenCalled();
    const requestId = selected().interjection!.requestId;
    const applied = { type: 'interjectionApplied', requestId, timestamp: new Date().toISOString(), dbId: 'db', imagePaths: ['new.webp'] };
    emit(applied);
    emit({ type: 'textDelta', text: '新回' });
    emit(applied);
    emit({ type: 'textDelta', text: '复' });
    expect(useTaskStore.getState().tasks['task-1'].status).toBe('executing');
    expect(agentStopTask).not.toHaveBeenCalled();
    expect(agentStartTask).not.toHaveBeenCalled();
    expect(items().map((m) => m.draft.text)).toEqual(['仍然排队']);
    expect(agentDeleteMessageImage).toHaveBeenCalledWith('old.webp');
    cleanupTaskListeners('task-1');
    const messages = useConversationStore.getState().messages[CONV];
    expect(messages.map((m) => m.content)).toEqual(['开头', '原回复尾字', '先做这个', '新回复']);
    expect(messages[2]).toMatchObject({ role: 'user', dbId: 'db', imagePaths: ['new.webp'] });
  });

  it('改回排队保留原顺序，再插入使用新请求，不接受旧的强制回执', async () => {
    await insert();
    const requestId = selected().interjection!.requestId;
    await change(false);
    expect(selected().interjection).toBeUndefined();
    await insert();
    expect(selected().interjection!.requestId).not.toBe(requestId);
    emit({ type: 'interjectionForced', requestId });
    expect(store().paused[CONV]?.kind).toBe('stopped');
    expect(items().map((m) => m.draft.text)).toEqual(['仍然排队', '先做这个']);
  });

  it('插话改写只修正同一次送达的正文，撤销、旧请求、其它对话都不能串入', async () => {
    await insert();
    const earlier = selected().interjection!.requestId;
    const rewrite = { type: 'pluginUserMessage', conversationId: CONV, requestId: earlier, text: '旧改写' };
    emit(rewrite);
    expect(selected().draft.text).toBe('先做这个');
    await change(false);
    await insert();
    const requestId = selected().interjection!.requestId;
    emit(rewrite);
    emit({ ...rewrite, requestId, conversationId: '其他会话' });
    expect(selected().interjection?.rewrittenText).toBeUndefined();
    emit({ ...rewrite, requestId, text: '正式改写' });
    expect(selected().draft.text).toBe('先做这个');
    emit({ type: 'interjectionApplied', requestId, timestamp: new Date().toISOString(), dbId: 'db', imagePaths: ['new.webp'] });
    expect(items().map((entry) => entry.draft.text)).toEqual(['仍然排队']);
    const conversation = useConversationStore.getState();
    expect(conversation.messages[CONV].find((m) => m.dbId === 'db')).toMatchObject({
      content: '正式改写',
      userInput: { pluginRewritten: true, text: '正式改写', textAttachments: [] },
      imagePaths: ['new.webp'],
    });
    expect(JSON.stringify(conversation.snapshotHistory(CONV))).not.toContain('先做这个');
  });

  it('切走后插话送达，原会话更新最近时间，当前会话不跳转', async () => {
    await insert();
    const requestId = selected().interjection!.requestId;
    const oldTime = '2020-01-01T00:00:00.000Z';
    useConversationStore.setState(({ conversations }) => ({
      activeConversationId: 'other',
      conversations: { ...conversations, [CONV]: { ...conversations[CONV], updatedAt: oldTime } },
    }));
    emit({ type: 'interjectionApplied', requestId, timestamp: new Date().toISOString(), dbId: 'db', imagePaths: ['new.webp'] });
    const state = useConversationStore.getState();
    expect(state.activeConversationId).toBe('other');
    expect(state.conversations[CONV].updatedAt).not.toBe(oldTime);
    const messages = state.messages[CONV];
    expect(messages[messages.length - 2]?.content).toBe('先做这个');
  });

  it('强制命令返回后仍等旧任务退出，仅发送指定条目一次', async () => {
    await insert();
    const requestId = selected().interjection!.requestId;
    await Promise.all([change(true), change(true)]);
    expect(agentChangeInterjection).toHaveBeenCalledTimes(1);
    expect(agentChangeInterjection).toHaveBeenCalledWith('task-1', requestId, true);
    expect(agentStartTask).not.toHaveBeenCalled();
    emit({ type: 'interjectionForced', requestId });
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(1));
    expect(agentStartTask.mock.calls[0][1]).toBe('先做这个');
    expect(items().map((m) => m.draft.text)).toEqual(['仍然排队']);
    cleanupTaskListeners(useTaskStore.getState().activeTaskId!);
  });

  it.each(['强制插入', '任务自然完成'])('%s后换视觉模型开新任务，保留本次仅路径约定及本机缓存', async (reason) => {
    store().remove(CONV, selected().id);
    const draft = useAgentDraftStore.getState();
    const key = draftKeyFor(CONV, SESSION);
    draft.restoreDetached(key, detached('检查', {
      images: [{ id: 'p', name: '图.png', dataUrl: 'data:image/png;base64,AA==', persistedPath: 'old.webp' }],
      userInput: { version: 1, text: '检查', textAttachments: [], imageOriginalPaths: ['/tmp/图.png'] },
    }));
    store().enqueue({ conversationId: CONV, sessionId: SESSION, draft: draft.takeDetachedDraft(key, false)! });
    await insert();
    const requestId = selected().interjection!.requestId;
    if (reason === '强制插入') {
      await change(true);
      emit({ type: 'interjectionForced', requestId });
    } else {
      emit({ type: 'done' });
    }
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledOnce());
    const [, prompt, , , history, , , , metadata] = agentStartTask.mock.calls[0];
    expect(prompt).toContain('/tmp/图.png');
    expect(metadata).toMatchObject({ imageOriginalPaths: ['/tmp/图.png'], imagePathsOnlyThisTurn: true });
    expect(history.entries.at(-2).message.imagePaths).toEqual(['/saved/new.webp']);
    cleanupTaskListeners(useTaskStore.getState().activeTaskId!);
  });

  it('已让出下一步不能改回排队，仍可强制结束未完成的并发调用', async () => {
    await insert();
    agentChangeInterjection.mockResolvedValueOnce(false);
    await change(false);
    expect(selected().interjection?.phase).toBe('reserved');
    await change(true);
    expect(agentChangeInterjection).toHaveBeenLastCalledWith('task-1', selected().interjection!.requestId, true);
  });

  it('普通停止优先于强制插入，即使迟到的强制回执匹配也不自动发送', async () => {
    await insert();
    const requestId = selected().interjection!.requestId;
    await change(true);
    await useTaskStore.getState().stopTask('task-1');
    emit({ type: 'interjectionForced', requestId });
    await settle();
    expect(agentStartTask).not.toHaveBeenCalled();
    expect(store().paused[CONV]?.kind).toBe('stopped');
    expect(selected().interjection).toBeUndefined();
  });

  it('普通停止未送达时仍撤回待插入消息，不丢弃原附件', async () => {
    await insert();
    const requestId = selected().interjection!.requestId;
    agentStopTask.mockRejectedValueOnce(new Error('断开'));
    await expect(useTaskStore.getState().stopTask('task-1')).rejects.toThrow('断开');
    expect(agentChangeInterjection).toHaveBeenCalledWith('task-1', requestId, false);
    expect(selected().interjection).toBeUndefined();
    expect(store().paused[CONV]?.kind).toBe('stopped');
    expect(agentDeleteMessageImage).not.toHaveBeenCalled();
  });

  it('启动阶段直接插话会等后端登记，再按原对话发送', async () => {
    useTaskStore.setState(({ tasks }) => ({ tasks: { 'task-1': { ...tasks['task-1'], starting: true } } }));
    store().enqueue({ conversationId: CONV, sessionId: SESSION, draft: detached('马上插入') }, true);
    await settle();
    expect(agentRequestInterjection).not.toHaveBeenCalled();
    useConversationStore.setState({ activeConversationId: 'other' });
    useTaskStore.setState(({ tasks }) => ({ tasks: { 'task-1': { ...tasks['task-1'], starting: false } } }));
    await vi.waitFor(() => expect(agentRequestInterjection).toHaveBeenCalledWith(expect.objectContaining({
      conversationId: CONV, prompt: '马上插入', taskId: 'task-1',
    })));
  });

  it('刚好自然完成时优先发送选中的一条，登记命令迟到不会重发', async () => {
    let resolve!: (value: boolean) => void;
    agentRequestInterjection.mockReturnValueOnce(new Promise<boolean>((ok) => { resolve = ok; }));
    const pending = insert();
    await vi.waitFor(() => expect(agentRequestInterjection).toHaveBeenCalled());
    emit({ type: 'done' });
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(1));
    resolve(false);
    await pending;
    expect(agentStartTask.mock.calls[0][1]).toBe('先做这个');
    expect(items().map((m) => m.draft.text)).toEqual(['仍然排队']);
    cleanupTaskListeners(useTaskStore.getState().activeTaskId!);
  });

  it('改回排队时任务刚好完成，按原顺序发送，不等撤回回执', async () => {
    await insert();
    let resolve!: (value: boolean) => void;
    agentChangeInterjection.mockReturnValueOnce(new Promise<boolean>((ok) => { resolve = ok; }));
    const changing = change(false);
    emit({ type: 'done' });
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(1));
    resolve(true);
    await changing;
    expect(agentStartTask.mock.calls[0][1]).toBe('仍然排队');
    expect(items().map((m) => m.draft.text)).toEqual(['先做这个']);
    expect(items()[0].interjection).toBeUndefined();
    cleanupTaskListeners(useTaskStore.getState().activeTaskId!);
  });

  it('后端拒绝插入时保留原附件和排队位置，显示实际原因', async () => {
    agentRequestInterjection.mockRejectedValueOnce({ kind: 'Agent', message: '模型不支持图片' });
    await insert();
    expect(selected().insertError).toBe('模型不支持图片');
    expect(selected().interjection).toBeUndefined();
    expect(agentDeleteMessageImage).not.toHaveBeenCalled();
  });
});

describe('发送队列：自然结束后自动发', () => {
  it('任务 completed 后发出队首，队列清空', async () => {
    seedRunningTask();
    queue('第二件事');
    useTaskStore.getState().updateTaskStatus('task-1', 'completed');
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(1));
    expect(agentStartTask.mock.calls[0][1]).toBe('第二件事');
    expect(useAgentQueueStore.getState().items[CONV]).toBeUndefined();
  });

  it('先进先出：一次只发一条，下一条等新一轮结束', async () => {
    seedRunningTask();
    queue('甲');
    queue('乙');
    useTaskStore.getState().updateTaskStatus('task-1', 'completed');
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(1));
    await settle();
    expect(agentStartTask).toHaveBeenCalledTimes(1);
    expect(useAgentQueueStore.getState().items[CONV]?.map((m) => m.draft.text)).toEqual(['乙']);

    // 甲这一轮收尾 → 乙发出
    const newTaskId = Object.keys(useTaskStore.getState().tasks).find((id) => id !== 'task-1')!;
    useTaskStore.getState().updateTaskStatus(newTaskId, 'completed');
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(2));
    expect(agentStartTask.mock.calls[1][1]).toBe('乙');
  });

  it('带文本附件/skill 的条目按原样把 userInput 交给 startTask', async () => {
    seedRunningTask();
    const userInput = {
      version: 1 as const,
      text: '看下',
      textAttachments: [{ id: 'a', name: 'x.txt', content: 'port=22' }],
    };
    queue('看下', { textAttachments: userInput.textAttachments, userInput });
    useTaskStore.getState().updateTaskStatus('task-1', 'completed');
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(1));
    // 第 9 个参数是 userInput；prompt 是拼装后的完整输入
    expect(agentStartTask.mock.calls[0][8]).toEqual(userInput);
    expect(agentStartTask.mock.calls[0][1]).toContain('port=22');
  });
});

describe('送往插件的用户输入', () => {
  it('首条标题等待落库且只用最终正文，保留建议卡引用、Skill 和附件原样', async () => {
    useConversationStore.setState(({ conversations }) => ({
      conversations: { ...conversations, [CONV]: { ...conversations[CONV], title: '新会话' } },
      messages: { [CONV]: [] },
      historyCoverage: { [CONV]: 'complete' },
    }));
    const userInput = {
      version: 1 as const,
      text: '待改写正文',
      replyTo: { toolCallId: 'suggest-1', question: '改写前的提议', switchedTo: 'agent' as const },
      textAttachments: [{ id: 'f', name: '文件', content: '附件正文' }],
      skills: [{ id: 's', skillId: 'skill', name: '技能', content: '指令' }],
    };
    const taskId = await useTaskStore.getState().startTask(SESSION, userInput.text, 'cfg-1', [], [], { userInput });
    const send = listenMock.mock.calls.find(([name]) => name === `agent://stream/${taskId}`)![1];
    const state = () => useConversationStore.getState();
    expect(state().conversations[CONV].title).toBe('新会话');
    const text = '图🌍'.repeat(16);
    send({ payload: { type: 'pluginUserMessage', conversationId: CONV, requestId: null, text } });
    send({ payload: { type: 'messageSaved', role: 'user', dbId: 'saved', conversationId: CONV } });
    expect(state().conversations[CONV].title).toBe('新会话');
    send({ payload: { type: 'conversationTitle', conversationId: CONV, dbId: 'saved', title: '图🌍'.repeat(15) } });
    expect(state().conversations[CONV].title).toBe('图🌍'.repeat(15));
    const message = state().messages[CONV][0];
    expect(message.userInput).toEqual({ ...userInput, text, pluginRewritten: true });
    expect(message.content).toContain('改写前的提议');
    expect(message.content).toContain('附件正文');
    expect(message.content).toContain('指令');
    expect(message.content).not.toContain(userInput.text);
    cleanupTaskListeners(taskId);
  });

  it('自动标题只认本次落库的用户消息，插件迟到不能覆盖手动改名', async () => {
    const setTitle = (title: string) => useConversationStore.setState(({ conversations }) => ({
      conversations: { ...conversations, [CONV]: { ...conversations[CONV], title } },
    }));
    setTitle('新会话');
    useConversationStore.setState({ messages: { [CONV]: [] }, historyCoverage: { [CONV]: 'complete' } });
    const taskId = await useTaskStore.getState().startTask(SESSION, '不要自动截断这段正文', 'cfg-1');
    const send = listenMock.mock.calls.find(([name]) => name === `agent://stream/${taskId}`)![1];
    const title = () => useConversationStore.getState().conversations[CONV].title;
    const arrival = (dbId: string, conversationId = CONV) =>
      send({ payload: { type: 'conversationTitle', dbId, conversationId, title: '插件标题' } });
    send({ payload: { type: 'messageSaved', role: 'user', dbId: 'saved', conversationId: CONV } });
    arrival('other');
    arrival('saved', 'other');
    expect(title()).toBe('新会话');
    arrival('saved');
    expect(title()).toBe('插件标题');
    setTitle('自己取的名字');
    arrival('saved');
    expect(title()).toBe('自己取的名字');
    cleanupTaskListeners(taskId);
  });
});

describe('发送队列：停止 / 出错 / 断连 → 暂停而不是替用户做主', () => {
  it('首条输入尚未处理便强制插话，只重开用户选中的一条，上轮保持完成', async () => {
    const history = useConversationStore.getState().messages[CONV];
    history[0].turnState = 'completed';
    queue('待处理的原队首');
    queue('强制插入');
    queue('其余条目');
    await drainQueue(CONV);
    const taskId = agentStartTask.mock.calls[0][5];
    const send = listenMock.mock.calls.find(([name]) => name === `agent://stream/${taskId}`)![1];
    const store = () => useAgentQueueStore.getState();
    const selected = store().items[CONV][0];
    await store().insert(CONV, selected.id);
    await store().changeInsert(CONV, selected.id, true);
    const requestId = store().items[CONV][0].interjection!.requestId;
    send({ payload: { type: 'pluginUserMessage', conversationId: CONV, requestId: null, text: null } });
    send({ payload: { type: 'interjectionForced', requestId } });
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(2));
    expect(agentStartTask.mock.calls[1][1]).toBe('强制插入');
    expect(store().items[CONV].map((entry) => entry.draft.text)).toEqual(['待处理的原队首', '其余条目']);
    const messages = useConversationStore.getState().messages[CONV];
    expect(messages[0].turnState).toBe('completed');
    expect(messages.some((message) => message.content === '待处理的原队首')).toBe(false);
    cleanupTaskListeners(agentStartTask.mock.calls[1][5]);
  });

  it.each(['error', 'cancelled', 'disconnect'])('插件回执前 %s，退回原队首并保留上一回合状态', async (outcome) => {
    queue('未放行');
    queue('下一条');
    const before = useConversationStore.getState().messages[CONV];
    await drainQueue(CONV);
    const taskId = agentStartTask.mock.calls[0][5];
    const send = listenMock.mock.calls.find(([name]) => name === `agent://stream/${taskId}`)![1];
    if (outcome === 'disconnect') {
      finalizeTaskLocally(taskId, 'cancelled');
    } else {
      send({ payload: { type: 'pluginUserMessage', conversationId: CONV, requestId: null, text: null } });
      send({ payload: { type: outcome, message: '未放行' } });
    }
    send({ payload: { type: 'done' } }); // 已拆通道，迟到的成功事件不能重新出队
    const state = useAgentQueueStore.getState();
    expect(state.items[CONV].map((entry) => entry.draft.text)).toEqual(['未放行', '下一条']);
    expect(state.paused[CONV]).toBeDefined();
    expect(useConversationStore.getState().messages[CONV]).toEqual(before);
    expect(useAgentDraftStore.getState().getDraft(draftKeyFor(CONV, SESSION)).text).toBe('');
    await drainQueue(CONV);
    expect(agentStartTask).toHaveBeenCalledTimes(1);
  });

  it('停止请求尚未返回就自然完成，也不自动发出下一条消息', async () => {
    seedRunningTask();
    queue('排着的');
    let confirm!: () => void;
    agentStopTask.mockReturnValueOnce(new Promise<void>((resolve) => { confirm = resolve; }));

    const stopping = useTaskStore.getState().stopTask('task-1');
    try {
      useTaskStore.getState().updateTaskStatus('task-1', 'completed');
      await settle();

      expect(agentStartTask).not.toHaveBeenCalled();
      expect(useAgentQueueStore.getState().paused[CONV]).toEqual({ kind: 'stopped' });
      expect(useAgentQueueStore.getState().items[CONV]).toHaveLength(1);
    } finally {
      confirm();
      await stopping;
    }
  });

  it('用户停止 → 暂停，不自动发；点继续后才发', async () => {
    seedRunningTask();
    queue('排着的');
    useTaskStore.getState().updateTaskStatus('task-1', 'cancelled');
    await settle();
    expect(agentStartTask).not.toHaveBeenCalled();
    expect(useAgentQueueStore.getState().paused[CONV]).toEqual({ kind: 'stopped' });
    expect(useAgentQueueStore.getState().items[CONV]).toHaveLength(1);

    useAgentQueueStore.getState().resume(CONV);
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(1));
    expect(useAgentQueueStore.getState().paused[CONV]).toBeUndefined();
  });

  it('任务失败 → 暂停并标明原因', async () => {
    seedRunningTask();
    queue('排着的');
    useTaskStore.getState().updateTaskStatus('task-1', 'failed');
    await settle();
    expect(agentStartTask).not.toHaveBeenCalled();
    expect(useAgentQueueStore.getState().paused[CONV]).toEqual({ kind: 'failed' });
  });

  it('SSH 会话已断开 → 条目保留并暂停', async () => {
    seedRunningTask();
    queue('排着的');
    seedSession('disconnected');
    useTaskStore.getState().updateTaskStatus('task-1', 'completed');
    await vi.waitFor(() =>
      expect(useAgentQueueStore.getState().paused[CONV]).toEqual({ kind: 'disconnected' }),
    );
    expect(agentStartTask).not.toHaveBeenCalled();
    expect(useAgentQueueStore.getState().items[CONV]).toHaveLength(1);
  });

  it('后端启动失败 → 暂停并带上原因，不继续灌下一条', async () => {
    seedRunningTask();
    queue('甲');
    queue('乙');
    agentStartTask.mockRejectedValueOnce(new Error('后端炸了'));
    useTaskStore.getState().updateTaskStatus('task-1', 'completed');
    await vi.waitFor(() => expect(useAgentQueueStore.getState().paused[CONV]).toBeDefined());
    const reason = useAgentQueueStore.getState().paused[CONV];
    expect(reason?.kind).toBe('startFailed');
    expect(agentStartTask).toHaveBeenCalledTimes(1);
    expect(useAgentQueueStore.getState().items[CONV]?.map((m) => m.draft.text)).toEqual(['乙']);
  });

  it('会话被后端占用时队首原样放回，恢复后只重试第一条', async () => {
    queue('甲');
    queue('乙');
    const original = useAgentQueueStore.getState().items[CONV];
    agentStartTask.mockRejectedValueOnce({ kind: 'ConversationBusy', message: '会话忙' });
    await drainQueue(CONV);
    expect(useAgentQueueStore.getState().items[CONV]).toEqual(original);
    expect(useAgentQueueStore.getState().paused[CONV]).toMatchObject({ kind: 'startFailed', detail: '会话忙' });
    expect(useConversationStore.getState().messages[CONV].map((m) => m.content)).toEqual(['开头']);

    useAgentQueueStore.getState().resume(CONV);
    await vi.waitFor(() => expect(agentStartTask).toHaveBeenCalledTimes(2));
    expect(agentStartTask.mock.calls.map((call) => call[1])).toEqual(['甲', '甲']);
    expect(useAgentQueueStore.getState().items[CONV]).toEqual(original.slice(1));
  });

  it('子 agent 的终态不触发队列', async () => {
    seedRunningTask();
    useTaskStore.setState((s) => ({
      tasks: {
        ...s.tasks,
        sub: {
          id: 'sub',
          sessionId: SESSION,
          conversationId: CONV,
          prompt: '子任务',
          mode: 'plan',
          status: 'executing',
          createdAt: new Date().toISOString(),
          parentTaskId: 'task-1',
        } satisfies AgentTask,
      },
    }));
    queue('排着的');
    useTaskStore.getState().updateTaskStatus('sub', 'completed');
    await settle();
    expect(agentStartTask).not.toHaveBeenCalled();
    expect(useAgentQueueStore.getState().paused[CONV]).toBeUndefined();
  });
});

describe('发送队列：管理操作', () => {
  it('drainQueue 在会话忙时什么都不做', async () => {
    seedRunningTask();
    queue('排着的');
    await drainQueue(CONV);
    expect(agentStartTask).not.toHaveBeenCalled();
    expect(useAgentQueueStore.getState().items[CONV]).toHaveLength(1);
  });

  it('超过上限拒绝入队', () => {
    for (let i = 0; i < MAX_QUEUED_MESSAGES; i++) expect(queue(`m${i}`)).toBe(true);
    expect(queue('多的一条')).toBe(false);
  });

  it('移除条目回收它落盘的图片；清空同理', () => {
    const image = { id: 'i', name: 'a.png', dataUrl: 'data:image/png;base64,AA==', persistedPath: '/saved/a.webp' };
    queue('带图', { images: [image] });
    const id = useAgentQueueStore.getState().items[CONV][0].id;
    useAgentQueueStore.getState().remove(CONV, id);
    expect(agentDeleteMessageImage).toHaveBeenCalledWith('/saved/a.webp');
    expect(useAgentQueueStore.getState().items[CONV]).toBeUndefined();
  });

  it('删除会话时队列随之清空', () => {
    queue('排着的');
    useConversationStore.setState((s) => {
      const conversations = { ...s.conversations };
      delete conversations[CONV];
      return { conversations };
    });
    expect(useAgentQueueStore.getState().items[CONV]).toBeUndefined();
  });

  it('取回编辑：条目回到该会话的草稿，队列移除', () => {
    queue('要改的话');
    const id = useAgentQueueStore.getState().items[CONV][0].id;
    expect(useAgentQueueStore.getState().pullBack(CONV, id)).toBe(true);
    expect(useAgentQueueStore.getState().items[CONV]).toBeUndefined();
    expect(useAgentDraftStore.getState().getDraft(draftKeyFor(CONV, null)).text).toBe('要改的话');
  });
});

describe('草稿脱离 / 还原', () => {
  it('takeDetachedDraft 不留下「正在发送」计数，restoreDetached 原样放回', () => {
    const key = draftKeyFor(CONV, SESSION);
    const drafts = useAgentDraftStore.getState();
    drafts.setText(key, '一段话');
    drafts.addSkill(key, { skillId: 'sk', name: 'deploy', content: '步骤' });
    const taken = drafts.takeDetachedDraft(key, true);
    expect(taken?.text).toBe('一段话');
    expect(taken?.skills).toHaveLength(1);
    expect(useAgentDraftStore.getState().sending[key]).toBeUndefined();
    expect(useAgentDraftStore.getState().getDraft(key).text).toBe('');

    useAgentDraftStore.getState().restoreDetached(key, taken!);
    const back = useAgentDraftStore.getState().getDraft(key);
    expect(back.text).toBe('一段话');
    expect(back.skills.map((s) => s.name)).toEqual(['deploy']);
  });

  it('空草稿取不到', () => {
    expect(useAgentDraftStore.getState().takeDetachedDraft(draftKeyFor(CONV, SESSION), true)).toBeNull();
  });
});
