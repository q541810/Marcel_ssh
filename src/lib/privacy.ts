/**
 * 隐私模式（Privacy Mode）工具。
 *
 * 开启时，所有显示 SSH 主机 / 端口的 UI（连接列表、快速连接、HostKey 提示、
 * 对话历史、会话描述等）都通过这里集中处理，**只脱敏屏幕显示**——底层
 * 连接和持久化仍然使用真实值，不影响功能。
 *
 * 脱敏格式有意做得不留任何信息痕迹：
 * - host → `***`（不论是 IP 还是域名）
 * - port → `****`
 * 这样旁观者既看不出 IP 段，也猜不出常用端口。
 */

import type { SavedConnection, Session, SshTarget } from './types';
import { isDebugSession } from './debugServer';

export const MASKED_HOST = '***';
export const MASKED_PORT = '****';

export function maskHost(_host: string, privacyMode: boolean): string {
  return privacyMode ? MASKED_HOST : _host;
}

export function maskPort(_port: number, privacyMode: boolean): number | string {
  return privacyMode ? MASKED_PORT : _port;
}

/** `host[:port]` 形式。port 为 null 时只显示 host。 */
export function formatAddress(
  host: string,
  port: number | null,
  privacyMode: boolean,
): string {
  if (privacyMode) {
    return port == null ? MASKED_HOST : `${MASKED_HOST}:${MASKED_PORT}`;
  }
  return port == null ? host : `${host}:${port}`;
}

/** `user@host:port` 形式。username 不脱敏（用户区分自己多台机器的标识）。 */
export function formatConnLabel(
  username: string,
  host: string,
  port: number,
  privacyMode: boolean,
): string {
  if (privacyMode) {
    return `${username}@${MASKED_HOST}:${MASKED_PORT}`;
  }
  return `${username}@${host}:${port}`;
}

/** 已连接的目标只认后端握手结果。显示时再套用当前隐私设置。 */
export function formatSessionAddress(session: Session, privacyMode: boolean): string {
  const target = session.sshTarget;
  if (target) return formatConnLabel(target.username, target.host, target.port, privacyMode);
  // 首次握手失败时只有发起时的标签，可能带有开启隐私模式前的地址。
  if (privacyMode && !session.linuxId && !isDebugSession(session.id)) return `${MASKED_HOST}:${MASKED_PORT}`;
  return session.connectionId;
}

/** 同一目标可以改名、换组；保存项改成了另一台机器或被删后，只用握手时的快照。 */
export function sessionHost(
  session: Session | null | undefined,
  connections: readonly SavedConnection[],
): (SshTarget & { group?: string }) | undefined {
  if (!session?.configId || session.linuxId) return undefined;
  const saved = connections.find((c) => c.id === session.configId);
  const target = session.sshTarget;
  if (!target) return saved;
  return saved?.host === target.host && saved.port === target.port && saved.username === target.username
    ? saved
    : target;
}

/** 审批 / 提问交互所在会话的标签；没有 SSH 目标（本机交互、会话已断开）时显示「SSH 会话」。 */
export function formatInteractionSessionLabel(
  target: { username: string; host: string; port: number } | undefined,
  privacyMode: boolean,
): string {
  if (!target) return 'SSH 会话';
  if (target.port === 0) return privacyMode ? '本机 Linux' : `本机 · ${target.host}`;
  return formatConnLabel(target.username, target.host, target.port, privacyMode);
}

/** `name (host:port)` 形式，用于历史/列表副标题。name 保留。 */
export function formatNameWithAddress(
  name: string,
  host: string,
  port: number,
  privacyMode: boolean,
): string {
  return `${name} (${formatAddress(host, port, privacyMode)})`;
}
