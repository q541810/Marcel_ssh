// @vitest-environment jsdom
import { act, type ComponentProps } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useConnectionStore } from '@/stores/connectionStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useConversationHistoryStore as history } from '@/stores/conversationHistoryManager';
import * as tauri from '@/lib/tauri';
import ChatHistoryModal, { ConversationFind } from './ChatHistoryModal';

const frames = vi.hoisted(() => vi.fn());
vi.mock(import('@/components/agent/panel/AgentHistoryDrawer'), async (importOriginal) => {
  const { AgentHistoryDrawer: Drawer } = await importOriginal();
  return {
    AgentHistoryDrawer(props: ComponentProps<typeof Drawer>) {
      frames(props.expanded);
      return <Drawer {...props} />;
    },
  };
});
vi.mock('@/lib/tauri', () => ({
  agentListConversationsByConnection: vi.fn(async () => []),
  agentListOrphanConversationGroups: vi.fn(async () => []),
  agentSearchConversations: vi.fn(async () => []),
  agentCancelConversationSearch: vi.fn(async () => true),
  agentLoadActiveMessages: vi.fn(async () => ({ messages: [], hasEarlier: false })),
}));

let root: Root;
let parent: HTMLDivElement;
beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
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
      {
        id: 'other',
        name: '另一台机器',
        host: 'localhost',
        port: 2222,
        username: 'test',
        authMethod: 'Password',
      },
    ],
  });
  useSessionStore.setState({
    sessions: {
      a: { id: 'a', connectionId: 'a', configId: 'host', createdAt: '', status: 'connected' },
    },
    activeSessionId: 'a',
  });
  parent = document.createElement('div');
  document.body.append(parent);
  root = createRoot(parent);
});

afterEach(() => {
  act(() => root.unmount());
  parent.remove();
  vi.unstubAllGlobals();
});

it('切会话从窗口右侧以窄抽屉打开，只有聚焦搜索框才进入输入状态', async () => {
  const view = (open: boolean) => (
    <div style={{ marginRight: 368 }}>
      <button>历史</button>
      <ChatHistoryModal open={open} fromAgent onClose={() => {}} />
    </div>
  );
  await act(async () => root.render(view(false)));
  const trigger = parent.querySelector('button')!;
  trigger.focus();
  await act(async () => root.render(view(true)));
  expect(frames).toHaveBeenCalled();
  expect(frames.mock.calls.every(([expanded]) => !expanded)).toBe(true);
  const dialog = document.querySelector('[role="dialog"]')!;
  const field = dialog.querySelector('input')!;
  expect(dialog.parentElement).toBe(document.body);
  expect(dialog.querySelector(':scope > .right-0')).not.toBeNull();
  expect(document.activeElement).toBe(dialog);
  act(() => field.focus());
  expect(document.activeElement).toBe(field);
  expect(frames.mock.calls.every(([expanded]) => !expanded)).toBe(true);
  await act(async () => root.render(view(false)));
  expect(document.activeElement).toBe(trigger);
});

it('主动查找当前对话时仍能直接输入', async () => {
  await act(async () => root.render(<ConversationFind onClose={() => {}} />));
  expect(document.activeElement).toBe(parent.querySelector('input'));
});

it('搜索框反复聚焦时从当前高度接续，点会话时等松手才收起', async () => {
  vi.mocked(tauri.agentListConversationsByConnection).mockResolvedValueOnce([
    { id: 'c', connectionId: 'host', title: '部署记录', createdAt: '', updatedAt: '' },
  ]);
  await act(async () => root.render(<ChatHistoryModal open fromAgent onClose={() => {}} />));
  const field = document.querySelector('input')!;
  const row = Array.from(document.querySelectorAll('button')).find((button) =>
    button.textContent?.includes('部署记录'),
  )!;
  const plays: { frames: Keyframe[]; duration: number; currentTime: number; cancel: () => void }[] =
    [];
  Object.defineProperty(field, 'animate', {
    value: (frames: Keyframe[], { duration }: { duration: number }) => {
      const play = { frames, duration, currentTime: 0, cancel: vi.fn() };
      plays.push(play);
      return play;
    },
  });

  act(() => field.focus());
  const opening = plays[0];
  const i = Math.floor(opening.frames.length / 4);
  opening.currentTime = (i * opening.duration) / (opening.frames.length - 1);
  act(() => field.blur());
  expect(opening.cancel).toHaveBeenCalledOnce();
  expect(plays[1].frames[0].height).toBeDefined();
  expect(plays[1].frames[0].height).toBe(opening.frames[i].height);
  plays[1].currentTime = plays[1].duration;
  act(() => field.focus());
  plays[2].currentTime = plays[2].duration;
  act(() => {
    row.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    row.focus();
  });
  expect(plays).toHaveLength(3);
  act(() => {
    row.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
  });
  expect(plays).toHaveLength(4);
  expect(plays[3].frames[0].height).toBe(opening.frames[opening.frames.length - 1].height);
});

