// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { listPluginUi } from '@/lib/localPlugins';
import * as localPlugins from '@/lib/localPlugins';
import * as profiles from '@/lib/pluginProfiles';
import { PluginUiProvider } from '@/components/plugins/PluginUiProvider';
import { LOCAL_SESSION_SENTINEL } from '@/lib/toolCatalog';
import { agentLoadActiveMessages, agentSetSessionModel, saveSettings } from '@/lib/tauri';
import { useConversationStore } from '@/stores/conversationStore';
import { draftKeyFor, resetAgentDrafts, useAgentDraftStore } from '@/stores/agentDraftStore';
import { useTaskStore } from '@/stores/taskStore';
import { useJobStore } from '@/stores/jobStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useLinuxStore } from '@/stores/linuxStore';
import MobileAgentHost from './MobileAgentHost';
import type { AgentTask } from '@/lib/types';

const TS = '2026-09-28T10:00:00.000Z';

// 只隔离原生边界与周边面板；数据全走真实 store（本用例断言的是子对话横条
// 怎么认「本机」子任务，必须让真实的 task/conversation store 参与）。
vi.mock('@/lib/tauri', () => ({
  // 挂载时 `syncActiveToConnection` 会拉一次会话列表：后端列表接口本来就过滤
  // 子 agent 对话，这里给空列表即可（active 保持在本用例设定的子对话上）。
  agentListConversationsByConnection: vi.fn().mockResolvedValue([]),
  agentSetSessionModel: vi.fn().mockResolvedValue(undefined),
  agentGetSessionEffort: vi.fn().mockResolvedValue(null),
  saveSettings: vi.fn().mockResolvedValue(undefined),
  agentLoadActiveMessages: vi.fn().mockResolvedValue({ messages: [], hasEarlier: false }),
  agentLoadPlansByConversation: vi.fn().mockResolvedValue([]),
  agentGetConversation: vi.fn().mockResolvedValue(null),
  agentDeleteMessageImage: vi.fn().mockResolvedValue(undefined),
  agentTruncateConversation: vi.fn().mockResolvedValue({
    deletedMessages: 0,
    planAdjusted: false,
    plan: null,
    planTaskId: null,
  }),
}));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({
  writeText: vi.fn().mockResolvedValue(undefined),
}));
vi.mock('@/lib/localPlugins', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/lib/localPlugins')>(),
  listPluginUi: vi.fn(),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn().mockResolvedValue(vi.fn()) }));
vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn().mockResolvedValue(null),
}));
// 默认使用一条已连接、已绑定保存连接的 SSH 会话。
vi.mock('@/stores/sessionStore', async () => {
  const { create } = await import('zustand');
  return {
    useSessionStore: create(() => ({
      activeSessionId: 'session',
      sessions: {
        session: {
          id: 'session',
          configId: 'connection',
          connectionId: 'connection',
          status: 'connected',
          createdAt: '2026-09-28T10:00:00.000Z',
        },
      },
    })),
  };
});
vi.mock('@/stores/connectionStore', async () => {
  const { create } = await import('zustand');
  return {
    useConnectionStore: create(() => ({ connections: [], fetchConnections: vi.fn() })),
  };
});
// 周边面板/浮层与本用例无关：抹平成空组件，避免拖进整套依赖。
vi.mock('@/components/agent/AgentMessageList', () => ({ default: () => null }));
vi.mock('@/components/agent/PlanList', () => ({ default: () => null }));
vi.mock('@/components/agent/AgentCommandMenu', async () => {
  const { forwardRef } = await import('react');
  return { default: forwardRef(() => null) };
});
vi.mock('@/components/agent/ModelPicker', () => ({ ModelPicker: () => null }));
vi.mock('./MobileActiveAgentsSheet', () => ({ default: () => null }));
vi.mock('./MobileApprovalSheet', () => ({ default: () => null }));
vi.mock('./MobileChatHistorySheet', () => ({ default: () => null }));
vi.mock('./MobileMultiHostPicker', () => ({ default: () => null }));

let host: HTMLDivElement;
let root: Root;

