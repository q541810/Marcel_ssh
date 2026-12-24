// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { storedMessageToAgentMessage } from '@/stores/messageConversion';
import ToolCallCard from './ToolCallCard';

const { resolvePath, mobile } = vi.hoisted(() => ({
  resolvePath: vi.fn(), mobile: vi.fn(),
}));
vi.mock('@/lib/tauri', () => ({ agentResolveImagePath: resolvePath }));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(),
  convertFileSrc: () => 'asset://localhost/archive.webp',
}));
vi.mock('@/platform', async (original) => ({
  ...await original<typeof import('@/platform')>(), isMobilePlatform: mobile,
}));

let host: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  resetBackHandlers();
  resolvePath.mockReset().mockResolvedValue('/images/archive.webp');
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.unstubAllGlobals();
});

async function renderSnapshot(success = true) {
  const path = '/srv/首图.gif';
  const message = storedMessageToAgentMessage({
    id: 'message', conversationId: 'conv', role: 'tool',
    content: success ? 'snapshot' : '图片读取中断',
    createdAt: '2026-01-01T00:00:00Z', timestamp: '2026-01-01T00:00:00Z',
    imagePathsJson: success ? JSON.stringify(['conv/archive.webp']) : null,
    toolCallsJson: JSON.stringify({
      id: 'photo', name: 'view_image', arguments: { path }, success, blocked: false,
      metadata: { path, width: 1200, height: 800, bytes: 2048, format: 'Gif' },
    }),
  });
  await act(async () => root.render(<ToolCallCard message={message} />));
  expect(host.textContent).toContain('查看图片');
  expect(host.textContent).toContain(path);
}

it('marks interrupted image reads without trying to load a snapshot', async () => {
  await renderSnapshot(false);
  expect(host.textContent).toContain('查看失败');
  expect(resolvePath).not.toHaveBeenCalled();
});

it.each([false, true])('opens the saved snapshot without another remote fetch (mobile %s)', async (onMobile) => {
  mobile.mockReturnValue(onMobile);
  await renderSnapshot();
  expect(host.textContent).toContain('1200 × 800 · 2.0 KB · 首帧');
  expect(host.querySelector('img')?.className).toContain('object-contain');
  await act(async () => host.querySelector<HTMLButtonElement>('button[aria-label="预览 首图.gif"]')!.click());
  expect(document.querySelectorAll('img[src="asset://localhost/archive.webp"]')).toHaveLength(2);
  expect(resolvePath).toHaveBeenCalledTimes(1);
  expect(resolvePath).toHaveBeenCalledWith('conv/archive.webp');
  if (onMobile) {
    await act(async () => { expect(window.__marcelHandleBack?.()).toBe(true); });
  }
});

it('shows an unavailable state if the snapshot was removed', async () => {
  resolvePath.mockRejectedValueOnce(new Error('missing'));
  await renderSnapshot();
  expect(host.textContent).toContain('图片不可用');
  expect(host.querySelector('button[aria-label="预览 首图.gif"]')).toBeNull();
});
