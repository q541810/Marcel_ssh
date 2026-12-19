// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MOBILE_SWITCH_TAB_EVENT } from '@/lib/mobileTabs';
import type { Session } from '@/lib/types';
import { useSessionStore } from '@/stores/sessionStore';
import { useLinuxStore } from '@/stores/linuxStore';
import * as tauri from '@/lib/tauri';
import {
  activateMobileSession,
  openConnectionList,
  rememberMobilePage,
  selectMobileSession,
  useMobileSessions,
  watchMobileSessions,
} from './mobileSessions';

function tab(id: string): Session {
  return { id, configId: 'host', connectionId: 'app', createdAt: '', status: 'connected' };
}

describe('移动会话切换', () => {
  let detach: () => void;
  const page = vi.fn();
  const onPage = (event: Event) => page((event as CustomEvent).detail.tab);
  beforeEach(() => {
    page.mockClear();
    localStorage.clear();
    useLinuxStore.setState(useLinuxStore.getInitialState(), true);
    useMobileSessions.setState(useMobileSessions.getInitialState(), true);
    useSessionStore.setState({ sessions: { a: tab('a'), b: tab('b') }, activeSessionId: 'a' });
    window.addEventListener(MOBILE_SWITCH_TAB_EVENT, onPage);
    detach = watchMobileSessions();
  });
  afterEach(() => {
    detach();
    window.removeEventListener(MOBILE_SWITCH_TAB_EVENT, onPage);
    useSessionStore.setState(useSessionStore.getInitialState(), true);
  });
  it('每个标签记住自己的页面，设置和连接列表不会覆盖上一次位置', () => {
    rememberMobilePage('files');
    openConnectionList();
    rememberMobilePage('terminal');
    activateMobileSession('b');
    expect(page).toHaveBeenLastCalledWith('terminal');
    rememberMobilePage('agent');
    rememberMobilePage('settings');
    activateMobileSession('a');
    expect(page).toHaveBeenLastCalledWith('files');
    activateMobileSession('b');
    expect(page).toHaveBeenLastCalledWith('agent');
    expect(useMobileSessions.getState().listing).toBe(false);
  });
  it('连接完成替换临时 id，保留重排、别名、位置和序号', () => {
    const api = useMobileSessions.getState();
    api.update('b', { label: '排查日志', page: 'agent' });
    api.reorder(['b', 'a']);
    useSessionStore.setState({
      sessions: { a: tab('a'), actual: { ...tab('actual'), openingId: 'b' } },
    });
    const { deck } = useMobileSessions.getState();
    expect(deck.order).toEqual(['actual', 'a']);
    expect(deck.tabs.actual).toEqual({ label: '排查日志', page: 'agent', ordinal: 2 });
    api.reorder(['actual', 'actual']);
    api.reorder(['a', 'b']);
    expect(useMobileSessions.getState().deck).toBe(deck);
    activateMobileSession('b');
    expect(useSessionStore.getState().activeSessionId).toBe('a');
    expect(page).not.toHaveBeenCalled();
  });
  it('明确点选当前标签时退出其他文件位置', () => {
    useMobileSessions.setState({ fileView: { owner: 'a', target: 'b' } });
    activateMobileSession('a', 'files');
    expect(useMobileSessions.getState().fileView).toBeUndefined();
    expect(useSessionStore.getState().activeSessionId).toBe('a');
    expect(page).toHaveBeenLastCalledWith('files');
  });
  it('关闭最后一项同时收起会话面板', () => {
    useMobileSessions.getState().show();
    useSessionStore.setState({ sessions: {}, activeSessionId: null });
    expect(useMobileSessions.getState()).toMatchObject({ panel: null, deck: { order: [], tabs: {} } });
  });

  it('重启后恢复本机标签的顺序和名称，只在点选时请求重连', () => {
    const open = vi.spyOn(tauri, 'linuxConnect');
    try {
      useSessionStore.setState({
        sessions: {
          a: { ...tab('a'), configId: 'linux:guest', linuxId: 'guest', connectionId: 'Debian' },
          b: tab('b'),
          c: { ...tab('c'), configId: 'linux:guest', linuxId: 'guest', connectionId: 'Debian' },
        },
      });
      useMobileSessions.getState().update('c', { label: '项目', page: 'files', dirtyFile: 'temporary.txt' });
      useMobileSessions.getState().reorder(['c', 'b', 'a']);
      detach();
      useSessionStore.setState(useSessionStore.getInitialState(), true);
      useMobileSessions.setState(useMobileSessions.getInitialState(), true);
      detach = watchMobileSessions();

      expect(useSessionStore.getState().sessions).toMatchObject({ a: { status: 'disconnected' }, c: { status: 'disconnected' } });
      expect(Object.keys(useSessionStore.getState().sessions)).toEqual(['c', 'a']);
      expect(useMobileSessions.getState()).toMatchObject({ listing: true, deck: { order: ['c', 'a'], tabs: { c: { label: '项目', page: 'files' } } } });
      expect(useMobileSessions.getState().deck.tabs.c.dirtyFile).toBeUndefined();
      expect(useMobileSessions.getState().reconnectId).toBeUndefined();
      expect(open).not.toHaveBeenCalled();

      selectMobileSession('c');
      expect(useMobileSessions.getState().reconnectId).toBe('c');
      expect(page).toHaveBeenLastCalledWith('files');
    } finally {
      open.mockRestore();
    }
  });

  it('暂时失联不删标签，确认环境删除后清除其标签和恢复记录', async () => {
    const close = vi.spyOn(tauri, 'sshDisconnect').mockResolvedValue(undefined);
    try {
      useSessionStore.setState({
        sessions: { a: { ...tab('a'), configId: 'linux:guest', linuxId: 'guest', status: 'disconnected' }, b: tab('b') },
      });
      useLinuxStore.setState({ runtime: { state: 'unreachable', canActivate: true } });
      expect(useMobileSessions.getState().deck.order).toEqual(['a', 'b']);
      useLinuxStore.setState({ runtime: { state: 'ready', environments: [] } });
      expect(useMobileSessions.getState().deck.order).toEqual(['b']);
      expect(localStorage.getItem('marcel-mobile-linux-tabs')).toBeNull();
      expect(close).toHaveBeenCalledWith('a');
      await Promise.resolve();
    } finally {
      close.mockRestore();
    }
  });
});
