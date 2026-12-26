// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import TransferQueue from '@/components/sftp/TransferQueue';
import { useSessionStore } from '@/stores/sessionStore';
import { useTransferStore, type StoredTransferItem } from '@/stores/transferStore';
import MobileTransferCenter from './MobileTransferCenter';

afterEach(() => {
  useTransferStore.setState(useTransferStore.getInitialState(), true);
  useSessionStore.setState(useSessionStore.getInitialState(), true);
  vi.unstubAllGlobals();
});

function transfer(id: string, status: 'active' | 'done'): StoredTransferItem {
  return {
    id,
    status,
    kind: 'download',
    sessionId: 'session',
    fileName: id,
    localPath: id,
    remotePath: '/' + id,
    total: 100,
    written: status === 'done' ? 100 : 0,
    createdAt: 1,
    statusText: status,
  };
}

it.each(['桌面', '手机'])('%s传输中心只重绘进度变化的行，仍能清除记录和显示失败', (platform) => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  // 两端行组件渲染时都会读取已传字节数。用它观察历史行是否被进度更新牵连。
  const readHistory = vi.fn(() => 100);
  const history = Array.from({ length: 50 }, (_, i) => ({
    ...transfer('old-' + i, 'done'),
    get written() {
      return readHistory();
    },
  }));
  const all = [...history, transfer('now', 'active')];
  useTransferStore.setState({
    open: true,
    items: Object.fromEntries(all.map((item) => [item.id, item])),
    order: all.map((item) => item.id),
  });
  const root = createRoot(document.createElement('div'));
  const mobile = platform === '手机';
  const { updateItem } = useTransferStore.getState();
  try {
    act(() =>
      root.render(mobile ? <MobileTransferCenter /> : <TransferQueue open onClose={vi.fn()} />),
    );
    expect(document.body.textContent).toContain('old-49');
    expect(readHistory).toHaveBeenCalled();
    readHistory.mockClear();
    for (let written = 1; written <= 20; written++) {
      act(() => updateItem('now', { written, statusText: '下载 ' + written + '%' }));
    }
    if (mobile) {
      expect(document.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBe(
        '20',
      );
    } else {
      expect(document.body.textContent).toContain('下载 20%');
    }
    expect(readHistory.mock.calls.length).toBe(0);
    const clear = [...document.querySelectorAll('button')].find(
      (b) => b.textContent === (mobile ? '清除记录' : '清除已完成'),
    );
    act(() => clear!.click());
    expect(document.body.textContent).not.toContain('old-49');
    act(() => updateItem('now', { status: 'error', statusText: '连接中断' }));
    expect(document.body.textContent).toContain('连接中断');
    if (mobile) {
      // 传输记录本身没变，重连或断开仍要即时改变重试入口。
      expect(document.body.textContent).not.toContain('重试');
      act(() =>
        useSessionStore.setState({
          sessions: {
            session: {
              id: 'session',
              status: 'connected',
              connectionId: 'user@host',
              createdAt: '2026-01-01',
            },
          },
        }),
      );
      expect(document.body.textContent).toContain('重试');
      act(() => useSessionStore.getState().updateSessionStatus('session', 'disconnected'));
      expect(document.body.textContent).not.toContain('重试');
    }
  } finally {
    act(() => root.unmount());
  }
});
