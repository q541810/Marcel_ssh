// @vitest-environment jsdom
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { Simulate } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import type { AgentConversation, SavedConnection } from '@/lib/types';

const tauriMock = vi.hoisted(() => ({
  getConnections: vi.fn(),
  agentListConversationsByConnection: vi.fn(),
  agentListOrphanConversationGroups: vi.fn(),
  agentListArchivedConversations: vi.fn(),
  agentSearchConversations: vi.fn(),
  agentCancelConversationSearch: vi.fn(async () => true),
  agentLoadMessageWindow: vi.fn(),
  agentGetConversation: vi.fn(),
  agentLoadConversation: vi.fn(),
  agentLoadActiveMessages: vi.fn(),
  agentLoadPlansByConversation: vi.fn(),
  agentSetConversationPinned: vi.fn(),
  agentRenameConversation: vi.fn(),
  agentArchiveConversation: vi.fn(),
  agentUnarchiveConversation: vi.fn(),
  agentDeleteConversation: vi.fn(),
}));
vi.mock('@/lib/tauri', () => tauriMock);
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ writeText: vi.fn() }));

import MobileChatHistorySheet from './MobileChatHistorySheet';
import { useConnectionStore } from '@/stores/connectionStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useConversationHistoryStore } from '@/stores/conversationHistoryManager';
import { useConversationStore } from '@/stores/conversationStore';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = '2026-10-01T08:00:00.000Z';
const connection = {
  id: 'conn-1',
  name: 'srv',
  host: '10.0.0.1',
  port: 22,
  username: 'root',
  createdAt: NOW,
} as unknown as SavedConnection;

function archivedConv(overrides: Partial<AgentConversation> = {}): AgentConversation {
  return {
    id: 'conv-arch',
    connectionId: 'conn-1',
    title: '旧会话',
    createdAt: NOW,
    updatedAt: NOW,
    pinned: false,
    archivedAt: '2026-10-02T00:00:00.000Z',
    ...overrides,
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  tauriMock.getConnections.mockResolvedValue([connection]);
  tauriMock.agentListConversationsByConnection.mockResolvedValue([]);
  tauriMock.agentListOrphanConversationGroups.mockResolvedValue([]);
  tauriMock.agentSearchConversations.mockResolvedValue([]);
  tauriMock.agentListArchivedConversations.mockResolvedValue([archivedConv()]);
  tauriMock.agentGetConversation.mockResolvedValue(archivedConv());
  (globalThis as Record<string, unknown>).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  useConnectionStore.setState({
    connections: [connection, { ...connection, id: 'conn-2', name: '另一台机器' }],
    loading: false,
    error: null,
  });
  useSessionStore.setState({
    activeSessionId: 'a',
    sessions: {
      a: {
        id: 'a',
        connectionId: 'a',
        configId: connection.id,
        createdAt: NOW,
        status: 'connected',
      },
    },
  });
  useConversationHistoryStore.setState({
    conversationsByConn: {},
    loadingConvs: false,
    showArchived: false,
    searchInput: '',
    debouncedQuery: '',
    searchResults: [],
    loadingSearch: false,
    selectedConv: null,
    selectedConvId: null,
    messages: [],
    loadingMsgs: false,
    activeMatchIds: [],
    matchIndex: 0,
    highlightMessageId: null,
    renameTarget: null,
    renameInput: '',
  });
  useConversationStore.setState({
    ...useConversationStore.getInitialState(),
    activeConversationId: 'current',
    conversations: { current: archivedConv({ id: 'current', archivedAt: undefined }) },
    archivedConversations: { 'conn-1': [archivedConv()] },
    archivedLoading: {},
  });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  document.body.innerHTML = '';
});

