import { useState } from 'react';
import { selectUploadFile } from '@/components/sftp/selectUploadFile';
import { useFileServiceReview } from '@/components/sftp/useFileServiceReview';
import { useSftpDownload } from '@/hooks/useSftpDownload';
import { useSftpUpload } from '@/hooks/useSftpUpload';
import { getErrorMessage, isDialogCancelled } from '@/lib/sftp-helpers';
import { joinRemotePath } from '@/lib/sftpFileOpen';
import type { SftpFileEntry } from '@/lib/types';
import type { PendingTransfer, TransferSelection } from './MobileTransferPicker';

/** 下载先核对建议文件名，再打开系统保存框或手机位置选择器。上传只在选到
 * 文件后分享名称。无论选择器打开多久，都不能改动发起传输的会话和原路径。 */
export function useMobileFileTransfer(
  sessionId: string,
  currentPath: string,
  visible: boolean,
  keepAliveEnabled: boolean,
  setError: (error: string) => void,
) {
  const [pick, setPick] = useState<PendingTransfer>();
  const { uploadFile } = useSftpUpload(sessionId, currentPath);
  const { startDownload } = useSftpDownload(sessionId);
  const service = useFileServiceReview(sessionId, currentPath, true, visible);
  const runTransfer = async (request: PendingTransfer, selection?: TransferSelection) => {
    setPick(undefined);
    if (!sessionId || request.sessionId !== sessionId) return;
    const { dir, download, plan } = request;
    try {
      if (download) {
        if (!plan) throw new Error('请重新选择要下载的文件');
        await startDownload(
          { ...download, name: plan.name }, joinRemotePath(dir, download.name),
          undefined, selection, plan.verify,
        );
        return;
      }
      const picked = await selectUploadFile(keepAliveEnabled, selection);
      if (!picked) return;
      const upload = await service.transfer('upload', picked.fileName, dir);
      if (!upload) return;
      uploadFile(picked.localPath, upload.name, joinRemotePath(dir, upload.name), undefined, selection);
    } catch (err) {
      if (!isDialogCancelled(err)) {
        setError(`${download ? '下载' : '上传'}失败：${getErrorMessage(err)}`);
      }
    }
  };
  const choose = async (usePicker: boolean, download?: SftpFileEntry) => {
    try {
      const plan = download ? await service.transfer('download', download.name) : undefined;
      if (download && !plan) return;
      const request = { sessionId, dir: currentPath, download, plan };
      if (usePicker) setPick(request);
      else await runTransfer(request);
    } catch (err) {
      setError(getErrorMessage(err));
    }
  };
  return { pick, setPick, choose, uploadFile, startDownload, runTransfer, review: service.review };
}
