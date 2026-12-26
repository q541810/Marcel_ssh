import { describe, it, expect, beforeEach, vi } from 'vitest';

vi.mock('./transferFlyAnimation', () => ({ flyToTransferCenter: vi.fn() }));

vi.mock('@/lib/tauri', () => ({
  sftpUploadStream: vi.fn(),
  sftpUploadFolderStream: vi.fn(),
  sftpDownloadStream: vi.fn(),
  sftpCancelUpload: vi.fn(async () => {}),
  sftpCancelDownload: vi.fn(async () => {}),
}));

vi.mock('@/stores/sessionStore', async () => {
  const { create } = await import('zustand');
  const useSessionStore = create(() => ({ sessions: {}, activeSessionId: null }));
  return { useSessionStore };
});

import {
  sftpUploadStream,
  sftpDownloadStream,
  sftpCancelUpload,
  sftpCancelDownload,
} from '@/lib/tauri';
import { useSessionStore } from '@/stores/sessionStore';
import { flyToTransferCenter } from './transferFlyAnimation';
import { useTransferStore, type TransferItem } from '@/stores/transferStore';
import {
  enqueueTransfer,
  enqueueTransfers,
  cancelTransfer,
  initTransferScheduler,
  _resetForTests,
} from '@/stores/transferScheduler';

type Deferred = { resolve: () => void; reject: (e: unknown) => void };

function deferredMock(fn: ReturnType<typeof vi.fn>): Deferred[] {
  const deferred: Deferred[] = [];
  fn.mockImplementation(
    () =>
      new Promise<void>((resolve, reject) => {
        deferred.push({ resolve, reject });
      }),
  );
  return deferred;
}

