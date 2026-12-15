import { linuxControl } from '@/lib/tauri';
import { joinRemotePath } from '@/lib/sftpFileOpen';

/** 用浏览位置的环境和路径，即使终端仍在另一台服务器。只有原生组件接触临时授权。 */
export async function openLinuxFile(id: string, dir: string, name: string) {
  const runtime = await linuxControl({ action: 'viewFile', id, path: joinRemotePath(dir, name) });
  if (runtime.state !== 'ready') throw new Error(runtime.issue ?? '请检查本机 Linux 组件后重试');
}