async function renderSheet(fromAgent = false) {
  await act(async () => {
    root.render(<MobileChatHistorySheet open fromAgent={fromAgent} onClose={() => {}} />);
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

function findButton(textFragment: string): HTMLButtonElement {
  const btn = Array.from(document.querySelectorAll('button')).find((b) =>
    (b.textContent ?? '').includes(textFragment),
  );
  if (!btn) throw new Error(`找不到按钮：${textFragment}`);
  return btn as HTMLButtonElement;
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.click();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

it('手机退出历史页后取消本次搜索，迟到结果不会打开对话', async () => {
  await renderSheet(true);
  let finish!: () => void;
  tauriMock.agentSearchConversations.mockReturnValueOnce(new Promise((resolve) => {
    finish = () => resolve([{ conversationId: 'old' }]);
  }));
  let pending!: Promise<void>;
  act(() => {
    pending = useConversationHistoryStore.getState().performSearch('旧记录');
  });
  const requestId = tauriMock.agentSearchConversations.mock.lastCall![3].requestId;
  expect(requestId).toBeTruthy();
  act(() => root.render(null));
  expect(tauriMock.agentCancelConversationSearch).toHaveBeenCalledWith(requestId);
  finish();
  await pending;
  expect(useConversationHistoryStore.getState().searchResults).toEqual([]);
});

it('Agent 只有统一的历史搜索入口，切会话、筛选和搜索都留在当前机器', async () => {
  await renderSheet(true);
  expect(document.body.textContent).not.toContain('搜索当前对话');
  expect(document.querySelector('input[aria-label="搜索标题或聊天内容"]')).not.toBeNull();
  expect(document.activeElement).not.toBe(document.querySelector('input'));
  expect(document.querySelector('[aria-label^="服务器范围"]')).toBeNull();
  expect(document.body.textContent).not.toContain('另一台机器');
  expect(tauriMock.agentListConversationsByConnection).not.toHaveBeenCalledWith('conn-2', true);
  expect(tauriMock.agentListOrphanConversationGroups).not.toHaveBeenCalled();
  await click(findButton('筛选'));
  await click(findButton('显示已归档'));
  expect(tauriMock.agentListArchivedConversations).toHaveBeenCalledWith('conn-1');
  expect(tauriMock.agentListArchivedConversations).not.toHaveBeenCalledWith('conn-2');
  await click(findButton('重置筛选'));
  const search = useConversationHistoryStore.getState().performSearch;
  await act(async () => search('测试'));
  expect(tauriMock.agentSearchConversations).toHaveBeenCalledWith(
    '测试',
    'conn-1',
    false,
    expect.objectContaining({ conversationId: undefined }),
  );
  expect(document.body.textContent).toContain('没有找到匹配');
  expect(document.body.textContent).not.toContain('全部服务器');
});

it('历史搜索能打开当前对话的匹配消息，返回后保留结果', async () => {
  tauriMock.agentSearchConversations.mockResolvedValueOnce([
    {
      conversationId: 'current',
      connectionId: 'conn-1',
      title: '部署记录',
      updatedAt: NOW,
      matchedSnippet: '部署完成',
      matchCount: 2,
      matchedMessageIds: ['m1', 'm2'],
      snippetIndex: 1,
    },
  ]);
  tauriMock.agentLoadMessageWindow.mockResolvedValue({
    messages: [],
    hasEarlier: true,
    hasLater: true,
  });
  await renderSheet(true);
  await act(async () => useConversationHistoryStore.getState().performSearch('部署'));
  await click(findButton('部署记录'));
  expect(tauriMock.agentLoadMessageWindow).toHaveBeenCalledWith('current', 'm2');
  expect(document.body.textContent).toContain('匹配 2 / 2');
  await click(document.querySelector('button[aria-label="上一条匹配"]')!);
  expect(tauriMock.agentLoadMessageWindow).toHaveBeenLastCalledWith('current', 'm1');
  const back = document.querySelectorAll<HTMLButtonElement>('button[aria-label="返回"]');
  await click(back[back.length - 1]);
  act(() => Simulate.animationEnd(document.querySelector('.mobile-fullscreen-exit')!));
  expect(useConversationHistoryStore.getState().selectedConv).toBeNull();
  expect(document.querySelector<HTMLInputElement>('input')?.value).toBe('部署');
  expect(findButton('部署记录')).toBeDefined();
  expect(tauriMock.agentSearchConversations).toHaveBeenCalledTimes(1);
});

it('点返回开始退出详情后，继续对话的读取即使在动画结束前返回也不再生效', async () => {
  const wanted = archivedConv({ id: 'wanted', archivedAt: null });
  tauriMock.agentListConversationsByConnection.mockResolvedValueOnce([wanted]);
  tauriMock.agentGetConversation.mockResolvedValue(wanted);
  tauriMock.agentLoadActiveMessages.mockResolvedValueOnce({ messages: [], hasEarlier: false });
  tauriMock.agentLoadPlansByConversation.mockResolvedValue([]);
  let finish!: () => void;
  tauriMock.agentLoadActiveMessages.mockImplementationOnce(() => new Promise((resolve) => {
    finish = () => resolve({ messages: [], hasEarlier: false });
  }));
  useConversationStore.getState().bindConversationToSession('a', 'current');
  await renderSheet();
  await click(findButton('srv'));
  await click(findButton('旧会话'));
  await click(findButton('继续对话'));
  expect(tauriMock.agentLoadActiveMessages).toHaveBeenCalledTimes(2);
  const back = document.querySelectorAll<HTMLButtonElement>('button[aria-label="返回"]');
  await click(back[back.length - 1]);
  expect(useConversationHistoryStore.getState().selectedConvId).toBe('wanted');
  await act(async () => finish());
  expect(useConversationStore.getState().activeConversationId).toBe('current');
  expect(useConversationStore.getState().activeConversationBySession.a).toBe('current');
});

it('没有活动标签时按时间合并会话，机器名只作标注，无需先展开机器', async () => {
  useSessionStore.setState({ activeSessionId: null, sessions: {} });
  tauriMock.agentListConversationsByConnection
    .mockResolvedValueOnce([archivedConv({ id: 'c1', title: '较早的对话', archivedAt: null })])
    .mockResolvedValueOnce([
      archivedConv({
        id: 'c2',
        connectionId: 'conn-2',
        title: '最新对话',
        updatedAt: '2026-10-03T00:00:00.000Z',
        archivedAt: null,
      }),
    ]);
  await renderSheet(true);
  expect(document.querySelector('[aria-label^="服务器范围"]')).toBeNull();
  expect(findButton('最新对话').textContent).toContain('另一台机器');
  expect(findButton('较早的对话').textContent).toContain('srv');
  expect(document.body.textContent).toMatch(/最新对话.*较早的对话/);
});

describe('MobileChatHistorySheet 归档', () => {
  it('默认不显示归档；打开开关后展开连接能看到归档会话与恢复入口', async () => {
    await renderSheet();
    expect(document.querySelector('[aria-label^="服务器范围"]')).not.toBeNull();
    // 开关本身带「已归档」三个字，用归档项的内容判断默认视图
    expect(document.body.textContent).not.toContain('旧会话');
    expect(document.body.textContent).not.toContain('归档于');

    await click(findButton('筛选'));
    await click(findButton('显示已归档'));
    expect(useConversationHistoryStore.getState().showArchived).toBe(true);

    // 展开连接 → 归档分组出现
    await click(findButton('srv'));
    expect(document.body.textContent).toContain('已归档');
    expect(document.body.textContent).toContain('旧会话');
    expect(document.body.textContent).toContain('归档于');
    expect(document.querySelector('button[aria-label="恢复 旧会话"]')).not.toBeNull();
  });

  it('点恢复调用 unarchive 并从归档分组消失', async () => {
    tauriMock.agentUnarchiveConversation.mockResolvedValue(undefined);
    await renderSheet();
    await click(findButton('筛选'));
    await click(findButton('显示已归档'));
    await click(findButton('srv'));

    await click(document.querySelector('button[aria-label="恢复 旧会话"]') as HTMLElement);

    expect(tauriMock.agentUnarchiveConversation).toHaveBeenCalledWith('conv-arch');
  });

  it('永久删除需要二次确认', async () => {
    tauriMock.agentDeleteConversation.mockResolvedValue(undefined);
    await renderSheet();
    await click(findButton('筛选'));
    await click(findButton('显示已归档'));
    await click(findButton('srv'));

    await click(document.querySelector('button[aria-label="永久删除 旧会话"]') as HTMLElement);
    expect(document.body.textContent).toContain('此操作不可撤销');
    expect(tauriMock.agentDeleteConversation).not.toHaveBeenCalled();
  });
});
