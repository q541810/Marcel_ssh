import { transferLocation, type TransferEndpoint } from '@/lib/transferStatus';
import { useCallback } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { enqueueTransfer, enqueueTransfers, createTransferId } from '@/stores/transferScheduler';
import type { TransferItem } from '@/stores/transferStore';
import { joinRemotePath } from '@/lib/sftpFileOpen';
import { useSettingsStore } from '@/stores/settingsStore';
import { withForegroundKeepAlive } from '@/lib/mobileBridge';

export type FolderUploadMode = 'folder' | 'flat';

export interface PickedFolder {
  localPath: string;
  folderName: string;
}

function fileUpload(
  sessionId: string,
  localPath: string,
  fileName: string,
  remotePath: string,
  endpoint?: TransferEndpoint,
): TransferItem {
  return {
    id: createTransferId(),
    kind: 'upload',
    sessionId,
    fileName,
    localPath,
    ...transferLocation(endpoint),
    remotePath,
    written: 0,
    total: 0,
    statusText: '排队中',
    createdAt: Date.now(),
  };
}

export function useSftpUpload(sessionId: string, remotePath: string) {
  const keepAliveEnabled = useSettingsStore(
    (s) => s.settings.mobileBackgroundSettings.keepAliveEnabled,
  );
  const uploadFile = useCallback(
    (
      localPath: string,
      fileName: string,
      targetPath: string,
      onFinished?: () => void,
      endpoint?: TransferEndpoint,
    ) => {
      enqueueTransfer(fileUpload(sessionId, localPath, fileName, targetPath, endpoint), onFinished);
    },
    [sessionId],
  );

  const uploadFiles = useCallback(
    (paths: string[], destDir: string, onFinished?: () => void) => {
      const batch = paths.map((localPath) => {
        const fileName = localPath.split(/[/\\]/).pop() || 'upload';
        return fileUpload(sessionId, localPath, fileName, joinRemotePath(destDir, fileName));
      });
      enqueueTransfers(batch, onFinished);
    },
    [sessionId],
  );

  const pickFolder = useCallback(async (): Promise<PickedFolder | null> => {
    const folderPath = await withForegroundKeepAlive(keepAliveEnabled, () =>
      open({
        directory: true,
        title: '选择文件夹',
      }),
    );
    if (!folderPath) return null;

    const path = Array.isArray(folderPath) ? folderPath[0] : folderPath;
    const folderName = path.split(/[/\\]/).pop() || 'upload';
    return { localPath: path, folderName };
  }, [keepAliveEnabled]);

  const uploadFolder = useCallback(
    (
      localPath: string,
      folderName: string,
      mode: FolderUploadMode,
      onFinished?: () => void,
      /** 目标目录；缺省 = hook 创建时的 remotePath（目录树上传到别的目录时传入）。 */
      destDir: string = remotePath,
    ) => {
      const flat = mode === 'flat';
      const targetPath = flat
        ? destDir
        : destDir === '/'
          ? `/${folderName}`
          : `${destDir}/${folderName}`;

      enqueueTransfer(
        {
          id: createTransferId(),
          kind: 'folder-upload',
          sessionId,
          fileName: folderName,
          localPath,
          remotePath: targetPath,
          flat,
          written: 0,
          total: 0,
          statusText: '排队中',
          createdAt: Date.now(),
        },
        onFinished,
      );
    },
    [sessionId, remotePath],
  );

  return { uploadFile, uploadFiles, pickFolder, uploadFolder };
}
