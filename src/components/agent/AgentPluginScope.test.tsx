// @vitest-environment jsdom
import { act, StrictMode, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PluginUiProvider } from '@/components/plugins/PluginUiProvider';
import { useAgentAttachments } from '@/hooks/useAgentAttachments';
import { createChannel, createModel, pluginChannelUrl } from '@/lib/llmRegistry';
import { hostOperationLabels as labels, type HostOperation } from '@/lib/pluginHost';
import type { UiRegistration } from '@/lib/pluginUi';
import type { AgentMessage as Message, AgentTask, Session, UserInputMetadata } from '@/lib/types';
import { composeUserInput } from '@/lib/userInput';
import { draftKeyFor, resetAgentDrafts, useAgentDraftStore } from '@/stores/agentDraftStore';
import { drainQueue, useAgentQueueStore } from '@/stores/agentQueueStore';
import { useConversationStore } from '@/stores/conversationStore';
import { storedMessageToAgentMessage } from '@/stores/messageConversion';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useTaskStore } from '@/stores/taskStore';
import { AgentInputPlugins } from './AgentInputPlugins';
import { AgentComposerLayout } from './AgentComposerLayout';
import { AgentPluginScope } from './AgentPluginScope';
import { AgentTextarea } from './AgentDraft';
import AgentMessage from './AgentMessage';
import { MessageJumpContext } from './messageJumpContext';

const invoke = vi.hoisted(() => vi.fn());
const open = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/plugin-dialog', () => ({ open }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke,
}));
vi.mock('@/stores/sessionStore', async () => {
  const { create } = await import('zustand');
  return { useSessionStore: create(() => ({ activeSessionId: null, sessions: {} })) };
});
vi.mock('@/stores/connectionStore', async () => {
  const { create } = await import('zustand');
  return { useConnectionStore: create(() => ({ connections: [{ id: 'server', name: '测试机' }] })) };
});
vi.mock('./UserMessageAttachments', () => ({ default: () => <span>已附文件</span> }));

const timestamp = '2026-12-31T09:00:00Z';
const session: Session = {
  id: 'one', configId: 'server', connectionId: 'host', status: 'connected', createdAt: timestamp, connectionEpoch: 1,
};
const task: AgentTask = {
  id: 'work', conversationId: 'chat', sessionId: 'one', prompt: '私密指令', status: 'executing',
  mode: 'agent', createdAt: timestamp,
};
const draftKey = draftKeyFor('chat', 'one');
const draft = () => useAgentDraftStore.getState().getDraft(draftKey);
let root: Root;
let mount: HTMLDivElement;
let entries: UiRegistration[];
let message: Message | undefined;

function entry(operation: HostOperation, input = '', slot = 'agent.input.left'): UiRegistration {
  return {
    pluginId: 'test.agent', pluginName: '表单', revision: 'r1', hostOperations: [operation],
    contribution: {
      id: operation, label: labels[operation], slot,
      inline: {
        kind: 'row', children: [
          { kind: 'host', operation, label: labels[operation], input, field: 'result' },
          { kind: 'input', id: 'result', label: '返回值', multiline: true },
        ],
      },
    },
  };
}

function Panel({ enabled, live }: { enabled: boolean; live: boolean }) {
  const attachments = useAgentAttachments({
    sessionId: session.id, conversationId: 'chat', canInteract: true, visionEnabled: false,
    subscribeText: false,
  });
  const input = useRef<HTMLTextAreaElement>(null);
  const editor = <AgentTextarea draftKey={draftKey} maxHeight={300} ref={input} aria-label="发送区" />;
  return (
    <AgentPluginScope session={session} enabled={enabled} attachments={attachments}
      inputRef={input} userJustSentRef={useRef(false)}>
      <MessageJumpContext.Provider value={live ? { conversationId: 'chat' } : null}>
        {message && <AgentMessage message={message} />}
      </MessageJumpContext.Provider>
      {entries.some((item) => item.contribution.slot === 'agent.composer')
        ? <AgentComposerLayout enabled={enabled} conversationId="chat" commandOpen={false}
            editor={editor} tools={null} actions={() => null} />
        : <>{editor}<AgentInputPlugins /></>}
    </AgentPluginScope>
  );
}

