import { useCallback, useEffect, useRef, useState } from 'react';
import type { InstalledPlugin } from '@/lib/localPlugins';
import {
  applyPluginCatalog, discardPluginCatalog, previewPluginCatalog, type CatalogPreview,
} from '@/lib/pluginCatalog';
import type { usePluginRequest } from './usePluginRequest';

/** 预览令牌只属于当前管理弹层。切换页面时，连尚未交给 React 的迟到结果也要释放。 */
export function usePluginCatalog(open: boolean, request: ReturnType<typeof usePluginRequest>) {
  const [reset, setReset] = useState(false);
  const [preview, setPreview] = useState<CatalogPreview | null>(null);
  const token = useRef<string | null>(null);
  const release = useCallback(() => {
    if (token.current) void discardPluginCatalog(token.current).catch(() => {});
    token.current = null;
  }, []);
  useEffect(() => {
    if (open) return release;
    setPreview(null);
  }, [open, release]);

  function discard() {
    release();
    setPreview(null);
  }

  async function load(plugin: InstalledPlugin, clear: boolean) {
    discard();
    setReset(clear);
    let pending: string | undefined;
    await request.run(
      async (id) => {
        const result = await previewPluginCatalog(plugin, clear, id);
        pending = result.token;
        return result;
      },
      (result) => {
        token.current = result.token;
        pending = undefined;
        setPreview(result);
      },
    );
    if (pending) void discardPluginCatalog(pending).catch(() => {});
  }

  async function apply(plugin: InstalledPlugin, grants: string[], done: (next: InstalledPlugin) => void) {
    if (!preview || token.current !== preview.token) return;
    let started = false;
    const committed = await request.run(
      (id) => {
        started = true;
        return applyPluginCatalog(plugin, preview, grants, id);
      },
      (next) => {
        token.current = null;
        done(next);
      },
    );
    // 令牌仅能提交一次。失败或取消后重读候选项，不能沿用之前勾选的权限。
    if (started && !committed && token.current === preview.token) discard();
  }

  return { reset, preview, load, apply, discard, busy: request.busy };
}
