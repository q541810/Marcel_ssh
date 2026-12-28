// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { AgentConversation, Session } from '@/lib/types';
import { useHistoryContinue, type HistoryContinue } from './useHistoryContinue';
import { useSessionStore } from '@/stores/sessionStore';
import { useConnectionStore } from '@/stores/connectionStore';
import { useConversationStore } from '@/stores/conversationStore';
import { useConversationHistoryStore } from '@/stores/conversationHistoryManager';
import { sessionConversationBindingManager as bindings } from '@/stores/sessionConversationBindingManager';
import { handleSyncDataApplied } from '@/stores/syncRefresh';
import { useInteractionStore } from '@/stores/interactionStore';
import GlobalInteractionOverlay from './GlobalInteractionOverlay';

const api = vi.hoisted(() => ({
  hasPassword: vi.fn(),
  agentListRiskRules: vi.fn(async () => ({ rules: [] })),
  agentLoadActiveMessages: vi.fn(),
  agentLoadPlansByConversation: vi.fn(),
  agentListConversationsByConnection: vi.fn(),
  agentUnarchiveConversation: vi.fn(),
  agentGetConversation: vi.fn(),
}));
vi.mock('@/lib/tauri', () => api);
vi.mock('@/stores/capsuleFlyAnimation', () => ({
  flyToInteractionCapsule: vi.fn(),
  registerCapsuleTarget: vi.fn(),
}));

