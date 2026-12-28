// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import * as tauri from '@/lib/tauri';
import { useConversationStore } from '@/stores/conversationStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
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
