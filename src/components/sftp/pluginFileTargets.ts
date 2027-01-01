import { useLayoutEffect, useRef } from 'react';
import type { HostOperation, PluginHost } from '@/lib/pluginHost';
import type { SftpFileEntry } from '@/lib/types';

export interface FileServiceSelection {
  checked?: ReadonlySet<string>;
  focused?: string | null;
  menu?: SftpFileEntry[];
}

/** 只允许用户从当前列出的单项中选择。多选绝不能猜测其中第一项。 */
export function selectedFileEntry(entries: SftpFileEntry[], selection?: FileServiceSelection) {
  if (!selection) return;
  const { checked, focused, menu } = selection;
  if (menu?.length) return menu.length === 1 && entries.includes(menu[0]) ? menu[0] : undefined;
  if (checked && checked.size > 1) return;
  const name = checked?.size === 1 ? checked.values().next().value : focused;
  if (name) return entries.find((entry) => entry.name === name);
}

/** 只在可信界面内部使用。插件既不能列候选，也不能指定文件路径或目标连接。 */
interface FileSource {
  host: PluginHost;
  label: string;
  sessionId: string;
  supports: (operation: HostOperation) => boolean;
}

const sources = new Set<FileSource>();
const listeners = new Set<() => void>();

export function fileServiceTargets(operation: HostOperation) {
  return [...sources].filter((item) => item.supports(operation) && !item.host.signal?.aborted);
}

export function watchFileServiceTargets(onChange: () => void) {
  listeners.add(onChange);
  return () => { listeners.delete(onChange); };
}

/** 一个文件面板提供当前位置和一个已选项。关闭、切目录、选择变化都立即撤回旧目标。 */
export function useFileServiceTarget(
  sessionId: string, host: PluginHost | undefined, path: string, kind: 'current' | 'folder' | 'file',
) {
  const latest = useRef(host);
  useLayoutEffect(() => { latest.current = host; });
  const key = host?.key;
  const signal = host?.signal;
  const operations = host && Object.keys(host.actions).join();
  useLayoutEffect(() => {
    const current = latest.current;
    if (!current || !signal || signal.aborted || !path || /[\p{Cc}\p{Bidi_Control}]/u.test(path)) return;
    const source: FileSource = {
      host: current, sessionId, label: (kind === 'current' ? '当前目录' : kind === 'folder' ? '文件夹' : '文件') + ' · ' + path,
      supports(operation) {
        if (operation === 'files.download' && kind !== 'file') return false;
        if (operation === 'files.rename' && kind === 'current') return false;
        return !!current.actions[operation];
      },
    };
    const remove = () => {
      if (sources.delete(source)) listeners.forEach((changed) => changed());
    };
    signal.addEventListener('abort', remove, { once: true });
    sources.add(source);
    listeners.forEach((changed) => changed());
    return () => {
      signal.removeEventListener('abort', remove);
      remove();
    };
  }, [key, signal, path, kind, sessionId, operations]);
}