it('Agent 只列出并搜索当前机器，搜索为空也不提供跨机器入口', async () => {
  await act(async () => root.render(<ChatHistoryModal open fromAgent onClose={() => {}} />));
  expect(document.querySelector('[aria-label="服务器范围"]')).toBeNull();
  expect(tauri.agentListConversationsByConnection).toHaveBeenCalledWith('host', true);
  expect(tauri.agentListConversationsByConnection).not.toHaveBeenCalledWith('other', true);
  expect(tauri.agentListOrphanConversationGroups).not.toHaveBeenCalled();
  await act(async () => history.getState().performSearch('测试'));
  expect(tauri.agentSearchConversations).toHaveBeenCalledWith(
    '测试',
    'host',
    false,
    expect.anything(),
  );
  expect(document.body.textContent).toContain('没有找到匹配');
  expect(document.body.textContent).not.toContain('全部服务器');
});

it('服务发生变化时只在用户重试后发起一次新搜索', async () => {
  await act(async () => root.render(<ChatHistoryModal open fromAgent onClose={() => {}} />));
  const search = vi.mocked(tauri.agentSearchConversations);
  search.mockRejectedValueOnce({ kind: 'PluginConflict', message: '搜索服务已变化' });
  await act(async () => history.getState().performSearch('nginx'));
  const request = search.mock.lastCall![3]!.requestId;
  expect(search).toHaveBeenCalledTimes(1);
  expect(document.body.textContent).toContain('搜索服务已变化');
  expect(tauri.agentCancelConversationSearch).toHaveBeenCalledWith(request);
  const retry = Array.from(document.querySelectorAll('button')).find((button) => button.textContent === '重试');
  await act(async () => retry!.click());
  expect(search).toHaveBeenCalledTimes(2);
  expect(search.mock.lastCall![3]!.requestId).not.toBe(request);
  expect(document.body.textContent).not.toContain('搜索服务已变化');
});

it('断线时仍只列当前机器，点击会话先预览', async () => {
  const a = useSessionStore.getState().sessions.a;
  useSessionStore.setState({ sessions: { a: { ...a, status: 'disconnected' } } });
  vi.mocked(tauri.agentListConversationsByConnection).mockResolvedValueOnce([
    { id: 'c', connectionId: 'host', title: '离线记录', createdAt: '', updatedAt: '' },
  ]);
  await act(async () => root.render(<ChatHistoryModal open fromAgent onClose={() => {}} />));
  expect(document.querySelector('[aria-label="服务器范围"]')).toBeNull();
  expect(document.body.textContent).not.toContain('另一台机器');
  const row = Array.from(document.querySelectorAll('button')).find((b) =>
    b.textContent?.includes('离线记录'),
  );
  await act(async () => row!.click());
  expect(tauri.agentLoadActiveMessages).toHaveBeenCalledWith('c');
  expect(document.body.textContent).toContain('连接并继续');
});

it('设置从第一帧显示双栏，可选择机器，搜索为空时能扩大到全部服务器', async () => {
  await act(async () => root.render(<ChatHistoryModal open onClose={() => {}} />));
  expect(frames).toHaveBeenCalled();
  expect(frames.mock.calls.every(([expanded]) => expanded)).toBe(true);
  expect(document.activeElement).toBe(document.querySelector('input'));
  expect(document.querySelector('[aria-label="服务器范围"]')).not.toBeNull();
  await act(async () => {
    history.getState().setFilter({ connectionId: 'host' });
    await history.getState().performSearch('测试');
  });
  const all = Array.from(document.querySelectorAll('button')).find((b) =>
    b.textContent?.includes('在全部服务器中搜索'),
  );
  await act(async () => all!.click());
  expect(tauri.agentSearchConversations).toHaveBeenLastCalledWith(
    '测试',
    undefined,
    false,
    expect.anything(),
  );
});
