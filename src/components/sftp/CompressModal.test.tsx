// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { sftpCompressArchive, sshExecLongCancel } from '@/lib/tauri';
import { subscriberCount } from '@/lib/tauriEvent';
import MobileCompressSheet from '@/mobile/MobileCompressSheet';
import CompressModal from './CompressModal';

vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@/lib/tauri', () => ({ sftpCompressArchive: vi.fn(), sshExecLongCancel: vi.fn() }));

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

it.each([
  { name: '桌面', Modal: CompressModal },
  { name: '手机', Modal: MobileCompressSheet },
])('$name 压缩中卸载文件面板，立即停表但不取消远端压缩', async ({ Modal }) => {
  const root = createRoot(document.createElement('div'));
  let finish!: () => void;
  vi.mocked(sftpCompressArchive).mockReturnValueOnce(new Promise<void>((resolve) => { finish = resolve; }));
  try {
    await act(async () => {
      root.render(<Modal open sessionId="s1" remoteDir="/home/work" onClose={vi.fn()} onCompressed={vi.fn()} />);
    });
    const start = Array.from(document.querySelectorAll('button')).find((b) => b.textContent?.includes('开始压缩'));
    await act(async () => { start!.click(); });
    expect(sftpCompressArchive).toHaveBeenCalledOnce();
    expect(vi.getTimerCount()).toBe(1);
    await act(async () => { root.render(null); });
    expect(subscriberCount('ssh-long-done')).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
    // 成功事件已无人接收，命令正常返回也不会走失败清理。
    await act(async () => { finish(); });
    expect(sshExecLongCancel).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    act(() => root.unmount());
  }
});
