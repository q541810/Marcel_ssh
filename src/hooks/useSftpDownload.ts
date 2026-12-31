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
    async (
      entry: Pick<SftpFileEntry, 'name' | 'size'>,
      remotePath: string,
      onFinished?: () => void,
      endpoint?: TransferEndpoint & { path: string; name?: string },
      beforeQueue?: () => Promise<void>,
    ) => {
      const savePath = endpoint?.path ?? await withForegroundKeepAlive(keepAliveEnabled, () =>
        save({
          defaultPath: entry.name,
          title: '下载',
        }),
      );
      if (!savePath) return false;
      // 系统选择器可能停留很久。入队之前让发起方复核原目标与本次授权。
      if (beforeQueue) await beforeQueue();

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
      return true;
    },
    [sessionId, keepAliveEnabled],
  );

  return { startDownload };
}