const chat: AgentConversation = {
  id: 'wanted',
  title: '查证书',
  connectionId: 'host',
  createdAt: '',
  updatedAt: '',
};
const session = (id: string): Session => ({
  id,
  configId: 'host',
  createdAt: '',
  connectionId: id,
  status: 'connected',
});
const opened = vi.fn();
const connect = vi.fn();
let action: HistoryContinue;
let root: Root;
let container: HTMLDivElement;
function Test({ open = true, approval = false }: { open?: boolean; approval?: boolean }) {
  action = useHistoryContinue(opened, open);
  return <>{action.prompts}{approval && <GlobalInteractionOverlay />}</>;
}
beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.clearAllMocks();
  opened.mockReset();
  useInteractionStore.setState({ currentInteraction: null });
  useConversationHistoryStore.getState().reset();
  useSessionStore.setState({
    sessions: {},
    activeSessionId: null,
    connectWithSavedPassword: connect,
  });
  useConnectionStore.setState({
    connections: [
      {
        id: 'host',
        name: '主机',
        host: 'localhost',
        port: 22,
        username: 'test',
        authMethod: 'Password',
      },
    ],
  });
  useConversationStore.setState({
    ...useConversationStore.getInitialState(),
    conversations: { wanted: chat },
    activeConversationId: null,
    activeConversationBySession: {},
  });
  api.hasPassword.mockResolvedValue(true);
  api.agentLoadActiveMessages.mockResolvedValue({ messages: [], hasEarlier: false });
  api.agentLoadPlansByConversation.mockResolvedValue([]);
  api.agentListConversationsByConnection.mockResolvedValue([chat]);
  api.agentGetConversation.mockResolvedValue(chat);
  container = document.createElement('div');
  root = createRoot(container);
  await act(async () => root.render(<Test />));
});
afterEach(async () => {
  await act(async () => root.unmount());
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
it('同一台服务器已有多个标签时，回到对话所在标签，不覆盖当前标签', async () => {
  useSessionStore.setState({
    sessions: { a: session('a'), b: session('b') },
    activeSessionId: 'a',
  });
  useConversationStore.setState({ activeConversationBySession: { a: 'other', b: 'wanted' } });
  await act(async () => action.resume(chat));
  expect(opened).toHaveBeenCalledWith('b');
  expect(useConversationStore.getState().activeConversationBySession).toEqual({
    a: 'other',
    b: 'wanted',
  });
  expect(connect).not.toHaveBeenCalled();
});
it('打开历史期间目标对话被另一标签接走，按实际标签完成跳转，不误报失败', async () => {
  useSessionStore.setState({ sessions: { a: session('a') }, activeSessionId: 'a' });
  useConversationStore.setState({ activeConversationBySession: { a: 'other' } });
  let finish!: () => void;
  api.agentLoadActiveMessages.mockImplementationOnce(() => new Promise((resolve) => {
    finish = () => resolve({ messages: [], hasEarlier: false });
  }));
  let pending!: Promise<void>;
  await act(async () => { pending = action.resume(chat); });
  await act(async () => {
    useSessionStore.setState({ sessions: { a: session('a'), b: session('b') } });
    await bindings.onSessionConnected('host', 'b');
    finish();
    await pending;
  });
  expect(action.error).toBeNull();
  expect(action.busy).toBe(false);
  expect(opened).toHaveBeenCalledWith('b');
  expect(useConversationStore.getState().activeConversationBySession).toEqual({ a: 'other', b: 'wanted' });
});
it.each(['关闭', '改选', '关闭后由其他标签接走'])('历史继续加载期间%s，保留原页面和绑定', async (actionTaken) => {
  const original = { ...chat, id: 'original' };
  const other = { ...chat, id: 'other', connectionId: 'other-host' };
  useSessionStore.setState({
    sessions: { a: session('a'), b: { ...session('b'), configId: 'other-host' } },
    activeSessionId: 'b',
  });
  useConversationStore.setState({
    conversations: { wanted: chat, original, other },
    activeConversationBySession: { a: 'original', b: 'other' },
    activeConversationByConnection: { host: 'original', 'other-host': 'other' },
    activeConversationId: 'other',
  });
  await act(async () => {
    useConversationHistoryStore.setState({ selectedConvId: chat.id, selectedConv: chat });
  });
  let finish!: () => void;
  api.agentLoadActiveMessages.mockImplementationOnce(() => new Promise((resolve) => {
    finish = () => resolve({ messages: [], hasEarlier: false });
  }));
  let pending!: Promise<void>;
  await act(async () => { pending = action.resume(chat); });
  expect(action.busy).toBe(true);
  if (actionTaken === '改选') {
    await act(async () => {
      useConversationHistoryStore.setState({ selectedConvId: original.id, selectedConv: original });
    });
  } else {
    await act(async () => root.render(<Test open={false} />));
  }
  if (actionTaken === '关闭后由其他标签接走') {
    useSessionStore.setState((s) => ({ sessions: { ...s.sessions, c: session('c') } }));
    useConversationStore.getState().bindConversationToSession('c', 'wanted');
  }
  const before = useConversationStore.getState();
  await act(async () => {
    finish();
    await pending;
  });
  expect(opened).not.toHaveBeenCalled();
  expect(useSessionStore.getState().activeSessionId).toBe('b');
  expect(useConversationStore.getState().activeConversationId).toBe('other');
  expect(useConversationStore.getState().activeConversationBySession).toEqual(before.activeConversationBySession);
  expect(useConversationStore.getState().activeConversationByConnection).toEqual(before.activeConversationByConnection);
  expect(useConversationStore.getState().messages.wanted).toBeUndefined();
  expect(action.busy).toBe(false);
});
it.each([
  ['同步移除后补选', '取消'],
  ['同步移除后补选', '完成'],
  ['同步移除后补选', '另行手选'],
  ['切回标签冷加载', '取消'],
  ['切回标签冷加载', '完成'],
  ['切回标签冷加载', '另行手选'],
] as const)('%s中继续另一段历史并%s，保留最终选择', async (flow, result) => {
  const removed = { ...chat, id: 'removed' };
  const other = { ...chat, id: 'other', connectionId: 'other-host' };
  const free = { ...chat, id: 'free', updatedAt: '2026-02-02' };
  const wanted = { ...chat, updatedAt: '2026-01-01' };
  const manual = { ...chat, id: 'manual', updatedAt: '2025-12-01' };
  const replacing = flow === '同步移除后补选';
  useSessionStore.setState({
    sessions: { a: session('a'), b: { ...session('b'), configId: 'other-host' } },
    activeSessionId: replacing ? 'a' : 'b',
  });
  useConversationStore.setState({
    conversations: { removed, other, free, wanted, manual },
    activeConversationBySession: { a: replacing ? 'removed' : 'free', b: 'other' },
    activeConversationId: replacing ? 'removed' : 'other',
  });
  api.agentListConversationsByConnection.mockImplementation(async (host: string) =>
    host === 'host' ? [free, wanted, manual] : [other]);
  const reads = new Map<string, () => void>();
  api.agentLoadActiveMessages.mockImplementation((id: string) => new Promise((resolve) => {
    reads.set(id, () => resolve({ messages: [], hasEarlier: false }));
  }));
  useSessionStore.getState().setActiveSession('a');
  const restoring = replacing
    ? handleSyncDataApplied('conversations', ['removed'])
    : useConversationStore.getState().syncActiveToConnection('host', 'a');
  await vi.waitFor(() => expect(reads.has('free')).toBe(true));
  await act(async () => {
    useConversationHistoryStore.setState({ selectedConvId: wanted.id, selectedConv: wanted });
  });
  let pending!: Promise<void>;
  await act(async () => { pending = action.resume(wanted); });
  expect(reads.has('wanted')).toBe(true);
  if (result === '取消') await act(async () => root.render(<Test open={false} />));
  if (result === '另行手选') {
    api.agentLoadActiveMessages.mockResolvedValueOnce({ messages: [], hasEarlier: false });
    await bindings.selectOrJumpToConversation('manual', 'a');
  }
  await act(async () => {
    reads.get('wanted')!();
    await pending;
    reads.get('free')!();
    await restoring;
  });
  const expected = { 取消: 'free', 完成: 'wanted', 另行手选: 'manual' }[result];
  const state = useConversationStore.getState();
  expect(opened).toHaveBeenCalledTimes(result === '完成' ? 1 : 0);
  expect(action.error).toBeNull();
  expect(state.activeConversationId).toBe(expected);
  expect(state.activeConversationBySession).toEqual({ a: expected, b: 'other' });
  expect(state.messages[expected]).toEqual([]);
});
it.each([
  ['wanted', '成功'],
  ['original', '成功'],
  ['wanted', '失败'],
] as const)('历史标签绑定 %s，旧读取%s也不能打断后来的审批跳转或报错', async (bound, outcome) => {
  const original = { ...chat, id: 'original' };
  const other = { ...chat, id: 'other', connectionId: 'other-host' };
  useSessionStore.setState({
    sessions: { a: session('a'), b: { ...session('b'), configId: 'other-host' } },
    activeSessionId: 'a',
  });
  useConversationStore.setState({
    conversations: { wanted: chat, original, other },
    activeConversationBySession: { a: bound, b: 'other' },
    activeConversationId: bound,
  });
  opened.mockImplementation((id: string) => useSessionStore.getState().setActiveSession(id));
  let finish!: () => void;
  api.agentLoadActiveMessages.mockImplementationOnce(() => new Promise((resolve, reject) => {
    finish = () => outcome === '成功'
      ? resolve({ messages: [], hasEarlier: false })
      : reject({ kind: 'Agent', message: '历史读取失败' });
  }));
  let pending!: Promise<void>;
  await act(async () => { pending = action.resume(chat); });
  expect(action.busy).toBe(true);
  useInteractionStore.getState().setCurrentInteraction({
    type: 'interactionActive', interactionId: 'approval', kind: 'approval', taskId: 'task-b',
    sessionId: 'b', conversationId: 'other', conversationTitle: '另一台服务器', queueLength: 1,
    approval: {
      toolCallId: 'call-b', toolName: 'bash', arguments: { command: 'pwd' },
      disposition: 'ForceApproval',
    },
  });
  await act(async () => root.render(<Test approval />));
  await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="收起"]')!.click());
  const jump = Array.from(container.querySelectorAll('button')).find((b) => b.textContent?.trim() === '跳转');
  await act(async () => jump!.click());
  await vi.waitFor(() => expect(useConversationStore.getState().activeConversationId).toBe('other'));
  expect(useSessionStore.getState().activeSessionId).toBe('b');
  await act(async () => {
    finish();
    await pending;
  });
  expect(useSessionStore.getState().activeSessionId).toBe('b');
  expect(useConversationStore.getState().activeConversationId).toBe('other');
  expect(useConversationStore.getState().activeConversationBySession).toEqual({ a: bound, b: 'other' });
  expect(opened).not.toHaveBeenCalled();
  expect(action.error).toBeNull();
  expect(action.busy).toBe(false);
});
it('当前历史读取真实失败时仍提示失败并允许重试', async () => {
  useSessionStore.setState({ sessions: { a: session('a') }, activeSessionId: 'a' });
  api.agentLoadActiveMessages.mockRejectedValueOnce({ kind: 'Agent', message: '历史读取失败' });
  await act(async () => action.resume(chat));
  expect(opened).not.toHaveBeenCalled();
  expect(action.error).toBe('历史读取失败');
  expect(action.busy).toBe(false);
  await act(async () => action.resume(chat));
  expect(opened).toHaveBeenCalledWith('a');
  expect(action.error).toBeNull();
});
it('离线归档记录先连接，连接成功后才恢复并指定原对话', async () => {
  connect.mockImplementationOnce(async () => {
    expect(api.agentUnarchiveConversation).not.toHaveBeenCalled();
    useSessionStore.setState({ sessions: { s: session('s') }, activeSessionId: 's' });
    return 's';
  });
  vi.spyOn(bindings, 'onSessionConnected').mockImplementationOnce(async () => {
    expect(useConversationStore.getState().activeConversationBySession.s).toBe('wanted');
    return 'wanted';
  });
  await act(async () => action.resume({ ...chat, archivedAt: '2026-02-01' }));
  expect(api.agentUnarchiveConversation).toHaveBeenCalledWith('wanted');
  expect(opened).toHaveBeenCalledWith('s');
  expect(action.busy).toBe(false);
});
it('连接失败保留归档和预览，可重试', async () => {
  connect.mockRejectedValueOnce({ kind: 'Connection', message: '连接超时' });
  await act(async () => action.resume({ ...chat, archivedAt: '2026-02-01' }));
  expect(api.agentUnarchiveConversation).not.toHaveBeenCalled();
  expect(opened).not.toHaveBeenCalled();
  expect(action.busy).toBe(false);
  expect(action.error).toContain('连接超时');
});
it('已退出历史时，迟到的连接不能再打开或恢复对话', async () => {
  let complete!: (id: string) => void;
  connect.mockReturnValueOnce(
    new Promise<string>((resolve) => {
      complete = resolve;
    }),
  );
  vi.spyOn(bindings, 'onSessionConnected').mockResolvedValue('other');
  let pending!: Promise<void>;
  await act(async () => {
    pending = action.resume({ ...chat, archivedAt: '2026-02-01' });
  });
  expect(connect).toHaveBeenCalled();
  await act(async () => root.render(<Test open={false} />));
  await act(async () => {
    complete('s');
    await pending;
  });
  expect(opened).not.toHaveBeenCalled();
  expect(api.agentUnarchiveConversation).not.toHaveBeenCalled();
});