/** 把当前对话切到一条子对话，并挂上派发它的子任务（sessionId 由调用方给）。 */
function setActiveSubConversation(sessionId: string, mode: 'plan' | 'agent' = 'plan') {
  useConversationStore.setState({
    activeConversationId: 'sub',
    conversations: {
      main: {
        id: 'main',
        title: '主对话',
        connectionId: 'connection',
        createdAt: TS,
        updatedAt: TS,
      },
      sub: {
        id: 'sub',
        title: '调研子对话',
        connectionId: 'connection',
        createdAt: TS,
        updatedAt: TS,
        parentConversationId: 'main',
      },
    },
    messages: { main: [], sub: [] },
  });
  const parent: AgentTask = {
    id: 'parent',
    conversationId: 'main',
    sessionId: 'session',
    prompt: '看看这个仓库',
    mode: 'agent',
    status: 'executing',
    createdAt: TS,
  };
  const sub: AgentTask = {
    id: 'sub-task',
    conversationId: 'sub',
    sessionId,
    prompt: '读一下构建脚本',
    mode,
    status: 'executing',
    createdAt: TS,
    parentTaskId: 'parent',
  };
  useTaskStore.setState({
    activeTaskId: null,
    tasks: { [parent.id]: parent, [sub.id]: sub },
  });
}

async function render() {
  await act(async () => {
    root.render(<MobileAgentHost />);
  });
}

/** 子对话横条所在的块（「返回主对话」按钮的父级）。 */
function subConversationBarText(): string {
  const button = Array.from(host.querySelectorAll('button')).find(
    (b) => b.textContent?.includes('返回主对话'),
  );
  if (!button) throw new Error('子对话横条没渲染出来');
  return button.parentElement?.textContent ?? '';
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  vi.stubGlobal('IntersectionObserver', class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperty(HTMLElement.prototype, 'scrollTo', {
    configurable: true,
    value: vi.fn(),
  });
  Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
    configurable: true,
    value: vi.fn(),
  });
  useTaskStore.setState(useTaskStore.getInitialState(), true);
  useConversationStore.setState(useConversationStore.getInitialState(), true);
  useJobStore.setState(useJobStore.getInitialState(), true);
  const initial = useSettingsStore.getInitialState();
  useSettingsStore.setState({ ...initial, settings: { ...initial.settings, showMascot: false } }, true);
  useSessionStore.setState(useSessionStore.getInitialState(), true);
  useLinuxStore.setState(useLinuxStore.getInitialState(), true);
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  resetAgentDrafts();
  host.remove();
  vi.unstubAllGlobals();
});

it('手机输入区的插件保留软键盘换行和发送键，进入只读子对话时随输入框一起收起', async () => {
  vi.mocked(listPluginUi).mockResolvedValue([
    {
      pluginId: 'example.mobile', pluginName: '手机工具', revision: 'mobile',
      contribution: {
        id: 'mobile', label: '工具', slot: 'agent.input.right',
        platforms: ['android'], inline: { kind: 'badge', text: '手机专用入口' },
      },
    },
    {
      pluginId: 'example.mobile', pluginName: '手机工具', revision: 'mobile',
      contribution: {
        id: 'desktop', label: '工具', slot: 'agent.input.left',
        platforms: ['windows'], inline: { kind: 'badge', text: '桌面专用入口' },
      },
    },
  ]);
  await act(async () => root.render(<PluginUiProvider mobile><MobileAgentHost /></PluginUiProvider>));
  expect(host.querySelector('[aria-label="输入区插件"]')?.textContent).toContain('手机专用入口');
  expect(host.textContent).not.toContain('桌面专用入口');
  expect(host.querySelector('[aria-label="发送"]')).not.toBeNull();
  const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
  const enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
  act(() => { input.dispatchEvent(enter); });
  expect(enter.defaultPrevented).toBe(false);
  await act(async () => setActiveSubConversation(LOCAL_SESSION_SENTINEL));
  expect(host.querySelector('[aria-label="输入区插件"]')).toBeNull();
  expect(subConversationBarText()).toContain('返回主对话');
});

function setupModelPicker() {
  const { settings } = useSettingsStore.getState();
  useSettingsStore.setState({
    loaded: true,
    settings: { ...settings, llmRegistry: {
      ...settings.llmRegistry,
      channels: [{ id: 'channel', name: '渠道', baseUrl: '', enabled: true }],
      models: ['A', 'B'].map((id) => ({ id, modelName: id, channelId: 'channel', vision: false })),
      lastUsedModelId: 'A',
    } },
  });
}

