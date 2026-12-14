import { transferLocation, type TransferEndpoint } from '@/lib/transferStatus';
import { useCallback } from 'react';
import { save } from '@tauri-apps/plugin-dialog';
import type { SftpFileEntry } from '@/lib/types';
import { enqueueTransfer, createTransferId } from '@/stores/transferScheduler';
import { useSettingsStore } from '@/stores/settingsStore';
import { withForegroundKeepAlive } from '@/lib/mobileBridge';

export function useSftpDownload(sessionId: string) {
  const keepAliveEnabled = useSettingsStore(
    (s) => s.settings.mobileBackgroundSettings.keepAliveEnabled,
  );
  const startDownload = useCallback(
    async (entry: SftpFileEntry, remotePath: string, onFinished?: () => void, endpoint?: TransferEndpoint & { path: string; name?: string }) => {
      const savePath = endpoint?.path ?? await withForegroundKeepAlive(keepAliveEnabled, () =>
        save({
          defaultPath: entry.name,
          title: '保存文件',
        }),
      );
      if (!savePath) return;

      enqueueTransfer(
        {
          id: createTransferId(),
          kind: 'download',
          sessionId,
          fileName: endpoint?.name ?? entry.name,
          localPath: savePath,
          ...transferLocation(endpoint),
          remotePath,
          written: 0,
          total: entry.size,
          statusText: '排队中',
          createdAt: Date.now(),
        },
        onFinished,
      );
    },
    [sessionId, keepAliveEnabled],
  );

  return { startDownload };
}
