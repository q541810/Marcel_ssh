import { open } from '@tauri-apps/plugin-dialog';
import { withForegroundKeepAlive } from '@/lib/mobileBridge';
import { isContentUri, sftpLocalFileName } from '@/lib/tauri';

/** 桌面和手机都只接收宿主文件选择器的结果。Android 文档 URI 不包含可靠的文件名。 */
export async function selectUploadFile(
  keepAliveEnabled?: boolean,
  selected?: { path: string; name: string },
) {
  const choose = () => open({ multiple: false, title: '选择文件' });
  const paths = selected?.path ?? await (keepAliveEnabled === undefined
    ? choose()
    : withForegroundKeepAlive(keepAliveEnabled, choose));
  const localPath = Array.isArray(paths) ? paths[0] : paths;
  if (!localPath) return;
  const fileName = selected?.name ?? (keepAliveEnabled !== undefined && isContentUri(localPath)
    ? await sftpLocalFileName(localPath)
    : localPath.split(/[/\\]/).pop() || 'upload');
  if (!fileName || /[/\\]/.test(fileName) || fileName.includes('\0') ||
      fileName === '.' || fileName === '..') {
    throw new Error('文件名包含无效字符，请重命名后再试');
  }
  return { localPath, fileName };
}
