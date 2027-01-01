import { useState } from 'react';
import {
  ChevronRight,
  Folder,
  FolderCog,
  FolderOpen,
  Server,
  Smartphone,
  Terminal,
} from 'lucide-react';
import type { SftpFileEntry } from '@/lib/types';
import type { FileTransferPlan } from '@/lib/pluginFileServices';
import { isFilePeer, linuxShortcuts } from './filesUi';
import type { LinuxEnvironment } from '@/lib/tauri';
import { useConnectionStore } from '@/stores/connectionStore';
import { usePrivacyMode } from '@/hooks/usePrivacyMode';
import { useSessionStore } from '@/stores/sessionStore';
import { useLinuxStore } from '@/stores/linuxStore';
import { useMobileSessions } from './mobileSessions';
import { sessionTitle } from './sessionUi';
import MobileSheet from './ui/MobileSheet';
import MobileFileBrowser, { type FileLocation, type TransferSelection } from './MobileFileBrowser';
import MobileLinuxSharing from './MobileLinuxSharing';
import MobilePhoneFolders from './MobilePhoneFolders';
import { usePhoneFolders } from './usePhoneFolders';

export type { TransferSelection };
export interface PendingTransfer {
  sessionId: string;
  dir: string;
  download?: SftpFileEntry;
  plan?: FileTransferPlan;
  browse?: boolean;
}

const row =
  'pressable flex min-h-12 w-full items-center gap-3 px-4 py-3 text-left text-body text-fg active:bg-state-soft disabled:opacity-45';
const subtitle = 'px-4 pb-1 pt-3 text-caption font-medium text-fg-tertiary';