it('安卓布局能重排输入和消息流，保留软键盘换行、模型切换和草稿，只读子对话不接收主对话入口', async () => {
  setupModelPicker();
  useConversationStore.setState({
    activeConversationId: 'main', activeConversationBySession: { session: 'main' },
    conversations: { main: { id: 'main', title: '当前对话', connectionId: 'connection', createdAt: TS, updatedAt: TS } },
    messages: { main: [] },
  });
  const base = { pluginId: 'example.layout', pluginName: '安卓布局', revision: 'layout' };
  vi.mocked(listPluginUi).mockResolvedValue([
    { ...base, contribution: {
      id: 'composer', slot: 'agent.composer', mode: 'replace', label: '输入', platforms: ['android'],
      inline: { kind: 'stack', children: [
        { kind: 'native', id: 'tools' },
        { kind: 'text', text: '手机输入' },
        { kind: 'native', id: 'editor' },
      ] },
    } },
    { ...base, contribution: {
      id: 'timeline', slot: 'agent.timeline', mode: 'wrap', label: '消息', platforms: ['android'],
      inline: { kind: 'stack', children: [{ kind: 'text', text: '手机消息流' }, { kind: 'content' }] },
    } },
  ]);
  const draw = async (visible = true) => {
    await act(async () => root.render(<PluginUiProvider mobile><MobileAgentHost visible={visible} /></PluginUiProvider>));
  };
  await draw();
  expect(host.textContent).toContain('手机输入');
  expect(host.textContent).toContain('手机消息流');
  const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
  const model = host.querySelector<HTMLButtonElement>('button[aria-label^="模型设置"]')!;
  expect(model.compareDocumentPosition(input) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  act(() => useAgentDraftStore.getState().setText(draftKeyFor('main', 'session'), '正在输入'));
  const enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, isComposing: true });
  act(() => { input.dispatchEvent(enter); });
  expect(enter.defaultPrevented).toBe(false);
  await act(async () => model.click());
  const second = [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((b) => b.textContent === 'B');
  await act(async () => second!.click());
  expect(agentSetSessionModel).toHaveBeenCalledWith('main', 'B');
  // 选中模型变化会按模型 ID 重建选择器。
  expect(host.querySelector('[aria-label^="模型设置"]')?.textContent).toBe('B');
  expect(host.querySelectorAll('[aria-label="发送"]')).toHaveLength(1);
  const timeline = host.querySelector('[data-plugin-layout="agent.timeline"]')!;
  const section = timeline.querySelector('[data-plugin-ui-inline]:not(button)');
  await draw(false);
  expect(host.textContent).not.toContain('手机输入');
  expect(timeline.closest('[hidden]')).not.toBeNull();
  await draw();
  expect(timeline.closest('[hidden]')).toBeNull();
  expect(timeline.querySelector('[data-plugin-ui-inline]:not(button)')).toBe(section);
  expect(host.querySelector('textarea:not([aria-hidden])')).toBe(input);
  expect(input.value).toBe('正在输入');
  await act(async () => setActiveSubConversation(LOCAL_SESSION_SENTINEL));
  expect(host.textContent).not.toMatch(/手机输入|手机消息流/);
  expect(subConversationBarText()).toContain('返回主对话');
});

it('手机模式菜单只切换当前对话的组合和模型，返回先收编辑层，再收组合列表', async () => {
  setupModelPicker();
  const state = {
    profiles: [{ ...profiles.newProfile(), id: 'ops', name: '巡检', modelId: 'B', revision: 'rev', problem: null, inUse: 0 }],
    activeId: null, selection: '',
  };
  const list = vi.spyOn(profiles, 'listProfiles').mockResolvedValue(state);
  const save = vi.spyOn(profiles, 'changeProfile').mockResolvedValue({ ...state, activeId: 'ops', selection: 's' });
  const catalog = vi.spyOn(localPlugins, 'listSettingsPlugins').mockResolvedValue([]);
  try {
    useConversationStore.setState({
      activeConversationId: 'main',
      activeConversationBySession: { session: 'main' },
      conversations: {
        main: { id: 'main', title: '当前对话', connectionId: 'connection', createdAt: TS, updatedAt: TS },
      },
      messages: { main: [] },
    });
    await render();
    expect(list).not.toHaveBeenCalled();
    const mode = [...host.querySelectorAll('button')].find((button) =>
      /^(Agent|Plan|Auto)$/.test(button.textContent ?? ''));
    await act(async () => mode!.click());
    expect(list).toHaveBeenCalledWith('main');
    expect(catalog).not.toHaveBeenCalled();
    await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="插件组合"]')!.click());
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="选用组合 巡检"]')!.click());
    expect(save).toHaveBeenCalledWith('main', { op: 'select', id: 'ops', revision: 'rev', selection: '' });
    expect(agentSetSessionModel).toHaveBeenCalledWith('main', 'B');
    expect(host.querySelector('[aria-label^="模型设置"]')?.textContent).toBe('B');
    expect(useSettingsStore.getState().settings.llmRegistry.lastUsedModelId).toBe('A');
    const create = [...document.querySelectorAll('button')].find((b) => b.textContent === '新建组合');
    await act(async () => create!.click());
    const drawers = () => document.querySelectorAll('[role="dialog"]:not(.mobile-sheet-exit)').length;
    expect(drawers()).toBe(2);
    await act(async () => { window.__marcelHandleBack?.(); });
    expect(drawers()).toBe(1);
    await act(async () => { window.__marcelHandleBack?.(); });
    expect(drawers()).toBe(0);
  } finally {
    list.mockRestore();
    save.mockRestore();
    catalog.mockRestore();
  }
});

