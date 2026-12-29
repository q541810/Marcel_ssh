// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { resetBackHandlers } from '@/lib/backHandler';
import { pluginArtifactIds } from '@/lib/pluginArtifacts';
import { isDeliveredToolResult, summarizeToolCalls } from '@/lib/toolCallSummary';
import { storedMessageToAgentMessage } from '@/stores/messageConversion';
import { buildMessageRows } from './agentMessageRows';
import ToolCallCard from './ToolCallCard';

const { invoke, convertFileSrc, mobile } = vi.hoisted(() => ({
  invoke: vi.fn(), convertFileSrc: vi.fn(), mobile: vi.fn(),
}));
vi.mock('@tauri-apps/api/core', async (original) => ({
  ...await original<typeof import('@tauri-apps/api/core')>(), invoke, convertFileSrc,
}));
vi.mock('@/platform', async (original) => ({
  ...await original<typeof import('@/platform')>(), isMobilePlatform: mobile,
}));

const id = '5ab6f2de-753a-4b1c-a0ab-234543678abc';
const otherId = '68bb5adf-1234-4276-b66c-71fc9446c515';
const path = `/config/plugin-artifacts/preview/${id}.png`;
const local = {
  file: { id, name: '小猫.png', size: 2048, kind: 'image', mime: 'image/png' },
  previewPath: path,
};
const fake = { id, name: '注入.html', kind: 'video', previewPath: 'https://unsafe.test/play' };
const metadata = { kind: 'pluginArtifacts', files: [fake] };

function history(overrides: Record<string, unknown> = {}) {
  return storedMessageToAgentMessage({
    id: 'artifact', conversationId: 'conv', role: 'tool', content: '已完成',
    createdAt: '2026-01-01T00:00:00Z', timestamp: '2026-01-01T00:00:00Z',
    toolCallsJson: JSON.stringify({
      id: 'image', name: 'generate_image', success: true, blocked: false, metadata, ...overrides,
    }),
  });
}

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
  mobile.mockReset().mockReturnValue(false);
  convertFileSrc.mockReset().mockReturnValue('asset://localhost/preview.png');
  invoke.mockReset().mockImplementation(async (command) =>
    command === 'plugin_artifact_info' ? local : undefined,
  );
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  resetBackHandlers();
  vi.unstubAllGlobals();
});

async function render(message = history()) {
  await act(async () => root.render(<ToolCallCard message={message} />));
}

async function click(text: string) {
  const button = Array.from(document.querySelectorAll('button'))
    .find((el) => el.textContent === text || el.getAttribute('aria-label') === text);
  expect(button, text).toBeDefined();
  await act(async () => button!.click());
}

it('keeps delivered files visible once in folded turns and tool groups without fetching offscreen files', () => {
  const file = history({ name: 'plugin__abc' });
  const text = history({ name: 'plugin__def', metadata: {} });
  const process = Array.from({ length: 1000 }, (_, i) => ({ ...text, id: `t${i}` }));
  const messages = [
    { id: 'user', role: 'user' as const, content: '开始', timestamp: '' },
    ...process, file, { ...text, id: 'text' },
    { id: 'answer', role: 'assistant' as const, content: '已完成', timestamp: '' },
  ];
  expect(summarizeToolCalls([file])).toEqual([]);
  expect(isDeliveredToolResult(text)).toBe(false);
  for (const foldTurns of [true, false]) {
    const { rows } = buildMessageRows(messages, {
      foldTurns, tailActive: false, expandedTurns: {}, expandedGroups: new Set(), matchedIds: new Set(),
    });
    expect(rows.filter((r) => r.key === 'message:artifact')).toHaveLength(1);
    expect(rows.some((r) => r.key === 'message:t0')).toBe(false);
  }
  expect(invoke).not.toHaveBeenCalled();
});

