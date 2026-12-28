// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import * as tauri from '@/lib/tauri';
import { useConversationStore } from '@/stores/conversationStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { enqueueTransfer, initTransferScheduler } from '@/stores/transferScheduler';
import { useTransferStore } from '@/stores/transferStore';
import MobileSessionSheet from './MobileSessionSheet';
import { useMobileSessions, watchMobileSessions } from './mobileSessions';

vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

let root: Root;
let detach: () => void;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.spyOn(tauri, 'portForwardList').mockResolvedValue([]);
  vi.spyOn(tauri, 'sshDisconnect').mockResolvedValue(undefined);
  detach = watchMobileSessions();
  root = createRoot(document.createElement('div'));
});

afterEach(() => {
  act(() => root.unmount());
  detach();
  useSessionStore.setState(useSessionStore.getInitialState(), true);
  useMobileSessions.setState(useMobileSessions.getInitialState(), true);
  useTransferStore.setState(useTransferStore.getInitialState(), true);
  useConversationStore.setState(useConversationStore.getInitialState(), true);
  useSettingsStore.setState(useSettingsStore.getInitialState(), true);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function openSheet() {
  useMobileSessions.getState().show();
  act(() => root.render(<MobileSessionSheet onReconnect={vi.fn()} />));
}

it('连接后开启隐私模式，切换器的地址立即脱敏，标签名和对话标题保留', async () => {
  const target = { username: 'alice', host: '192.0.2.1', port: 2222 };
  vi.spyOn(tauri, 'sshConnect').mockResolvedValue({ sessionId: 'a', target });
  vi.spyOn(tauri, 'sshListSessions').mockResolvedValue(['a']);
  vi.spyOn(tauri, 'detectRemoteOs').mockResolvedValue(null);
  await useSessionStore
    .getState()
    .connect({ ...target, authMethod: { type: 'Password', password: '' } });
  useMobileSessions.getState().update('a', { label: '工作机' });
  openSheet();
  expect(document.body.textContent).toContain('alice@192.0.2.1:2222');
  act(() =>
    useSettingsStore.setState(({ settings }) => ({ settings: { ...settings, privacyMode: true } })),
  );
  expect(document.body.textContent).toContain('工作机');
  expect(document.body.textContent).toContain('alice@***:****');
  expect(document.body.innerHTML).not.toMatch(/192\.0\.2\.1|:2222/);
  act(() =>
    useConversationStore.setState({
      activeConversationBySession: { a: 'chat' },
      conversations: {
        chat: { id: 'chat', connectionId: 'a', title: '排查日志', createdAt: '', updatedAt: '' },
      },
    }),
  );
  expect(document.body.textContent).toContain('排查日志');
  expect(document.body.textContent).not.toContain('alice@');
  await act(async () => useSessionStore.getState().disconnect('a'));
});

it.each([
  ['a', '保留会话'],
  ['b', '保留会话'],
  ['b', '仍然关闭'],
])('跨机传输排队时关闭 %s，确认提示后选择「%s」', async (id, action) => {
  initTransferScheduler();
  useSessionStore.setState({
    sessions: Object.fromEntries(
      ['a', 'b', 'c'].map((key) => [
        key,
        { id: key, connectionId: key, createdAt: '', status: 'connected' },
      ]),
    ),
    activeSessionId: 'c',
  });
  const file = {
    kind: 'download' as const,
    fileName: 'x',
    localPath: '/x',
    remotePath: '/x',
    total: 1,
    written: 0,
    createdAt: 1,
    statusText: '',
  };
  const copy = { ...file, sessionId: 'a', peer: { peerId: 'b', peerName: '乙机' } };
  const transfer = useTransferStore.getState();
  transfer.addItems([
    { ...file, id: 'busy', sessionId: 'c' },
    { ...copy, id: 'old' },
  ]);
  transfer.updateItem('busy', { status: 'active' });
  transfer.updateItem('old', { status: 'done' });
  enqueueTransfer({ ...copy, id: 'copy' });
  openSheet();
  act(() => document.querySelector<HTMLButtonElement>(`[aria-label="管理 ${id}"]`)!.click());
  const click = (text: string) =>
    [...document.querySelectorAll('button')].find((b) => b.textContent === text)!.click();
  await act(async () => click('关闭会话'));
  expect(document.body.textContent).toContain('1 项文件传输将中断');
  expect(tauri.sshDisconnect).not.toHaveBeenCalled();
  await act(async () => click(action));
  const { items } = useTransferStore.getState();
  if (action === '保留会话') {
    expect(tauri.sshDisconnect).not.toHaveBeenCalled();
    expect(items.copy.status).toBe('queued');
  } else {
    expect(tauri.sshDisconnect).toHaveBeenCalledWith(id);
    expect(items.copy.status).toBe('error');
  }
  expect(items.busy.status).toBe('active');
  expect(items.old.status).toBe('done');
});