export default function MobileTransferPicker({
  request,
  environments,
  onClose,
  onPick,
  onSession,
  onNavigate,
}: {
  request: PendingTransfer;
  environments: LinuxEnvironment[];
  onClose: () => void;
  onPick: (selection?: TransferSelection) => void;
  onSession?: (id: string) => void;
  onNavigate: (path: string) => void;
}) {
  const { sessionId, browse, download, dir } = request;
  const [location, setLocation] = useState<FileLocation>();
  const [manage, setManage] = useState<'phone' | 'linux'>();
  const runtime = useLinuxStore((s) => s.runtime);
  const sessions = useSessionStore((s) => s.sessions);
  const connections = useConnectionStore((s) => s.connections);
  const privacyMode = usePrivacyMode();
  const tabs = useMobileSessions((s) => s.deck.tabs);
  const allowed = runtime?.state === 'ready';
  const { folders, error, refresh } = usePhoneFolders(allowed);
  const current = sessions[sessionId];
  const here = runtime?.environments?.find((env) => env.id === current?.linuxId);
  const peers = Object.values(sessions).filter((s) => isFilePeer(s, sessionId));
  const title = current && sessionTitle(current, connections, tabs[sessionId], privacyMode);
  const at = (name: string) => <span className="min-w-0 flex-1 truncate">{name}</span>;
  const chevron = <ChevronRight size={16} className="shrink-0 text-fg-tertiary" />;
  const selectSession = (id: string) => {
    onClose();
    onSession?.(id);
  };
  const phoneAvailable = folders.filter((f) => f.available);
  // 失联时「位置」只保留撤销授权入口，不把目录当作传输目标。
  const canManagePhone = allowed
    ? browse || error || folders.some((f) => !f.available)
    : browse && runtime?.hasPhoneFolders;
  const selectedPeerGone =
    location?.kind === 'peer' && !peers.some((s) => s.id === location.peer.peerId);
  const selectedEnvGone =
    location?.kind === 'linux' && !environments.some((env) => env.id === location.env.id);
  return (
    <>
      <MobileSheet
        open={!location && !manage}
        onClose={onClose}
        title={browse ? '文件位置' : download ? '复制到哪里' : '从哪里上传'}
      >
        <div className="pb-3">
          <p className="break-all px-4 pb-2 text-meta text-fg-secondary">
            {download
              ? `${title} · ${download.name}`
              : `${browse ? '当前' : '上传到'} ${title} · ${dir}`}
          </p>
          {browse && here && (
            <>
              {linuxShortcuts(here).map((item) => (
                <button
                  key={item.path}
                  type="button"
                  className={row}
                  onClick={() => {
                    onClose();
                    onNavigate(item.path);
                  }}
                >
                  <Folder size={18} className="text-indigo-400" />
                  {at(item.name)}
                  <span className="max-w-[50%] truncate text-caption text-fg-tertiary">
                    {item.path}
                  </span>
                </button>
              ))}
              {runtime?.capabilities?.some(
                (cap) => cap === 'sharedDocuments' || cap === 'phoneMount',
              ) && (
                <button type="button" className={row} onClick={() => setManage('linux')}>
                  <FolderCog size={18} className="text-indigo-400" />
                  {at('文件共享与挂载')}
                  {chevron}
                </button>
              )}
            </>
          )}
          {!browse && (
            <button type="button" className={row} onClick={() => onPick()}>
              <Smartphone size={19} className="text-sky-400" />
              {at('手机文件')}
              {chevron}
            </button>
          )}
          {allowed && (browse || phoneAvailable.length > 0) && (
            <p className={subtitle}>常用手机文件夹</p>
          )}
          {allowed &&
            phoneAvailable.map((folder) => (
              <button
                key={folder.id}
                type="button"
                className={row}
                disabled={!!download && !folder.writable}
                onClick={() => setLocation({ kind: 'phone', folder })}
              >
                <FolderOpen size={18} className="text-sky-400" />
                {at(folder.name)}
                {!folder.writable && <span className="text-caption text-fg-tertiary">只读</span>}
                {chevron}
              </button>
            ))}
          {allowed && error && (
            <p role="alert" className="px-4 text-meta text-red-400">
              {error}
            </p>
          )}
          {canManagePhone && (
            <button type="button" className={row} onClick={() => setManage('phone')}>
              <FolderCog size={18} className="text-sky-400" />
              {at(!allowed || folders.length ? '管理手机文件夹' : '添加手机文件夹')}
              {chevron}
            </button>
          )}
          {environments.length > 0 && <p className={subtitle}>本机 Linux</p>}
          {environments.map((env) => {
            const connected =
              browse &&
              onSession &&
              Object.values(sessions).find((s) => s.status === 'connected' && s.linuxId === env.id);
            return (
              <button
                key={env.id}
                type="button"
                className={row}
                onClick={() =>
                  connected ? selectSession(connected.id) : setLocation({ kind: 'linux', env })
                }
              >
                <Terminal size={19} className="text-indigo-400" />
                {at(env.name)}
                {env.phase !== 'running' && (
                  <span className="text-caption text-fg-tertiary">会启动环境</span>
                )}
                {chevron}
              </button>
            );
          })}
          {peers.length > 0 && <p className={subtitle}>已连接的服务器</p>}
          {peers.map((s) => {
            const name = sessionTitle(s, connections, tabs[s.id], privacyMode);
            return (
              <button
                key={s.id}
                className={row}
                type="button"
                onClick={() =>
                  browse && onSession
                    ? selectSession(s.id)
                    : setLocation({
                        kind: 'peer',
                        peer: { peerId: s.id, peerName: name },
                      })
                }
              >
                <Server size={18} className="text-emerald-400" />
                {at(name)}
                {chevron}
              </button>
            );
          })}
        </div>
      </MobileSheet>
      {manage === 'phone' && (
        <MobilePhoneFolders
          revokeOnly={!allowed}
          onClose={() => {
            setManage(undefined);
            void refresh();
          }}
        />
      )}
      {manage === 'linux' && current?.linuxId && (
        <MobileLinuxSharing id={current.linuxId} onClose={() => setManage(undefined)} />
      )}
      {location &&
        (selectedPeerGone || selectedEnvGone ? (
          <MobileSheet open title="位置不可用" onClose={() => setLocation(undefined)}>
            <p className="px-4 pb-4 text-body text-fg-secondary">
              原来的会话已断开或环境不可用，请返回重新选择。
            </p>
          </MobileSheet>
        ) : (
          <MobileFileBrowser
            location={location}
            sessionId={sessionId}
            onClose={() => setLocation(undefined)}
            onPick={onPick}
            {...(download
              ? { mode: 'save' as const, defaultName: request.plan?.name ?? download.name }
              : { mode: 'open' as const, copyTo: `${title} · ${dir}` })}
          />
        ))}
    </>
  );
}
