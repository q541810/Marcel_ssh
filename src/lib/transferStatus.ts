import type { Session } from './types';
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

export interface LinuxEndpoint {
  linuxId: string;
  linuxName: string;
  /** Preserve Agent path checks when a user retries a failed transfer. */
  fromAgent?: boolean;
}

export interface PeerEndpoint {
  peerId: string;
  peerName: string;
}

export type TransferEndpoint = LinuxEndpoint | PeerEndpoint | { phoneFolder: string };

export function transferLocation(endpoint?: TransferEndpoint) {
  if (!endpoint) return {};
  if ('linuxId' in endpoint) return { linux: { linuxId: endpoint.linuxId, linuxName: endpoint.linuxName, ...(endpoint.fromAgent && { fromAgent: true }) } };
  if ('peerId' in endpoint) return { peer: { peerId: endpoint.peerId, peerName: endpoint.peerName } };
  return { phoneFolder: endpoint.phoneFolder };
}

export interface TransferItem {
  id: string;
  kind: TransferKind;
  sessionId: string;
  fileName: string;
  /** 上传源路径 / 下载保存路径 */
  localPath: string;
  /** localPath 是这个环境中的路径。缺省时沿用桌面路径或用户授权的手机文档。 */
  linux?: LinuxEndpoint;
  /** The opposite end of a manual copy stays bound to this open tab. */
  peer?: PeerEndpoint;
  phoneFolder?: string;
  fromPicker?: boolean;
  targetHostLabel?: string;
  originSessionId?: string;
  targetConnectionId?: string;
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

/** 调度与关闭提醒都按传输绑定的原会话判断，跨机复制依赖两端标签。 */
export function transferSessionIds(item: TransferItem): string[] {
  return item.peer ? [item.sessionId, item.peer.peerId] : [item.sessionId];
}

/** A cross-host task can use a background channel without a visible tab.
 * Resolve by saved id only. An open original tab owns its reconnect even if
 * another tab on the same host is online. */
export function resolveTransferTarget(
  item: Pick<TransferItem, 'sessionId' | 'targetConnectionId'>,
  sessions: Record<string, Session>,
  activeId: string | null,
): Session | undefined {
  const direct = sessions[item.sessionId];
  if (direct && (!item.targetConnectionId || direct.configId === item.targetConnectionId)) return direct;
  if (!item.targetConnectionId) return undefined;
  const matches = Object.values(sessions).filter(
    (session) => session.configId === item.targetConnectionId && session.status === 'connected',
  );
  return matches.find((session) => session.id === activeId) ?? matches[0];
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

