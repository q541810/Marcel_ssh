import { useEffect, useState } from 'react';
import { Folder, FolderPlus, MinusCircle } from 'lucide-react';
import { getErrorMessage } from '@/lib/errors';
import { withForegroundKeepAlive } from '@/lib/mobileBridge';
import { phoneFolders, type PhoneFolder } from '@/lib/tauri';
import { useSettingsStore } from '@/stores/settingsStore';
import MobileSheet from './ui/MobileSheet';

import { usePhoneFolders } from './usePhoneFolders';

const row =
  'pressable flex min-h-12 w-full items-center gap-3 rounded-xl px-3 py-2.5 text-left text-body active:bg-state-soft disabled:opacity-50';

export default function MobilePhoneFolders({
  onClose,
  revokeOnly = false,
}: {
  onClose: () => void;
  revokeOnly?: boolean;
}) {
  const { folders, error, refresh } = usePhoneFolders(true);
  const keepAlive = useSettingsStore((s) => s.settings.mobileBackgroundSettings.keepAliveEnabled);
  const [remove, setRemove] = useState<PhoneFolder>();
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [issue, setIssue] = useState('');
  const [message, setMessage] = useState('');
  useEffect(() => {
    if (revokeOnly) setAdding(false);
  }, [revokeOnly]);

  async function change(request: { op: 'add'; writable: boolean } | { op: 'forget'; id: string }) {
    if (busy || (request.op === 'add' && revokeOnly)) return;
    setIssue('');
    setMessage('');
    setAdding(false);
    setRemove(undefined);
    setBusy(true);
    try {
      if (request.op === 'add') {
        const result = await withForegroundKeepAlive(keepAlive, () => phoneFolders(request));
        if ('cancelled' in result) return;
        const folder = result.folder;
        setMessage(
          !folder.available
            ? '文件夹暂时不可用，请重新授权'
            : request.writable && !folder.writable
              ? '这个位置只允许读取，已按只读添加'
              : `已添加「${folder.name}」`,
        );
      } else {
        await phoneFolders(request);
        setMessage('已移除授权，手机里的文件仍然保留');
      }
      refresh();
    } catch (err) {
      setIssue(getErrorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <MobileSheet open title="常用手机文件夹" onClose={onClose} dismissible={!busy}>
        <div className="px-3 pb-4">
          <p className="px-1 pb-2 text-meta leading-relaxed text-fg-secondary">
            {revokeOnly
              ? '组件已不可用，仍可移除手机文件夹授权。'
              : '在文件页和传输时快速访问。只有 Marcel SSH 获得授权，Debian 不能直接访问这些目录。Agent 仍需你选择具体文件。'}
          </p>
          {folders.map((folder) => (
            <div
              key={folder.id}
              className="flex items-center gap-3 border-b border-edge-subtle px-1 py-3"
            >
              <Folder size={18} className="shrink-0 text-indigo-400" />
              <div className="min-w-0 flex-1">
                <div className="break-all text-body text-fg">{folder.name}</div>
                <div className="text-caption text-fg-tertiary">
                  {!folder.available
                    ? '无法访问，请移除后重新添加'
                    : folder.writable
                      ? '可读写'
                      : '只读'}
                </div>
              </div>
              <button
                className="hit-area pressable flex h-8 w-8 items-center justify-center text-red-400"
                disabled={busy}
                onClick={() => setRemove(folder)}
                aria-label={`移除 ${folder.name}`}
              >
                <MinusCircle size={18} />
              </button>
            </div>
          ))}
          {revokeOnly && !folders.length && !error && (
            <p className="px-1 py-3 text-meta text-fg-tertiary">没有已授权的文件夹</p>
          )}
          {!revokeOnly && (
            <button
              className={`${row} text-indigo-400`}
              disabled={busy}
              onClick={() => setAdding(true)}
            >
              <FolderPlus size={18} />
              添加手机文件夹
            </button>
          )}
          {issue || error ? (
            <p role="alert" className="px-1 py-2 text-meta text-red-400">
              {issue || error}
            </p>
          ) : (
            message && (
              <p role="status" className="px-1 py-2 text-meta text-fg-secondary">
                {message}
              </p>
            )
          )}
        </div>
      </MobileSheet>
      <MobileSheet open={adding} title="允许 Marcel SSH 做什么" onClose={() => setAdding(false)}>
        <div className="px-3 pb-4">
          <button className={row} onClick={() => void change({ op: 'add', writable: false })}>
            只读取和上传文件
          </button>
          <button className={row} onClick={() => void change({ op: 'add', writable: true })}>
            读取并保存文件
          </button>
          <p className="px-3 pt-2 text-meta text-fg-tertiary">
            下一步在系统里选择文件夹。再次选择同一个目录可以更新权限。
          </p>
        </div>
      </MobileSheet>
      <MobileSheet open={!!remove} title="移除文件夹授权？" onClose={() => setRemove(undefined)}>
        <div className="space-y-3 px-4 pb-4">
          <p className="break-all text-body text-fg-secondary">
            将停止访问「{remove?.name}」，不删除手机文件。等待中的传输可能失败。
          </p>
          <button
            className={`${row} justify-center bg-red-500/10 text-red-400`}
            onClick={() => remove && void change({ op: 'forget', id: remove.id })}
          >
            移除授权
          </button>
        </div>
      </MobileSheet>
    </>
  );
}
