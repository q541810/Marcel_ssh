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

const api = vi.hoisted(() => ({
  hasPassword: vi.fn(),
  agentLoadActiveMessages: vi.fn(),
  agentLoadPlansByConversation: vi.fn(),
  agentListConversationsByConnection: vi.fn(),
  agentUnarchiveConversation: vi.fn(),
  agentGetConversation: vi.fn(),
}));
vi.mock('@/lib/tauri', () => api);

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
function Test({ open = true }: { open?: boolean }) {
  action = useHistoryContinue(opened, open);
  return action.prompts;
}
beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.clearAllMocks();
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
    conversations: { wanted: chat },
    activeConversationId: null,
    activeConversationBySession: {},
  });
  api.hasPassword.mockResolvedValue(true);
  api.agentLoadActiveMessages.mockResolvedValue({ messages: [], hasEarlier: false });
  api.agentLoadPlansByConversation.mockResolvedValue([]);
  api.agentListConversationsByConnection.mockResolvedValue([chat]);
  api.agentGetConversation.mockResolvedValue(chat);
  root = createRoot(document.createElement('div'));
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
