import { useEffect, useRef, useState } from 'react';
import Button from '@/components/ui/Button';
import { getErrorMessage } from '@/lib/errors';
import {
  choosePlugin, grantedImporters, importerFileTypes, inspectPlugin,
  type InstalledPlugin, type PluginImporter, type PluginImportTarget, type PluginPreview,
} from '@/lib/localPlugins';
import type { PluginControls } from './PluginDialog';
import { usePluginRequest } from './usePluginRequest';

interface Props extends Pick<PluginControls, 'Sheet'> {
  plugin: InstalledPlugin;
  platform: string;
  keepAlive: boolean;
  open: boolean;
  onClose: () => void;
  onConflict: (message: string) => void;
  onReplace: (path: string, preview: PluginPreview, importer: PluginImportTarget) => void;
}

/** 一次只把用户本次手选的包交给明确选中的格式。转换完回到普通安装确认页。 */
export function PluginImportDialog({
  plugin, platform, keepAlive, open, Sheet, onClose, onConflict, onReplace,
}: Props) {
  const { manifest, revision } = plugin;
  const formats = grantedImporters(plugin);
  const lifetime = useRef<AbortController | null>(null);
  const [picking, setPicking] = useState('');
  const [error, setError] = useState('');
  const request = usePluginRequest(onConflict, open);
  const mobile = platform === 'android' || platform === 'ios';

  useEffect(() => {
    if (!open) return;
    const token = new AbortController();
    lifetime.current = token;
    return () => token.abort();
  }, [open]);

  async function pick(format: PluginImporter) {
    const token = lifetime.current;
    if (!token || token.signal.aborted) return;
    request.clear();
    setError('');
    setPicking(format.id);
    const importer = { id: manifest.id, revision, format: format.id };
    try {
      const path = await choosePlugin(mobile, keepAlive, format);
      if (!path || token.signal.aborted) return;
      void request.run(
        (id) => inspectPlugin(path, id, importer),
        (preview) => onReplace(path, preview, importer),
      );
    } catch (err) {
      if (!token.signal.aborted) setError(getErrorMessage(err));
    } finally {
      if (!token.signal.aborted) setPicking('');
    }
  }

  return (
    <Sheet open={open} title="兼容导入" onClose={onClose} dismissible={!request.busy}>
      <div className="space-y-3 px-4 pb-4 wrap-anywhere">
        <header className="space-y-1">
          <h3 className="text-title text-fg"><bdi>{manifest.name}</bdi></h3>
          <p className="text-meta text-fg-secondary"><bdi>{manifest.id}</bdi> · {manifest.version}</p>
        </header>
        <p className="text-body text-fg">
          此插件会在本机离线读取并转换所选文件。请选择来源可信的插件包，不要选择含密钥的文件。
        </p>
        <p className="text-meta text-fg-secondary">转换完成后可先检查兼容范围和权限，确认后才会安装。</p>
        {(error || request.feedback) && (
          <p role={error || request.feedback?.error ? 'alert' : 'status'}
            className={error || request.feedback?.error ? 'text-meta text-red-500' : 'text-meta text-fg-secondary'}>
            {error || request.feedback?.message}
          </p>
        )}
        {request.busy ? (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p role="status" className="text-meta text-fg-secondary">正在转换并检查插件包…</p>
            <Button className="hit-area" variant="secondary" disabled={request.cancelling} onClick={request.cancel}>
              {request.cancelling ? '正在取消…' : '取消转换'}
            </Button>
          </div>
        ) : (
          <ul className="divide-y divide-edge-subtle">
            {formats.map((format) => (
              <li key={format.id} className="flex flex-wrap items-center justify-between gap-3 py-3">
                <div className="min-w-0 flex-1 basis-32">
                  <p className="text-body font-medium text-fg"><bdi>{format.name}</bdi> · <bdi>{format.id}</bdi></p>
                  <p className="text-meta text-fg-secondary">{importerFileTypes(format)}</p>
                </div>
                <Button
                  className="hit-area" size={mobile ? 'sm' : 'md'}
                  aria-label={`选择文件并转换 · ${format.name} · ${format.id}`}
                  loading={picking === format.id} disabled={!open || !!picking}
                  onClick={() => void pick(format)}
                >
                  选择文件并转换
                </Button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </Sheet>
  );
}