let seq = 0;
function makeItem(patch: Partial<TransferItem> = {}): TransferItem {
  seq += 1;
  return {
    id: `t-${seq}`,
    kind: 'upload',
    sessionId: 's1',
    fileName: `file-${seq}.txt`,
    localPath: `C:/tmp/file-${seq}.txt`,
    remotePath: `/srv/file-${seq}.txt`,
    written: 0,
    total: 100,
    statusText: '排队中',
    createdAt: seq,
    ...patch,
  };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

function status(id: string) {
  return useTransferStore.getState().items[id]?.status;
}

describe('transferScheduler', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    _resetForTests();
    useTransferStore.setState({ items: {}, order: [], unreadErrorIds: [], open: false });
    useSessionStore.setState({
      sessions: { s1: { id: 's1', status: 'connected' } },
    } as never);
  });

  it('同批只飞一次，紧接在旧任务后，单项取消和失败不打乱执行顺序', async () => {
    const pending = deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const [first, a, b, c] = Array.from({ length: 4 }, () => makeItem());
    const finished = vi.fn();
    enqueueTransfer(first);
    expect(flyToTransferCenter).toHaveBeenCalledWith('upload');
    enqueueTransfers([a, b, c], finished);
    expect(flyToTransferCenter).toHaveBeenCalledTimes(2);
    expect(useTransferStore.getState().order).toEqual([first.id, a.id, b.id, c.id]);
    expect(pending).toHaveLength(1);
    cancelTransfer(b.id);
    pending[0].resolve();
    await flush();
    expect(status(a.id)).toBe('active');
    pending[1].reject(new Error('拒绝'));
    await flush();
    expect(status(c.id)).toBe('active');
    useTransferStore.getState().updateItem(c.id, { status: 'done' });
    pending[2].resolve();
    await flush();
    expect(finished.mock.calls.map(([item]) => [item.id, item.status])).toEqual([
      [b.id, 'cancelled'], [a.id, 'error'], [c.id, 'done'],
    ]);
    expect(sftpUploadStream).toHaveBeenCalledTimes(3);
  });

  it('入队时会话已断开，整批立即交回，沿用逐项入队的完成记录裁剪', () => {
    const batch = Array.from({ length: 3000 }, () => makeItem({ sessionId: 'gone' }));
    const finished = vi.fn();
    const changed = vi.fn();
    const stop = useTransferStore.subscribe(changed);
    try {
      enqueueTransfers(batch, finished);
    } finally {
      stop();
    }
    expect(changed).toHaveBeenCalledTimes(2);
    expect(sftpUploadStream).not.toHaveBeenCalled();
    expect(finished.mock.calls.map(([item]) => item.id)).toEqual(batch.map((item) => item.id));
    expect(finished.mock.calls.every(([item]) => item.status === 'error')).toBe(true);
    const retained = batch.slice(-51).map((item) => item.id);
    expect(useTransferStore.getState().order).toEqual(retained);
    expect(useTransferStore.getState().unreadErrorIds).toEqual(retained);
  });

  it('断连批量收尾只影响排队项，运行项等后端，另一会话接着上传', async () => {
    initTransferScheduler();
    useSessionStore.setState({
      sessions: { s1: { status: 'connected' }, s2: { status: 'connected' } },
    } as never);
    const pending = deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const batch = Array.from({ length: 101 }, () => makeItem());
    const finished = vi.fn();
    const other = makeItem({ sessionId: 's2' });
    enqueueTransfers(batch, finished);
    enqueueTransfer(other);
    const changed = vi.fn();
    const stop = useTransferStore.subscribe(changed);
    try {
      useSessionStore.setState({ sessions: { s2: { status: 'connected' } } } as never);
    } finally {
      stop();
    }
    expect(changed).toHaveBeenCalledTimes(1);
    expect(finished).toHaveBeenCalledTimes(100);
    expect(useTransferStore.getState().unreadErrorIds).toEqual(batch.slice(1).map((item) => item.id));
    expect(status(batch[0].id)).toBe('active');
    expect(status(other.id)).toBe('queued');
    pending[0].reject(new Error('断开'));
    await flush();
    expect(finished).toHaveBeenCalledTimes(101);
    expect(status(other.id)).toBe('active');
    pending[1].resolve();
    await flush();
  });

  it.each(['upload', 'download'] as const)('跨会话 %s 绑定两端原始会话，不随当前页面切换', async (kind) => {
    const method = kind === 'upload' ? sftpUploadStream : sftpDownloadStream;
    const pending = deferredMock(method as ReturnType<typeof vi.fn>);
    const peer = { peerId: 's2', peerName: '资料机' };
    useSessionStore.setState({
      activeSessionId: 's3',
      sessions: Object.fromEntries(['s1', 's2', 's3'].map((id) => [id, { id, status: 'connected' }])),
    } as never);
    const item = makeItem({ kind, peer, localPath: '/资料/file' });
    enqueueTransfer(item);
    expect(method).toHaveBeenCalledWith('s1', item.remotePath, '/资料/file', item.id, peer);
    const queued = makeItem({ kind, peer });
    enqueueTransfer(queued);
    useSessionStore.setState({ sessions: { s1: { id: 's1', status: 'connected' } } } as never);
    pending[0].resolve();
    await flush();
    expect(status(item.id)).toBe('done');
    expect(status(queued.id)).toBe('error');
    expect(method).toHaveBeenCalledTimes(1);
  });

  it.each(['upload', 'download'] as const)(
    '重试来自 Agent 的 %s 保留原始 Linux 环境和路径检查',
    async (kind) => {
      const method = kind === 'upload' ? sftpUploadStream : sftpDownloadStream;
      const pending = deferredMock(method as ReturnType<typeof vi.fn>);
      const linux = { linuxId: 'stable', linuxName: '开发', fromAgent: true };
      const item = makeItem({
        kind,
        linux,
        taskId: 'task',
        localPath: '/root/file',
        originSessionId: 's0',
      });
      enqueueTransfer(item);
      expect(method).toHaveBeenCalledWith('s1', item.remotePath, '/root/file', item.id, linux);
      pending[0].resolve();
      await flush();
      expect(status(item.id)).toBe('done');
    },
  );

  it('runs upload lane FIFO serially and starts next after resolve', async () => {
    const uploads = deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const a = makeItem();
    const b = makeItem();
    enqueueTransfer(a);
    enqueueTransfer(b);

    expect(status(a.id)).toBe('active');
    expect(status(b.id)).toBe('queued');
    expect(sftpUploadStream).toHaveBeenCalledTimes(1);

    uploads[0].resolve();
    await flush();
    expect(status(a.id)).toBe('done');
    expect(status(b.id)).toBe('active');
    expect(sftpUploadStream).toHaveBeenCalledTimes(2);
  });

  it('runs upload and download lanes concurrently', async () => {
    deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    deferredMock(sftpDownloadStream as ReturnType<typeof vi.fn>);
    const up = makeItem();
    const down = makeItem({ kind: 'download' });
    enqueueTransfer(up);
    enqueueTransfer(down);
    expect(status(up.id)).toBe('active');
    expect(status(down.id)).toBe('active');
  });

  it('starts next item after rejection and marks error', async () => {
    const uploads = deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const a = makeItem();
    const b = makeItem();
    enqueueTransfer(a);
    enqueueTransfer(b);

    uploads[0].reject(new Error('网络错误'));
    await flush();
    expect(status(a.id)).toBe('error');
    expect(useTransferStore.getState().items[a.id].statusText).toContain('上传失败');
    expect(status(b.id)).toBe('active');
  });

  it('cancel of queued item marks cancelled without calling Rust', () => {
    deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const a = makeItem();
    const b = makeItem();
    enqueueTransfer(a);
    enqueueTransfer(b);

    cancelTransfer(b.id);
    expect(status(b.id)).toBe('cancelled');
    expect(sftpCancelUpload).not.toHaveBeenCalled();
  });

  it('cancel of active item calls cancel command; final state from rejection', async () => {
    const downloads = deferredMock(sftpDownloadStream as ReturnType<typeof vi.fn>);
    const a = makeItem({ kind: 'download' });
    enqueueTransfer(a);

    cancelTransfer(a.id);
    expect(status(a.id)).toBe('cancelling');
    expect(sftpCancelDownload).toHaveBeenCalledWith(a.id);

    // 生产形态：AppError::Ssh 的 Display 会加 `SSH error: ` 前缀（error.rs），
    // 取消判定必须包含式匹配，否则用户点取消会看到红色「下载失败」。
    downloads[0].reject({ kind: 'Ssh', message: 'SSH error: 下载已取消' });
    await flush();
    expect(status(a.id)).toBe('cancelled');
    expect(useTransferStore.getState().items[a.id].statusText).toContain('下载已取消');
  });

  it('treats agent-style suffixed cancel message as cancelled', async () => {
    const uploads = deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const a = makeItem();
    enqueueTransfer(a);

    // Agent 传输路径的取消文案带后缀（sftp_transfer.rs: `上传已取消: {msg}`）
    uploads[0].reject({ kind: 'Ssh', message: 'SSH error: 上传已取消: channel closed' });
    await flush();
    expect(status(a.id)).toBe('cancelled');
  });

  it('does not treat overwrite-refused message as cancelled', async () => {
    const uploads = deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const a = makeItem();
    enqueueTransfer(a);

    // 与 Rust 侧 is_download_cancel 同口径：策略拒绝是失败，不是取消
    uploads[0].reject({
      kind: 'Ssh',
      message: 'SSH error: 本地文件已存在（未允许覆盖）',
    });
    await flush();
    expect(status(a.id)).toBe('error');
    expect(useTransferStore.getState().items[a.id].statusText).toContain('上传失败');
  });

  it('fails queued items whose session is not alive at start', () => {
    deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const a = makeItem({ sessionId: 'gone' });
    const b = makeItem();
    enqueueTransfer(a);
    enqueueTransfer(b);

    expect(status(a.id)).toBe('error');
    expect(useTransferStore.getState().items[a.id].statusText).toContain('会话已断开');
    expect(status(b.id)).toBe('active');
  });

  it('session disconnect fails its queued items via subscription', async () => {
    initTransferScheduler();
    const uploads = deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const a = makeItem();
    const b = makeItem();
    enqueueTransfer(a);
    enqueueTransfer(b);
    expect(status(b.id)).toBe('queued');

    useSessionStore.setState({
      sessions: { s1: { id: 's1', status: 'disconnected' } },
    } as never);
    await flush();
    expect(status(b.id)).toBe('error');

    // active 项由命令 reject 落地
    uploads[0].reject(new Error('连接已关闭'));
    await flush();
    expect(status(a.id)).toBe('error');
  });

  it('invokes onFinished callback once with final item', async () => {
    const uploads = deferredMock(sftpUploadStream as ReturnType<typeof vi.fn>);
    const a = makeItem();
    const onFinished = vi.fn();
    enqueueTransfer(a, onFinished);

    uploads[0].resolve();
    await flush();
    expect(onFinished).toHaveBeenCalledTimes(1);
    expect(onFinished.mock.calls[0][0].status).toBe('done');
  });
});