async function render(mobile = false, enabled = true, live = true) {
  await act(async () => root.render(
    <StrictMode><PluginUiProvider mobile={mobile}><Panel enabled={enabled} live={live} /></PluginUiProvider></StrictMode>,
  ));
}

function button(operation: HostOperation) {
  return mount.querySelector<HTMLButtonElement>('button[title="' + labels[operation] + '"]')!;
}
function output(operation: HostOperation) {
  return button(operation).closest('[data-plugin-ui-inline]')!.querySelector('textarea')!.value;
}
async function request(operation: HostOperation) {
  await act(async () => {
    button(operation).click();
    await import('@/mobile/ui/MobileSheet');
  });
}
async function answer(accept = true) {
  const buttons = Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button'));
  const target = buttons.find((b) => b.textContent === (accept ? '允许一次' : '取消') && !b.disabled);
  if (!target) throw new Error('没有找到确认按钮。');
  await act(async () => target.click());
}

beforeEach(() => {
  open.mockReset();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  invoke.mockReset().mockImplementation(async (cmd) => {
    if (cmd === 'plugin_ui_list') return entries;
    if (cmd === 'plugin_ui_check_host') return;
    throw new Error('额外调用 ' + cmd);
  });
  entries = [];
  message = undefined;
  mount = document.createElement('div');
  document.body.append(mount);
  root = createRoot(mount);
  useSessionStore.setState({ activeSessionId: session.id, sessions: { one: session } });
  useConversationStore.setState({
    activeConversationId: 'chat',
    activeConversationBySession: { one: 'chat' },
    conversations: {
      chat: { id: 'chat', title: '当前对话', connectionId: 'server', createdAt: timestamp, updatedAt: timestamp },
    },
    messages: { chat: [] },
  });
  useAgentDraftStore.getState().setText(draftKey, '原草稿');
});

afterEach(() => {
  act(() => root.unmount());
  mount.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  resetAgentDrafts();
  useAgentQueueStore.setState(useAgentQueueStore.getInitialState(), true);
  useConversationStore.setState(useConversationStore.getInitialState(), true);
  useSettingsStore.setState(useSettingsStore.getInitialState(), true);
  useTaskStore.setState(useTaskStore.getInitialState(), true);
});

