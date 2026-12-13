import { useEffect, useState } from 'react';
import {
  ArrowUp,
  Check,
  ChevronRight,
  Eye,
  EyeOff,
  Folder,
  Loader2,
  Smartphone,
  Terminal,
} from 'lucide-react';
import type { SftpFileEntry } from '@/lib/types';
import type { LinuxEndpoint } from '@/lib/transferStatus';
import { sftpListDir, type LinuxEnvironment } from '@/lib/tauri';
import { getErrorMessage } from '@/lib/errors';
import { formatSize } from '@/lib/sftp-helpers';
import { joinRemotePath, parentPath } from './filesUi';
import MobileSheet from './ui/MobileSheet';
import MobilePathBar from './MobilePathBar';
import FileEntryIcon from './FileEntryIcon';

export interface LinuxSelection extends LinuxEndpoint {
  path: string;
  name: string;
}
export interface PendingTransfer {
  dir: string;
  download?: SftpFileEntry;
}

export default function MobileTransferPicker({
  request,
  sessionId,
  environments,
  onClose,
  onPick,
}: {
  request: PendingTransfer;
  sessionId: string;
  environments: LinuxEnvironment[];
  onClose: () => void;
  onPick: (selection?: LinuxSelection) => void;
}) {
  const [env, setEnv] = useState<LinuxEnvironment>();
  const [directory, setDirectory] = useState('/root');
  const [entries, setEntries] = useState<SftpFileEntry[]>();
  const [error, setError] = useState('');
  const [showHidden, setShowHidden] = useState(false);
  const [name, setName] = useState(request.download?.name ?? '');
  const [reload, setReload] = useState(0);
  const saving = !!request.download;
  const choose = (host: LinuxEnvironment) => {
    setDirectory('/root');
    setEnv(host);
    setEntries(undefined);
  };
  useEffect(() => {
    if (!env) return;
    let stale = false;
    setError('');
    setEntries(undefined);
    void sftpListDir(sessionId, directory, env.id)
      .then((items) => {
        if (stale) return;
        const sorted = items
          .filter((e) => e.name !== '.' && e.name !== '..' && (e.is_dir || e.is_file))
          .sort(
            (a, b) =>
              Number(b.is_dir) - Number(a.is_dir) ||
              a.name.localeCompare(b.name, 'zh', { numeric: true }),
          );
        setEntries(sorted);
      })
      .catch((e) => {
        if (!stale) setError(getErrorMessage(e));
      });
    return () => {
      stale = true;
    };
  }, [env, directory, sessionId, reload]);
  const select = (fileName: string) => {
    if (!env) return;
    onPick({
      linuxId: env.id,
      linuxName: env.name,
      path: joinRemotePath(directory, fileName),
      name: fileName,
    });
  };
  const conflict = entries?.some((item) => item.name === name);
  const invalid =
    !name.trim() || name.includes('/') || name.includes('\\') || name === '.' || name === '..';
  const itemClass =
    'pressable flex w-full items-center gap-3 px-4 py-3 text-left text-body text-fg active:bg-state-soft';
  return (
    <>
      <MobileSheet open={!env} onClose={onClose} title={saving ? '下载到哪里' : '从哪里上传'}>
        <div className="pb-3">
          <p className="truncate px-4 pb-2 text-meta text-fg-tertiary">
            {saving ? request.download?.name : `上传到 ${request.dir}`}
          </p>
          <button type="button" className={itemClass} onClick={() => onPick()}>
            <Smartphone size={19} className="text-sky-400" />
            <span className="flex-1">手机文件</span>
            <ChevronRight size={16} className="text-fg-tertiary" />
          </button>
          {environments.map((e) => (
            <button key={e.id} type="button" className={itemClass} onClick={() => choose(e)}>
              <Terminal size={19} className="text-indigo-400" />
              <span className="min-w-0 flex-1 truncate">{e.name}</span>
              <span className="text-caption text-fg-tertiary">本机 Linux</span>
              <ChevronRight size={16} className="text-fg-tertiary" />
            </button>
          ))}
        </div>
      </MobileSheet>
      <MobileSheet
        open={!!env}
        onClose={() => setEnv(undefined)}
        title={env?.name}
        footer={
          saving && (
            <div className="space-y-2">
              <input
                className="w-full rounded-xl border border-edge bg-surface-sunken px-3 py-2.5 text-body text-fg"
                value={name}
                aria-label="保存为"
                onChange={(e) => setName(e.target.value)}
                spellCheck={false}
              />
              {conflict && <p className="text-caption text-amber-400">已有同名文件，请改个名字</p>}
              <button
                type="button"
                disabled={!entries || invalid || conflict}
                onClick={() => select(name)}
                className="pressable flex w-full items-center justify-center gap-1 rounded-xl bg-indigo-600 py-3 text-body font-medium text-white disabled:opacity-40"
              >
                <Check size={17} />
                保存到这里
              </button>
            </div>
          )
        }
      >
        <div className="min-h-52 pb-3">
          <div className="flex items-center gap-2 px-3 pb-2">
            <button
              type="button"
              className="hit-area p-2 disabled:opacity-35"
              aria-label="上级目录"
              disabled={directory === '/'}
              onClick={() => setDirectory(parentPath(directory))}
            >
              <ArrowUp size={17} />
            </button>
            <MobilePathBar currentPath={directory} onNavigate={setDirectory} />
            <button
              type="button"
              className="hit-area p-2 text-fg-secondary"
              aria-label={showHidden ? '隐藏点文件' : '显示点文件'}
              onClick={() => setShowHidden(!showHidden)}
            >
              {showHidden ? <EyeOff size={17} /> : <Eye size={17} />}
            </button>
          </div>
          {error ? (
            <div role="alert" className="p-4 text-meta text-red-400">
              {error}
              <button
                type="button"
                className="ml-2 text-indigo-400"
                onClick={() => setReload((n) => n + 1)}
              >
                重试
              </button>
            </div>
          ) : !entries ? (
            <Loader2 className="mx-auto my-8 animate-spin text-indigo-400" aria-label="读取中" />
          ) : (
            <>
              {entries.every((e) => !showHidden && e.name.startsWith('.')) && (
                <div className="p-4 text-center text-meta text-fg-tertiary">空目录</div>
              )}
              {entries
                .filter((e) => showHidden || !e.name.startsWith('.'))
                .map((e) => (
                  <button
                    type="button"
                    className={`${itemClass} disabled:opacity-45`}
                    key={e.name}
                    disabled={saving && !e.is_dir}
                    onClick={() =>
                      e.is_dir ? setDirectory(joinRemotePath(directory, e.name)) : select(e.name)
                    }
                  >
                    {e.is_dir ? (
                      <Folder size={18} className="shrink-0 text-indigo-400" />
                    ) : (
                      <FileEntryIcon entry={e} />
                    )}
                    <span className="min-w-0 flex-1 break-all">{e.name}</span>
                    {e.is_dir ? (
                      <ChevronRight size={15} className="shrink-0 text-fg-tertiary" />
                    ) : (
                      <span className="text-caption text-fg-tertiary">{formatSize(e.size)}</span>
                    )}
                  </button>
                ))}
            </>
          )}
        </div>
      </MobileSheet>
    </>
  );
}
