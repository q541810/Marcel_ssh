import { useCallback, useEffect, useRef, useState } from 'react';
import { sftpListDir } from '@/lib/tauri';
import type { SftpFileEntry } from '@/lib/types';
import { getErrorMessage } from '@/lib/sftp-helpers';
import {
  ancestorPaths,
  canExpandPath,
  chainChildToward,
  invalidateCacheAt,
  isCacheFresh,
  normalizeRemotePath,
  seedCacheFromListing,
  type TreeCache,
} from '@/lib/fileTreeModel';

interface UseFileTreeOptions {
  sessionId: string;
  showHidden: boolean;
  currentPath: string;
}

export function useFileTree({ sessionId, showHidden, currentPath }: UseFileTreeOptions) {
  const [cache, setCache] = useState<TreeCache>({});
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set(['/']));
  const pending = useRef(new Map<string, Promise<SftpFileEntry[]>>());
  const previousSession = useRef(sessionId);
  const cacheRef = useRef(cache);
  cacheRef.current = cache;
  const expandedRef = useRef(expanded);
  expandedRef.current = expanded;
  const showHiddenRef = useRef(showHidden);
  showHiddenRef.current = showHidden;
  const currentPathRef = useRef(currentPath);
  currentPathRef.current = currentPath;

  // 同一个面板的树和右表只共享尚未结束的读取。主动刷新总是换用新请求；
  // 旧请求即使更晚结束，也不能重写缓存或移除新请求。
  const listDirectory = useCallback((rawPath: string, force = false) => {
    // 路径栏允许输入相对路径。它由远端解释，不能借用或写入同名绝对目录的树缓存。
    if (!rawPath.startsWith('/')) return sftpListDir(sessionId, rawPath);
    const path = normalizeRemotePath(rawPath);
    const active = pending.current.get(path);
    if (active && !force) return active;

    setCache((prev) => ({
      ...prev,
      [path]: { status: 'loading', dirs: prev[path]?.dirs ?? [] },
    }));
    const request: Promise<SftpFileEntry[]> = sftpListDir(sessionId, rawPath).then(
      (items) => {
        if (pending.current.get(path) === request) {
          setCache((prev) => seedCacheFromListing(prev, path, items, showHiddenRef.current));
        }
        return items;
      },
      (err) => {
        if (pending.current.get(path) === request) {
          // 不能列出祖先（共享主机的 / 无读权限）时也让用户能沿树走到当前目录。
          const bridge = chainChildToward(path, currentPathRef.current);
          setCache((prev) => {
            const dirs = prev[path]?.dirs ?? [];
            return {
              ...prev,
              [path]: {
                status: 'error',
                dirs: bridge && !dirs.some((d) => d.path === bridge.path) ? [...dirs, bridge] : dirs,
                error: getErrorMessage(err),
              },
            };
          });
        }
        throw err;
      },
    ).finally(() => {
      if (pending.current.get(path) === request) pending.current.delete(path);
    });
    pending.current.set(path, request);
    return request;
  }, [sessionId]);

  const loadNode = useCallback(async (rawPath: string, force = false) => {
    const path = normalizeRemotePath(rawPath);
    if (!canExpandPath(path) && path !== '/') return;
    if (!force && isCacheFresh(cacheRef.current[path])) return;
    // 树上的失败已写入节点；右表调用 listDirectory 时仍需接收错误以便回退到主目录。
    await listDirectory(path, force).catch(() => {});
  }, [listDirectory]);

  const toggleExpand = useCallback(
    (rawPath: string) => {
      const path = normalizeRemotePath(rawPath);
      if (!canExpandPath(path) && path !== '/') return;

      setExpanded((prev) => {
        const next = new Set(prev);
        if (next.has(path)) {
          next.delete(path);
        } else {
          next.add(path);
          void loadNode(path);
        }
        return next;
      });
    },
    [loadNode],
  );

  const expandPath = useCallback(
    (rawPath: string) => {
      const path = normalizeRemotePath(rawPath);
      if (!canExpandPath(path) && path !== '/') return;
      setExpanded((prev) => {
        if (prev.has(path)) return prev;
        const next = new Set(prev);
        next.add(path);
        return next;
      });
      void loadNode(path);
    },
    [loadNode],
  );

  const invalidate = useCallback((rawPath?: string) => {
    if (rawPath == null) {
      pending.current.clear();
      setCache({});
      return;
    }
    const path = normalizeRemotePath(rawPath);
    // 删除或改名后，即使立刻又创建同名目录，也不能复用旧子树尚在途的读取。
    for (const key of pending.current.keys()) {
      if (path === '/' || key === path || key.startsWith(path + '/')) pending.current.delete(key);
    }
    setCache((prev) => invalidateCacheAt(prev, path));
  }, []);

  /** Reload a single path (SWR). Used after mutations / toolbar refresh. */
  const reloadNode = useCallback(
    (rawPath: string) => {
      void loadNode(rawPath, true);
    },
    [loadNode],
  );

  // Session / hidden-filter change: drop cache and reload expanded.
  useEffect(() => {
    // 显示隐藏文件只是改变过滤，未完成的请求可按最新设置过滤，继续与右表共享。
    if (sessionId !== previousSession.current) pending.current.clear();
    previousSession.current = sessionId;
    cacheRef.current = {};
    setCache(cacheRef.current);
    for (const path of expandedRef.current) void loadNode(path);
  }, [sessionId, showHidden, loadNode]);

  // Right-side path change → expand ancestor chain; load only missing nodes.
  useEffect(() => {
    const chain = ancestorPaths(currentPath);
    setExpanded((prev) => {
      let changed = false;
      const next = new Set(prev);
      for (const p of chain) {
        if (!next.has(p)) {
          next.add(p);
          changed = true;
        }
      }
      return changed ? next : prev;
    });
    for (const p of chain) {
      void loadNode(p);
    }
  }, [currentPath, loadNode]);

  return {
    cache,
    expanded,
    selectedPath: normalizeRemotePath(currentPath),
    toggleExpand,
    expandPath,
    loadNode,
    listDirectory,
    invalidate,
    reloadNode,
  };
}