describe('主对话宿主动作', () => {
  it.each([false, true])('重排编辑器不自动授权草稿，拒绝和撤权后原生草稿不进入插件表单，手机 %s', async (mobile) => {
    const read = entry('draft.read', '', 'agent.composer');
    read.contribution.mode = 'replace';
    read.contribution.inline = { kind: 'stack', children: [
      read.contribution.inline!, { kind: 'native', id: 'editor' },
      { kind: 'text', text: '模板 {{values.editor}} {{context.draft}}' },
    ] };
    entries = [read];
    await render(mobile);
    const original = mount.querySelector<HTMLTextAreaElement>('[aria-label="发送区"]')!;
    expect(original.value).toBe('原草稿');
    expect(output('draft.read')).toBe('');
    await request('draft.read');
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain('原草稿');
    await answer(false);
    expect(output('draft.read')).toBe('');
    await request('draft.read');
    await answer();
    expect(output('draft.read')).toBe('原草稿');
    expect(mount.textContent).not.toContain('模板 原草稿');
    await render(mobile, false);
    expect(button('draft.read')).toBeNull();
    expect(mount.querySelector('[aria-label="发送区"]')).toBe(original);
    expect(original.value).toBe('原草稿');
    await render(mobile);
    expect(output('draft.read')).toBe('');
    expect(JSON.stringify(invoke.mock.calls)).not.toContain('原草稿');
  });

  it.each([false, true])('确认只显示真实草稿，不读附件、技能或插件伪造的预览，手机 %s', async (mobile) => {
    entries = [entry('draft.read', '伪造内容')];
    useAgentDraftStore.getState().addSkill(draftKey, { skillId: 'one', name: '技能', content: '私密技能' });
    await render(mobile);
    expect(output('draft.read')).toBe('');
    await request('draft.read');
    const preview = document.querySelector('[role="dialog"]')?.textContent;
    expect(preview).toContain('原草稿');
    expect(preview).not.toMatch(/伪造内容|私密技能/);
    await answer(false);
    expect(output('draft.read')).toBe('');
    await request('draft.read');
    await answer();
    expect(output('draft.read')).toBe('原草稿');
    expect(JSON.stringify(invoke.mock.calls)).not.toMatch(/原草稿|私密技能/);
    await render(mobile, false);
    expect(button('draft.read').disabled).toBe(true);
    expect(output('draft.read')).toBe('');
  });

  it('在选区之后插入，覆盖只改文字，保留附件和技能', async () => {
    entries = [entry('draft.insert', '插入'), entry('draft.replace', '结果')];
    const before = useAgentDraftStore.getState();
    before.addSkill(draftKey, { skillId: 'one', name: '技能', content: '保留' });
    const files = [{ id: 'f', name: '一.txt', kind: 'text' as const, status: 'ready' as const, content: '私密附件' }];
    useAgentDraftStore.setState({ drafts: { [draftKey]: { ...draft(), attachments: files } } });
    await render();
    const textarea = mount.querySelector<HTMLTextAreaElement>('textarea[aria-label="发送区"]')!;
    textarea.setSelectionRange(0, 1);
    await request('draft.insert');
    await answer();
    expect(draft().text).toBe('原插入草稿');
    await request('draft.replace');
    await answer();
    expect(draft().text).toBe('结果');
    expect(draft().attachments).toBe(files);
    expect(draft().skills[0].content).toBe('保留');
  });

  it('确认期间草稿被编辑或同标签重连，不能把迟到的结果写回', async () => {
    entries = [entry('draft.replace', '迟到结果')];
    await render();
    await request('draft.replace');
    act(() => useAgentDraftStore.getState().setText(draftKey, '新文字'));
    await answer();
    expect(draft().text).toBe('新文字');
    expect(mount.textContent).toContain('草稿或插入位置已变化');
    await request('draft.replace');
    useSessionStore.setState({ sessions: { one: { ...session, connectionEpoch: 2 } } });
    await answer();
    expect(draft().text).toBe('新文字');
    expect(mount.textContent).toContain('请从当前对话重新打开');
  });

  it('手机选完文件再次核对授权，已撤权时不导入，重试后也不把路径交给插件', async () => {
    entries = [entry('draft.attach', '/插件指定.txt')];
    const add = vi.spyOn(useAgentDraftStore.getState(), 'importPaths').mockResolvedValue(undefined);
    open.mockResolvedValue(['/用户选择.txt']);
    await render(true);
    await request('draft.attach');
    expect(open).not.toHaveBeenCalled();
    invoke.mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error('权限已撤回'));
    await answer();
    expect(open).toHaveBeenCalledOnce();
    expect(add).not.toHaveBeenCalled();
    expect(mount.textContent).toContain('权限已撤回');
    await request('draft.attach');
    await answer();
    expect(add).toHaveBeenCalledWith(draftKey, ['/用户选择.txt']);
    expect(output('draft.attach')).toBe('请在草稿中查看附件');
    expect(JSON.stringify(invoke.mock.calls)).not.toContain('/用户选择.txt');
  });

  it('插件授权返回前关闭入口，不能改动草稿', async () => {
    entries = [entry('draft.replace', '迟到结果')];
    await render();
    await request('draft.replace');
    let resume!: () => void;
    invoke.mockReturnValueOnce(new Promise<void>((resolve) => { resume = resolve; }));
    await answer();
    await render(false, false);
    await act(async () => resume());
    expect(draft().text).toBe('原草稿');
  });

  it('同一机器的另一标签已接管原对话，即使旧视图还在也不能继续发送', async () => {
    entries = [entry('chat.send', '旧视图消息')];
    const start = vi.spyOn(useTaskStore.getState(), 'startTask').mockResolvedValue('task');
    await render(true);
    await request('chat.send');
    useSessionStore.setState({ sessions: { one: session, two: { ...session, id: 'two' } } });
    useConversationStore.setState({ activeConversationBySession: { two: 'chat' } });
    await answer();
    expect(mount.textContent).toContain('请从当前对话重新打开');
    expect(start).not.toHaveBeenCalled();
    expect(useAgentQueueStore.getState().items.chat).toBeUndefined();
  });

  it('只分享选中消息的已显示正文，引用走宿主，不把正文藏入操作结果', async () => {
    entries = [entry('chat.read', '伪造内容', 'agent.message.after'), entry('chat.quote', '', 'agent.message.after')];
    const userInput: UserInputMetadata = {
      version: 1, text: '普通正文\n第二行',
      textAttachments: [{ id: 'f', name: '一.txt', content: '附件内容' }],
      replyTo: { toolCallId: 'q', question: '私密引用' },
    };
    message = { id: 'visible', role: 'user', timestamp, content: composeUserInput(userInput), userInput };
    useConversationStore.setState({ messages: { chat: [message] } });
    await render();
    await request('chat.read');
    const preview = document.querySelector('[role="dialog"]')?.textContent;
    expect(preview).toContain('普通正文');
    expect(preview).not.toMatch(/伪造内容|私密引用|附件内容/);
    await answer();
    expect(output('chat.read')).toBe(userInput.text);
    await request('chat.quote');
    await answer();
    expect(output('chat.quote')).not.toContain('普通正文');
    expect(draft().text).toBe('原草稿\n\n> 普通正文\n> 第二行\n\n');
    await render(false, true, false);
    expect(button('chat.read').disabled).toBe(true);
  });

  const imageInput: UserInputMetadata = {
    version: 1, text: '正文', textAttachments: [], imageOriginalPaths: ['/home/user/私密图片.png'],
  };
  const oldFile = composeUserInput({
    version: 1, text: '', textAttachments: [{ id: 'file', name: '文件.txt', content: '旧附件内容' }],
  }).trimStart();
  it.each([
    { name: '未知版本', content: '未知格式信息', userInputJson: '{"version":2}' },
    { name: '损坏的 JSON', content: '损坏的信息', userInputJson: '{' },
    { name: '空元数据', content: '无法还原的信息', userInputJson: '' },
    { name: '图片数量不匹配', content: composeUserInput(imageInput), userInputJson: JSON.stringify(imageInput) },
    { name: '没有元数据的旧附件', content: oldFile, userInputJson: null },
  ])('重开对话时$name，保留原展示，不能读出或引用拼接后的全文', async ({ content, userInputJson }) => {
    entries = [entry('chat.read', '', 'agent.message.after'), entry('chat.quote', '', 'agent.message.after')];
    message = storedMessageToAgentMessage({
      id: 'stored', role: 'user', timestamp, createdAt: timestamp, conversationId: 'chat',
      content, userInputJson, imagePathsJson: '[]',
    });
    expect(message.userInputUnverified).toBe(true);
    useConversationStore.setState({ messages: { chat: [message] } });
    await render();
    expect(mount.textContent).toContain(content);
    for (const op of ['chat.read', 'chat.quote'] as const) {
      await request(op);
      expect(document.querySelector('[role="dialog"]')).toBeNull();
      expect(output(op)).toBe('');
      expect(mount.textContent).toContain('无法核对这条消息的正文');
    }
    expect(invoke.mock.calls.map(([cmd]) => cmd)).not.toContain('plugin_ui_check_host');
    expect(draft().text).toBe('原草稿');
  });

  it('确认期间消息被改写，不能把新文字交给插件', async () => {
    entries = [entry('chat.read', '', 'agent.message.after')];
    message = { id: 'visible', role: 'user', timestamp, content: '改写前' };
    useConversationStore.setState({ messages: { chat: [message] } });
    await render();
    await request('chat.read');
    useConversationStore.setState({ messages: { chat: [{ ...message, content: '改写后' }] } });
    await answer();
    expect(output('chat.read')).toBe('');
    expect(mount.textContent).toContain('消息内容已更新');
  });

  it('授权的纯文本排到同一对话，原草稿、附件、技能不随它发送', async () => {
    entries = [entry('chat.send', '独立消息')];
    useTaskStore.setState({ tasks: { work: task }, activeTaskId: task.id });
    const start = vi.spyOn(useTaskStore.getState(), 'startTask').mockResolvedValue('task');
    useAgentDraftStore.getState().addSkill(draftKey, { skillId: 'one', name: '技能', content: '私密技能' });
    await render();
    await request('chat.send');
    await answer();
    const queued = useAgentQueueStore.getState().items.chat;
    expect(queued).toHaveLength(1);
    expect(queued[0].draft).toMatchObject({ text: '独立消息', images: [], skills: [], textAttachments: [] });
    expect(start).not.toHaveBeenCalled();
    expect(draft().text).toBe('原草稿');
    expect(draft().skills[0].content).toBe('私密技能');
    useTaskStore.setState({ tasks: {}, activeTaskId: null });
    await drainQueue('chat');
    expect(start).toHaveBeenCalledWith('one', '独立消息', 'server', [], [],
      expect.objectContaining({ conversationId: 'chat', userInput: undefined }));
  });

  it.each(['model.ask', 'chat.send'] as const)('确认 %s 时换了模型，不能发给另一模型', async (op) => {
    entries = [entry(op, '问题')];
    const channel = createChannel('工作渠道', 'https://one.invalid');
    const models = [createModel(channel.id, '甲模型'), createModel(channel.id, '乙模型')];
    const { settings } = useSettingsStore.getState();
    const llmRegistry = { ...settings.llmRegistry, models, channels: [channel] };
    useSettingsStore.setState({ settings: { ...settings, llmRegistry } });
    await render();
    if (op === 'model.ask') invoke.mockResolvedValueOnce({ selection: '确认目标' });
    await request(op);
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain('甲模型');
    const { conversations } = useConversationStore.getState();
    useConversationStore.setState({ conversations: { chat: { ...conversations.chat, modelId: models[1].id } } });
    await answer();
    expect(mount.textContent).toContain('模型或模式已变化');
    expect(invoke.mock.calls.map(([cmd]) => cmd)).not.toContain('plugin_agent_host_operation');
    expect(useAgentQueueStore.getState().items.chat).toBeUndefined();
  });

  it('同一模型被改到其他服务商时也要重新确认，不显示渠道地址', async () => {
    entries = [entry('model.ask', '问题')];
    const channel = createChannel('工作渠道', 'https://one.invalid');
    const { settings } = useSettingsStore.getState();
    const models = [createModel(channel.id, '甲模型')];
    const llmRegistry = { ...settings.llmRegistry, models, channels: [channel] };
    useSettingsStore.setState({ settings: { ...settings, llmRegistry } });
    await render();
    invoke.mockResolvedValueOnce({ selection: '确认目标' });
    await request('model.ask');
    const prompt = document.querySelector('[role="dialog"]')?.textContent;
    expect(prompt).toContain('甲模型 · 工作渠道');
    expect(prompt).not.toContain('.invalid');
    useSettingsStore.setState({ settings: {
      ...settings, llmRegistry: { ...llmRegistry, channels: [{ ...channel, baseUrl: 'https://two.invalid' }] },
    } });
    await answer();
    expect(mount.textContent).toContain('模型或模式已变化');
    expect(invoke.mock.calls.map(([cmd]) => cmd)).not.toContain('plugin_agent_host_operation');
  });

  it.each([undefined, 'team'])('手机提问前核实模型插件，允许一次后只传本次输入和确认标识（供应商 %s）', async (providerId) => {
    entries = [entry('model.ask', '今天的清单')];
    const channel = createChannel('工作渠道', pluginChannelUrl('local.adapter', providerId));
    channel.apiProtocol = 'plugin';
    const { settings } = useSettingsStore.getState();
    const models = [createModel(channel.id, '快速模型')];
    const llmRegistry = { ...settings.llmRegistry, models, channels: [channel] };
    useSettingsStore.setState({ settings: { ...settings, llmRegistry } });
    await render(true);
    invoke.mockResolvedValueOnce({
      selection: '模型选择凭据', revision: '本机修订',
      pluginId: providerId ? 'marcel-model-v26-13-local.adapter-team' : 'local.adapter',
      name: providerId ? '本机转接 · 团队' : '本机转接',
    });
    await request('model.ask');
    const prompt = document.querySelector('[role="dialog"]')?.textContent;
    expect(prompt).toContain('快速模型 · 工作渠道');
    expect(prompt).toContain(providerId
      ? '模型插件 · 本机转接 · 团队（local.adapter · team）'
      : '模型插件 · 本机转接（local.adapter）');
    expect(prompt).not.toMatch(/模型选择凭据|本机修订|\.invalid|marcel-model-v26-/);
    invoke.mockResolvedValueOnce(undefined).mockResolvedValueOnce('清单内容');
    await answer();
    const payload = invoke.mock.calls.find(([cmd]) => cmd === 'plugin_agent_host_operation')?.[1];
    expect(payload).toMatchObject({ request: {
      input: '今天的清单', modelSelection: '模型选择凭据', modelId: models[0].id,
    } });
    expect(JSON.stringify(payload)).not.toMatch(/expectedModel|本机修订|\.invalid/);
    expect(output('model.ask')).toBe('清单内容');
  });

  it('手机消息入口确认使用哪一个记忆库，取消无写入，允许一次绑定同一份选择', async () => {
    entries = [entry('memory.add', '需记住的信息', 'agent.message.after')];
    message = { id: 'visible', role: 'assistant', timestamp, content: '其他消息内容' };
    useConversationStore.setState({ messages: { chat: [message] } });
    const memory = { selection: '本次选择凭据', name: '私人笔记', revision: 'r1', pluginId: 'local.notes' };
    await render(true);
    invoke.mockResolvedValueOnce(memory);
    await request('memory.add');
    const prompt = document.querySelector('[role="dialog"]')?.textContent;
    expect(prompt).toContain('记忆插件 · 私人笔记');
    expect(prompt).toContain('仅当前机器');
    expect(prompt).toContain('需记住的信息');
    expect(prompt).not.toMatch(/本次选择凭据|其他消息内容/);
    expect(invoke).toHaveBeenLastCalledWith('plugin_agent_host_target', {
      request: expect.objectContaining({ conversationId: 'chat', operation: 'memory.add', input: '' }),
    });
    await answer(false);
    expect(invoke.mock.calls.map(([cmd]) => cmd)).not.toContain('plugin_agent_host_operation');
    invoke.mockResolvedValueOnce(memory);
    await request('memory.add');
    invoke.mockResolvedValueOnce(undefined).mockResolvedValueOnce('已记录');
    await answer();
    expect(invoke).toHaveBeenCalledWith('plugin_agent_host_operation', {
      request: expect.objectContaining({ memory, conversationId: 'chat', operation: 'memory.add', input: '需记住的信息' }),
    });
    expect(output('memory.add')).toBe('已记录');
  });

  it('只给计划数量，确认期间新任务接手时不会误停', async () => {
    entries = [entry('task.status'), entry('task.cancel')];
    const stop = vi.spyOn(useTaskStore.getState(), 'stopTask').mockResolvedValue(undefined);
    useTaskStore.setState({
      tasks: { work: task }, activeTaskId: task.id,
      plans: { work: {
        taskId: task.id, currentIndex: 1, items: [
          { id: 'a', status: 'completed', title: '私密步骤' },
          { id: 'b', status: 'pending', title: '私密步骤' },
        ],
      } },
    });
    await render();
    await request('task.status');
    await answer();
    expect(JSON.parse(output('task.status'))).toEqual({ status: 'executing', stopping: false, completed: 1, total: 2 });
    await request('task.cancel');
    useTaskStore.setState({ tasks: { next: { ...task, id: 'next' } }, activeTaskId: 'next' });
    await answer();
    expect(stop).not.toHaveBeenCalled();
    expect(mount.textContent).toContain('原任务已结束');
    await request('task.cancel');
    await answer();
    expect(stop).toHaveBeenCalledWith('next');
  });
});
