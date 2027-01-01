import { useLayoutEffect, useRef, useState } from 'react';
import type { useSftpDownload } from '@/hooks/useSftpDownload';
import type { useSftpUpload } from '@/hooks/useSftpUpload';
import type { HostOperation, HostRequest, PluginHost } from '@/lib/pluginHost';
import { formatSessionAddress } from '@/lib/privacy';
import { isDialogCancelled } from '@/lib/sftp-helpers';
import { canOpenEntry, decideOpen, joinRemotePath } from '@/lib/sftpFileOpen';
import type { SftpFileEntry } from '@/lib/types';
import { useSessionStore } from '@/stores/sessionStore';
import { useSettingsStore } from '@/stores/settingsStore';
import { filePluginInfo, parentDir, targetFromTreePath, type FileTarget } from './fileActionModel';
import { selectedFileEntry, useFileServiceTarget, type FileServiceSelection } from './pluginFileTargets';
import { remoteFileHost, remoteFileOperation } from './pluginRemote';
import { selectUploadFile } from './selectUploadFile';

type OpenFile = { path: string; name: string; size: number };

interface Options {
  sessionId: string;
  currentPath: string;
  loadedPath: string | null;
  entries: SftpFileEntry[];
  serviceSelection?: FileServiceSelection;
  visible?: boolean;
  keepAliveEnabled?: boolean;
  previewFile: OpenFile | null;
  editorOpen: boolean;
  openFile: (file: OpenFile) => void;
  uploadFile: ReturnType<typeof useSftpUpload>['uploadFile'];
  startDownload: ReturnType<typeof useSftpDownload>['startDownload'];
  onUploaded?: (dir: string) => void;
  onRenamed?: (target: FileTarget, newName: string) => void;
  updatePreview: (file: OpenFile) => void;
}

interface Selection extends FileTarget {
  entry?: SftpFileEntry;
  preview?: OpenFile;
}

/** 授权只能用于点开入口时选中的条目。菜单在打开插件页面时就会卸载，
 * 所以由文件浏览器持有作用域，换目录、切会话、隐藏或关闭时立即作废。 */