it.each([true, false])('切换加载期间不能改到上个标签的模型，选择后显示实际模型和保存结果（保存成功 %s）', async (saved) => {
  setupModelPicker();
  const { sessions } = useSessionStore.getState();
  useSessionStore.setState({ sessions: { ...sessions, first: { ...sessions.session, id: 'first' } } });
  const base = { title: '对话', connectionId: 'connection', createdAt: TS, updatedAt: TS };
  useConversationStore.setState({
    activeConversationId: 'a',
    activeConversationBySession: { first: 'a', session: 'b' },
    conversations: { a: { ...base, id: 'a' }, b: { ...base, id: 'b' } },
    messages: { a: [], b: [] },
  });
  let finish!: () => void;
  vi.mocked(agentLoadActiveMessages).mockImplementationOnce(() => new Promise((resolve) => {
    finish = () => resolve({ messages: [], hasEarlier: false, checkpointId: null });
  }));
  const picker = () => host.querySelector<HTMLButtonElement>('button[aria-label^="模型设置"]');
  await render();
  expect(useConversationStore.getState().activeConversationId).toBe('a');
  expect(picker()?.disabled).toBe(true);
  await act(async () => finish());
  expect(useConversationStore.getState().activeConversationId).toBe('b');
  expect(picker()?.disabled).toBe(false);
  await act(async () => picker()!.click());
  const second = Array.from(document.querySelectorAll<HTMLButtonElement>('[role="option"]'))
    .find((option) => option.textContent === 'B');
  if (!saved) vi.mocked(saveSettings).mockRejectedValueOnce({ kind: 'Io', message: '只读' });
  await act(async () => second!.click());
  expect(agentSetSessionModel).toHaveBeenCalledWith('b', 'B');
  expect(picker()?.textContent).toBe('B');
  expect(host.textContent?.includes('重启后可能恢复旧模型')).toBe(!saved);
  await act(async () => { useSessionStore.setState({ activeSessionId: 'first' }); });
  expect(useConversationStore.getState().activeConversationId).toBe('a');
  expect(picker()?.textContent).toBe('A');
});

describe('移动端 Agent 空状态', () => {
  it('环境被删除后保留历史入口，不再引导重连', async () => {
    useSessionStore.setState({
      sessions: {
        session: {
          ...useSessionStore.getState().sessions.session,
          linuxId: 'old',
          status: 'disconnected',
        },
      },
    });
    useLinuxStore.setState({
      runtime: {
        state: 'ready',
        environments: [{ id: 'old', name: 'Debian', phase: 'stopped' }],
      },
    });
    await render();
    expect(host.textContent).toContain('重新连接后即可继续');
    act(() => {
      useLinuxStore.setState({
        runtime: {
          state: 'ready',
          environments: [{ id: 'new', name: 'Debian', phase: 'running' }],
        },
      });
    });
    expect(host.textContent).toContain('原 Linux 环境已移除');
    expect(host.textContent).toContain('点「历史」查看对话');
    expect(host.textContent).not.toMatch(/重连|重新连接/);
  });
});

describe('移动端子对话横条 · 本机标记', () => {
  it('本机子任务（哨兵 sessionId）的子对话横条标出「本机」', async () => {
    setActiveSubConversation(LOCAL_SESSION_SENTINEL);

    await render();

    const bar = subConversationBarText();
    expect(bar).toContain('本机');
    expect(bar).toContain('子agent调研');
    expect(bar).toContain('调研子对话');
  });

  it('远端子任务（旧数据无 side）不出现「本机」，横条文案与从前一致', async () => {
    setActiveSubConversation('11111111-2222-4333-8444-555555555555');

    await render();

    const bar = subConversationBarText();
    expect(bar).not.toContain('本机');
    expect(bar).toContain('子agent调研');
    expect(bar).toContain('由主 Agent 派发的只读调研，不支持输入');
  });

  it('读写模式的远端子任务照旧显示「子agent执行」', async () => {
    setActiveSubConversation('11111111-2222-4333-8444-555555555555', 'agent');

    await render();

    const bar = subConversationBarText();
    expect(bar).toContain('子agent执行');
    expect(bar).not.toContain('本机');
  });
});