it('ignores unverifiable tools, interrupted output, bogus IDs and attachments embedded in the text', async () => {
  for (const message of [
    history({ name: 'bash' }), history({ success: false }), history({ blocked: true }),
    history({ was_aborted: true }), history({ was_timeout: true }), { ...history(), isExecuting: true },
    history({ metadata: { ...metadata, files: [null, {}, { id: '../private' }, { id: fake.previewPath }] } }),
    history({ metadata: { kind: 'untrusted', files: [fake] } }),
    { ...history({ metadata: null }), content: JSON.stringify(metadata) },
  ]) {
    expect(isDeliveredToolResult(message)).toBe(false);
    await render(message);
  }
  expect(invoke).not.toHaveBeenCalled();
  expect(convertFileSrc).not.toHaveBeenCalled();
  expect(host.querySelector('img, video, iframe, audio')).toBeNull();
});

it.each([false, true])('opens only the host-resolved local preview from collapsed history, mobile %s', async (phone) => {
  mobile.mockReturnValue(phone);
  const msg = history({ metadata: { ...metadata, files: [fake, fake] } });
  expect(pluginArtifactIds(msg)).toEqual([id]);
  msg.imagePaths = [fake.previewPath];
  await render(msg);
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(invoke).toHaveBeenCalledWith('plugin_artifact_info', { id });
  expect(convertFileSrc).toHaveBeenCalledWith(path);
  expect(host.textContent).toContain('小猫.png');
  expect(host.textContent).toContain('2.0 KB');
  expect(host.innerHTML).not.toContain('unsafe.test');
  expect(host.innerHTML).not.toContain('注入.html');
  await click('预览 小猫.png');
  expect(document.querySelectorAll('img[src="asset://localhost/preview.png"]')).toHaveLength(2);
  if (phone) await act(async () => { expect(window.__marcelHandleBack?.()).toBe(true); });
});

it.each(['audio', 'video'])('plays local %s on demand with a fallback for unsupported codecs', async (kind) => {
  invoke.mockResolvedValueOnce({
    file: { ...local.file, kind, mime: `${kind}/mp4`, name: '短片.mp4' }, previewPath: path.replace('.png', '.mp4'),
  });
  await render(history({ name: 'plugin__test' }));
  const media = host.querySelector<HTMLMediaElement>(kind)!;
  expect(media.controls).toBe(true);
  expect(media.preload).toBe('none');
  expect(media.autoplay).toBe(false);
  await act(async () => { media.dispatchEvent(new Event('error')); });
  expect(host.textContent).toContain('另存后打开');
  await click('重新加载');
  expect(host.querySelector(kind)).not.toBeNull();
});

it('keeps ordinary files inert, shows the desktop share copy and treats cancellation as silent', async () => {
  invoke.mockResolvedValueOnce({
    file: { ...local.file, kind: 'file', mime: 'text/html', name: '文档.html' },
    previewPath: null,
  });
  await render();
  expect(convertFileSrc).not.toHaveBeenCalled();
  expect(host.querySelector('img, audio, video, iframe, object, a')).toBeNull();
  await click('在文件夹中显示');
  expect(invoke).toHaveBeenCalledWith('plugin_artifact_share', { id });
  expect(host.textContent).toContain('临时副本');
  invoke.mockRejectedValueOnce({ kind: 'Cancelled', message: '已取消' });
  await click('另存为');
  expect(host.querySelector('[role=alert]')).toBeNull();
  expect(host.textContent).not.toContain('已另存');
  invoke.mockRejectedValueOnce({ kind: 'Other', message: '没有写入权限' });
  await click('另存为');
  expect(host.querySelector('[role=alert]')?.textContent).toBe('没有写入权限');
  await click('另存为');
  expect(invoke).toHaveBeenLastCalledWith('plugin_artifact_save', { id });
  expect(host.textContent).toContain('已另存文件');
});

