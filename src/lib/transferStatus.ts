import type { FolderUploadPhase } from './sftpUploadStatus';

export type TransferKind = 'upload' | 'folder-upload' | 'download';

export type TransferStatus =
  | 'queued'
  | 'active'
  | 'cancelling'
  | 'done'
  | 'error'
  | 'cancelled';

/** upload + folder-upload 共用上传道，download 独占下载道 */
export type TransferLane = 'upload' | 'download';

export interface TransferItem {
  id: string;
  kind: TransferKind;
  sessionId: string;
  fileName: string;
  /** 上传源路径 / 下载保存路径 */
  localPath: string;
  remotePath: string;
  flat?: boolean;
  phase?: FolderUploadPhase;
  written: number;
  total: number;
  statusText: string;
  createdAt: number;
  finishedAt?: number;
  /**
   * 条目来源：'user'（SFTP 面板/拖拽，前端 transferScheduler 双道调度）
   * | 'agent'（Agent 工具发起，后端互斥调度一次一个，前端只展示/取消、
   *   不进 lane 调度）。缺省 'user'（旧数据兼容）。
   */
  source?: 'user' | 'agent';
  /** Agent 发起传输的所属任务 id（source==='agent' 时有值；跳转/标识用） */
  taskId?: string;
}

const FINISHED_STATUSES: ReadonlySet<TransferStatus> = new Set(['done', 'error', 'cancelled']);

export function isFinished(status: TransferStatus): boolean {
  return FINISHED_STATUSES.has(status);
}

export function laneOf(kind: TransferKind): TransferLane {
  return kind === 'download' ? 'download' : 'upload';
}

export interface StoredTransferItem extends TransferItem {
  status: TransferStatus;
}