export function useSftpPluginHost(options: Options) {
  const { sessionId, currentPath, visible = true, previewFile, keepAliveEnabled,
    uploadFile, startDownload } = options;
  // 手机的「位置」可以浏览另一个文件会话，不能拿终端页的 activeSessionId 替代它。
  const session = useSessionStore((state) => state.sessions[sessionId]);
  const connected = session?.status === 'connected';
  const epoch = session?.connectionEpoch;
  const started = session?.createdAt;
  const latest = useRef(options);
  useLayoutEffect(() => { latest.current = options; });
  const [signal, setSignal] = useState<AbortSignal>();
  useLayoutEffect(() => {
    if (!visible || !connected) return;
    const controller = new AbortController();
    setSignal(controller.signal);
    return () => controller.abort();
  }, [sessionId, currentPath, visible, connected, epoch, started]);

  // 图片里也能另开插件窗口。点关闭就结束这张图片的操作，不能等退出动画播完。
  const [picture, setPicture] = useState<AbortController>();
  useLayoutEffect(() => {
    if (!previewFile || !signal || signal.aborted) return;
    const controller = new AbortController();
    setPicture(controller);
    return () => controller.abort();
  }, [previewFile, signal]);

  function host(file: Selection): PluginHost | undefined {
    if (!visible || !connected || !signal || signal.aborted) return;
    const { name, size, path, isDir, entry, preview } = file;
    const lifetime = preview ? picture?.signal : signal;
    if (!lifetime) return;
    const folder = isDir ? path : preview && path !== joinRemotePath(currentPath, name)
      ? parentDir(path) : currentPath;
    const fileName = name.replace(/[\p{Cc}\p{Cf}]/gu, '·');
    const metadata = () => JSON.stringify({ name, ...filePluginInfo(name, isDir, size).context });
    let renamed = false;
    const sameSession = () => {
      const active = useSessionStore.getState().sessions[sessionId];
      return latest.current.sessionId === sessionId && active?.id === sessionId &&
        active.status === 'connected' && active.connectionEpoch === epoch &&
        active.createdAt === started && active.linuxId === session.linuxId;
    };
    const check = (checkEntry = true) => {
      const now = latest.current;
      if (signal.aborted || lifetime.aborted || now.visible === false || !sameSession() ||
          now.currentPath !== currentPath || (preview && now.previewFile !== preview)) {
        throw new Error('文件位置已变化，请从文件管理器重新打开插件');
      }
      // 手机切换目录时会短暂保留上一份列表。不能将旧条目拼在新目录下。
      const sameEntry = !checkEntry || !entry || (now.loadedPath === currentPath && now.entries.some((item) =>
        item.name === name && item.size === size && item.is_dir === isDir &&
        item.is_file === entry.is_file && item.is_symlink === entry.is_symlink));
      if (renamed || !sameEntry) {
        throw new Error('所选项目已变化，请刷新文件列表并重新选择');
      }
      if (!(isDir && path === '/' && name === '/') &&
          (!name || name === '.' || name === '..' || /[/\\]/.test(name) || name.includes('\0'))) {
        throw new Error('文件名无效，请重新选择');
      }
    };
    const typeBits = entry ? entry.mode & 0o170000 : 0;
    const special = entry && (entry.is_symlink || (!isDir && !entry.is_file) ||
      (typeBits !== 0 && typeBits !== (isDir ? 0o040000 : 0o100000)));
    const remote = special ? undefined :
      remoteFileHost(session, file, check, (operation, newName) => {
        const now = latest.current;
        if (operation === 'files.mkdir') {
          now.onUploaded?.(path);
          return;
        }
        renamed = true;
        if (now.onRenamed) now.onRenamed(file, newName);
        else now.onUploaded?.(parentDir(path));
        if (preview) now.updatePreview({
          ...preview, name: newName, path: joinRemotePath(parentDir(path), newName),
        });
      });
    const ready = (request: HostRequest) => {
      if (request.input) throw new Error('文件操作只使用当前选择，不接受额外参数');
      if (request.signal.aborted) throw new Error('操作已取消');
      check();
    };
    const regularFile = () => {
      if (isDir || size === undefined || (entry && !canOpenEntry(entry))) {
        throw new Error('请选择普通文件');
      }
      return { name, size, path };
    };
    const guard = (operation: HostOperation) => {
      if (!operation.startsWith('files.')) return;
      check();
      if (remoteFileOperation(operation) && !remote?.actions[operation]) {
        throw new Error('请从远程 SSH 会话选择普通文件或文件夹');
      }
      if (operation === 'files.preview' || operation === 'files.download') {
        const target = regularFile();
        if (operation === 'files.preview') {
          const decision = decideOpen(name, target.size);
          if (decision.kind === 'refuse') throw new Error(decision.message);
        }
      }
    };
    const verify = async (request: HostRequest) => {
      await request.verify();
      ready(request);
    };

    return {
      // 身份只供宿主区分同名、同大小的文件，不进入模板和操作参数。
      key: JSON.stringify([sessionId, path, isDir, size, !!preview]),
      signal: lifetime, scopeId: sessionId,
      target: (operation) => {
        if (remoteFileOperation(operation)) return (isDir ? '文件夹「' : '文件「') + path + '」';
        const address = formatSessionAddress(session, useSettingsStore.getState().settings.privacyMode ?? false);
        const target = operation === 'files.upload'
          ? (isDir ? '上传到文件夹「' + fileName + '」' : '上传到「' + fileName + '」所在目录')
          : fileName;
        return address + ' · ' + target;
      },
      guard: (operation) => { guard(operation); return () => guard(operation); },
      preview: (operation) => operation === 'files.selection' ? metadata() : undefined,
      prepare: remote?.prepare,
      actions: {
        ...remote?.actions,
        'files.selection': (request) => {
          ready(request);
          return metadata();
        },
        'files.preview': (request) => {
          ready(request);
          const target = regularFile();
          if (preview) return '图片已在预览中';
          if (latest.current.editorOpen || latest.current.previewFile) {
            throw new Error('请先关闭正在查看的文件');
          }
          const decision = decideOpen(name, target.size);
          if (decision.kind === 'refuse') throw new Error(decision.message);
          latest.current.openFile(target);
          return decision.kind === 'editor' ? '已在编辑器打开' : '已打开图片预览';
        },
        'files.upload': async (request) => {
          ready(request);
          const picked = await selectUploadFile(keepAliveEnabled).catch((error) => {
            if (!isDialogCancelled(error)) throw error;
          });
          if (!picked) return '已取消上传';
          await verify(request);
          const { localPath, fileName } = picked;
          uploadFile(localPath, fileName, joinRemotePath(folder, fileName), () => {
            // 上传排队后用户可能已进入目标目录。只刷新同一代连接。
            if (sameSession() && (!signal.aborted || (currentPath !== folder && latest.current.currentPath === folder))) {
              latest.current.onUploaded?.(folder);
            }
          });
          return '上传已加入传输中心';
        },
        'files.download': async (request) => {
          ready(request);
          const target = regularFile();
          const queued = await startDownload(target, path, undefined, undefined,
            () => verify(request)).catch((error) => {
              if (!isDialogCancelled(error)) throw error;
              return false;
            });
          return queued ? '下载已加入传输中心' : '已取消下载';
        },
      },
    };
  }

  const forEntry = (entry: SftpFileEntry) => host({
    entry, path: joinRemotePath(currentPath, entry.name),
    name: entry.name, size: entry.size, isDir: entry.is_dir,
  });
  const forPreview = previewFile ? host({ ...previewFile, isDir: false, preview: previewFile }) : undefined;
  const ready = options.loadedPath === currentPath && visible && connected && !!options.serviceSelection;
  const selected = ready ? selectedFileEntry(options.entries, options.serviceSelection) : undefined;
  useFileServiceTarget(sessionId, ready ? host(targetFromTreePath(currentPath)) : undefined, currentPath, 'current');
  useFileServiceTarget(sessionId,
    ready && previewFile ? forPreview : selected ? forEntry(selected) : undefined,
    previewFile?.path ?? (selected ? joinRemotePath(currentPath, selected.name) : ''),
    !previewFile && selected?.is_dir ? 'folder' : 'file');

  return {
    forEntry,
    forFolder: (folder: FileTarget) => host({ ...folder }),
    forPreview,
    closePreview: () => picture?.abort(),
  };
}