it('shows a local-only placeholder on another device, retries, and rejects an ID mismatch', async () => {
  invoke.mockRejectedValueOnce({ kind: 'Other', message: '本机找不到此附件，可能已删除或由其他设备生成' });
  await render();
  expect(host.textContent).toContain('其他设备');
  expect(host.textContent).not.toContain('另存为');
  invoke.mockResolvedValueOnce({ ...local, file: { ...local.file, id: otherId } });
  await click('重试');
  expect(host.textContent).toContain('附件信息与请求不符');
  expect(convertFileSrc).not.toHaveBeenCalled();
  await click('重试');
  expect(host.querySelector('img')).not.toBeNull();
});

it('discards a late lookup after the row switches messages and rechecks the file on remount', async () => {
  let finish!: (value: typeof local) => void;
  invoke.mockReturnValueOnce(new Promise<typeof local>((resolve) => { finish = resolve; }));
  await render();
  expect(host.textContent).toContain('正在读取附件');
  invoke.mockResolvedValueOnce({
    file: { ...local.file, id: otherId, kind: 'file', name: '新文件', mime: 'text/plain' },
    previewPath: null,
  });
  await render(history({ metadata: { ...metadata, files: [{ id: otherId }] } }));
  await act(async () => { finish(local); });
  expect(host.textContent).toContain('新文件');
  expect(host.textContent).not.toContain('小猫.png');
  expect(host.querySelector('img')).toBeNull();
  invoke.mockRejectedValueOnce({ kind: 'Other', message: '本机找不到此附件' });
  await render();
  expect(invoke).toHaveBeenCalledTimes(3);
  expect(host.textContent).toContain('本机找不到此附件');
});

it('keeps each attachment independent while the system picker is open', async () => {
  const both = history({ metadata: { ...metadata, files: [fake, { id: otherId }] } });
  invoke.mockResolvedValueOnce(local).mockResolvedValueOnce({
    file: { ...local.file, id: otherId, name: '第二张.png' },
    previewPath: path.replace(id, otherId),
  });
  await render(both);
  let finish!: () => void;
  invoke.mockReturnValueOnce(new Promise<void>((resolve) => { finish = resolve; }));
  await click('另存为');
  expect(invoke).toHaveBeenLastCalledWith('plugin_artifact_save', { id });
  expect(host.querySelector<HTMLButtonElement>('button[aria-label="删除本机附件 小猫.png"]')?.disabled).toBe(true);
  expect(host.querySelector<HTMLButtonElement>('button[aria-label="删除本机附件 第二张.png"]')?.disabled).toBe(false);
  await click('另存为');
  expect(invoke).toHaveBeenCalledTimes(3);
  await act(async () => { finish(); });
  expect(host.textContent).toContain('已另存文件');
});

it.each([false, true])('confirms removal, respects back or cancel and clears every live copy, mobile %s', async (phone) => {
  mobile.mockReturnValue(phone);
  const message = history();
  await act(async () => root.render(<><ToolCallCard message={message} /><ToolCallCard message={message} /></>));
  expect(host.querySelectorAll('img')).toHaveLength(2);
  expect(invoke).toHaveBeenCalledTimes(1);
  if (phone) {
    await click('分享');
    expect(invoke).toHaveBeenCalledWith('plugin_artifact_share', { id });
    expect(host.textContent).not.toContain('在文件夹中显示');
  }
  await click('删除本机附件 小猫.png');
  expect(document.body.textContent).toContain('对话记录和已另存的文件会保留');
  if (phone) await act(async () => { expect(window.__marcelHandleBack?.()).toBe(true); });
  else await click('取消');
  expect(invoke).not.toHaveBeenCalledWith('plugin_artifact_remove', { id });
  await click('删除本机附件 小猫.png');
  invoke.mockRejectedValueOnce({ kind: 'Other', message: '正在使用' });
  await click('确认删除');
  expect(host.querySelector('[role=alert]')?.textContent).toBe('正在使用');
  expect(host.querySelectorAll('img')).toHaveLength(2);
  await click('删除本机附件 小猫.png');
  await click('确认删除');
  expect(invoke).toHaveBeenLastCalledWith('plugin_artifact_remove', { id });
  expect(host.textContent).toContain('已从本机删除');
  expect(host.querySelector('img')).toBeNull();
});
