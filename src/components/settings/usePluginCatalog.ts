import { useCallback, useEffect, useRef, useState } from 'react';
import type { InstalledPlugin } from '@/lib/localPlugins';
import {
  applyPluginCatalog, CATALOG_PUBLISH, discardPluginCatalog, previewPluginCatalog, watchCatalogRequests,
  type CatalogPreview, type CatalogRequest,
} from '@/lib/pluginCatalog';
import type { usePluginRequest } from './usePluginRequest';

function canPropose(plugin: InstalledPlugin) {
  const catalog = plugin.manifest.services?.catalog;
  return plugin.enabled && !plugin.problem && !plugin.needsRegrant && !!catalog &&
    'live' in catalog && catalog.live === true && plugin.grants.includes(CATALOG_PUBLISH);
}

/** 搜索索引和没有可发布插件的设备不订阅。读取失败不能锁住插件管理。 */
export function usePluginCatalogRequests(plugins: InstalledPlugin[], active: boolean) {
  const [requests, setRequests] = useState<CatalogRequest[] | null>([]);
  useEffect(() => {
    setRequests([]);
    if (active && plugins.some(canPropose)) return watchCatalogRequests(setRequests);
  }, [active, plugins]);
  const revisions = new Map(requests?.map(({ id, revision }) => [id, revision]));
  return {
    failed: requests === null,
    stale: plugins.some((item) => revisions.has(item.manifest.id) && revisions.get(item.manifest.id) !== item.revision),
    has: (item: InstalledPlugin) => canPropose(item) && revisions.get(item.manifest.id) === item.revision,
  };
}

/** 预览令牌只属于当前弹层。切换页面时，连尚未交给 React 的迟到结果也要释放。 */
export function usePluginCatalog(
  open: boolean, request: ReturnType<typeof usePluginRequest>, source: 'manual' | 'pending' = 'manual',
) {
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

  async function load(plugin: InstalledPlugin, clear = false) {
    const action = source === 'pending' ? 'pending' : clear ? 'clear' : 'refresh';
    discard();
    setReset(action === 'clear');
    let pending: string | undefined;
    await request.run(
      async (id) => {
        const result = await previewPluginCatalog(plugin, action, id);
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

  return { source, reset, preview, load, apply, discard, request, busy: request.busy };
}
