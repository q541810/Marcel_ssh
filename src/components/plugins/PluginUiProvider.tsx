import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState, type ReactNode } from 'react';
import { listPluginUi, subscribePluginChanges } from '@/lib/localPlugins';
import { pluginPlatform, type UiPresentation, type UiRegistration } from '@/lib/pluginUi';
import {
  buildUiRegistry, emptyUiContext, hasPage, sameUiEntries, sameUiRegistry, uiToken, type UiRegistry,
} from '@/lib/pluginUiRegistry';
import { getErrorMessage } from '@/lib/errors';
import { syncPluginThemes } from '@/stores/pluginTheme';
import { emptyRegistry, hostKey, PluginUiRuntime, type PluginPage } from './pluginUiRuntime';
import { PluginPageContent } from './PluginSlot';
import { refreshChoices } from './pluginChoices';
import { usePluginShortcuts } from './usePluginShortcuts';
import { PluginHostPrompts } from './PluginHostPrompts';
import { PluginResourceRequests } from './PluginResourceRequests';
import {
  bottomPanelSlot, emptyTabs, PluginWorkspace, rightPanelSlot, workspaceReducer, workspaceTabSlot,
} from './pluginWorkspace';

const DesktopShell = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'mobile'
  ? null : lazy(() => import('./DesktopPluginShell'));
const DesktopFloat = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'mobile'
  ? null : lazy(() => import('./DesktopPluginFloat'));
const MobileShell = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'desktop'
  ? null : lazy(() => import('@/mobile/MobilePluginShell'));
const MobilePicker = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'desktop'
  ? undefined : lazy(() => import('@/mobile/ui/MobileSelect'));
const ServiceRequests = lazy(() => import('./PluginServiceRequests').then((m) => ({ default: m.PluginServiceRequests })));

const defaultPresentation: Record<string, UiPresentation> = {
  'app.floating': 'float',
  'app.sidebar': 'panel',
  'app.workspace': 'page',
  'settings.page': 'page',
  'settings.category': 'page',
  [rightPanelSlot]: 'panel',
  [bottomPanelSlot]: 'dialog',
};

function live(page: PluginPage, registry: UiRegistry) {
  return !(page.host ?? page.choiceTarget)?.signal?.aborted && registry.byToken.has(uiToken(page.entry)) &&
    page.parents.every((p) => registry.byToken.has(uiToken(p)));
}

function pageKey(page: PluginPage) {
  return JSON.stringify([uiToken(page.entry), page.context, hostKey(page.host ?? page.choiceTarget), ...page.parents.map(uiToken)]);
}

function presentation(page: PluginPage) {
  const c = page.entry.contribution;
  return c.presentation ?? defaultPresentation[c.slot] ?? 'dialog';
}

function Page({ page, mobile, onDismiss, front, onActivate }: {
  page: PluginPage; mobile: boolean; onDismiss: () => void; front: boolean; onActivate: () => void;
}) {
  const [closing, setClosing] = useState(false);
  const { contribution: c, pluginName } = page.entry;
  const Shell = mobile ? MobileShell : DesktopShell;
  if (!Shell) return null;
  return (
    <Shell title={c.label} pluginName={pluginName}
      front={front} onActivate={onActivate} presentation={presentation(page)}
      onClosing={() => setClosing(true)} onClose={onDismiss}>
      <PluginPageContent page={page} active={!closing} />
    </Shell>
  );
}

/** 一处订阅管理器。入口增删不重建主应用，迟到的读取也不能还原已撤销的权限。 */
export function PluginUiProvider({ mobile, children }: { mobile: boolean; children: ReactNode }) {
  const [registry, setRegistry] = useState(emptyRegistry);
  const [channelRegistry, setChannelRegistry] = useState(emptyRegistry);
  const [pages, setPages] = useState<PluginPage[]>([]);
  const [builtinLayout, setBuiltinLayout] = useState(false);
  const workspace = useReducer(workspaceReducer, emptyTabs);
  const [, changeTab] = workspace;
  const [error, setError] = useState<string>();
  const sequence = useRef(0);
  // 同一批界面更新可能连续到达。先同步当前快照，避免第二次迁移仍从旧授权取值。
  const current = useRef(registry);
  const refreshing = useRef(false);
  const componentLive = useCallback((snapshot: UiRegistry) =>
    !refreshing.current && current.current === snapshot, []);
  // 菜单打开页面后自身会卸载。目标由对应的会话或文件面板持有，连尚未加载完的页面也随它关闭。
  useLayoutEffect(() => {
    const signals = new Set(pages.flatMap((page) => (page.host ?? page.choiceTarget)?.signal ?? []));
    if (!signals.size) return;
    const prune = () => setPages((stack) => stack.filter((page) => !(page.host ?? page.choiceTarget)?.signal?.aborted));
    if ([...signals].some((signal) => signal.aborted)) prune();
    signals.forEach((signal) => signal.addEventListener('abort', prune));
    return () => signals.forEach((signal) => signal.removeEventListener('abort', prune));
  }, [pages]);
  const platform = pluginPlatform(mobile);

  const reload = useCallback(() => {
    const request = ++sequence.current;
    refreshing.current = true;
    void listPluginUi().then((items) => {
      if (request !== sequence.current) return;
      const next = buildUiRegistry(items, platform);
      refreshing.current = false;
      syncPluginThemes(next.find('app.theme'));
      if (!sameUiRegistry(current.current, next)) {
        if (!sameUiEntries(current.current, next)) setChannelRegistry(next);
        refreshChoices(current.current, next);
        current.current = next;
        setRegistry(next);
      }
      setPages((stack) => stack.filter((page) => live(page, next)));
      changeTab({ type: 'prune', registry: next });
      setError(undefined);
    }).catch((reason) => {
      if (request !== sequence.current) return;
      syncPluginThemes();
      refreshChoices(current.current);
      current.current = emptyRegistry;
      setRegistry(emptyRegistry);
      setChannelRegistry(emptyRegistry);
      setPages([]);
      changeTab({ type: 'prune', registry: emptyRegistry });
      // 普通浏览器没有本机插件后端。不因预览环境缺少 Tauri 阻断应用。
      if ('__TAURI_INTERNALS__' in window) setError(getErrorMessage(reason));
    });
  }, [platform, changeTab]);
  const invalidate = useCallback(() => { ++sequence.current; }, []);
  useEffect(() => {
    const unsubscribe = subscribePluginChanges(reload);
    reload();
    return () => { invalidate(); unsubscribe(); syncPluginThemes(); };
  }, [reload, invalidate]);

  const show = useCallback((page: PluginPage) => {
    if (!hasPage(page.entry) || !live(page, current.current)) return;
    const area = page.entry.contribution.slot;
    if (area === workspaceTabSlot || (!mobile && (area === rightPanelSlot || area === bottomPanelSlot))) {
      changeTab({ type: 'open', token: uiToken(page.entry), area });
      return;
    }
    setPages((stack) => {
      const token = uiToken(page.entry);
      const index = stack.findIndex((item) => uiToken(item.entry) === token);
      if (index >= 0) {
        // 同一文件菜单可在非模态面板仍开着时切换对象，不能沿用前一个文件的大小和结果。
        const existing = stack[index];
        const target = pageKey(page) === pageKey(existing) ? existing : page;
        if (target === existing && index === stack.length - 1) return stack;
        return [...stack.filter((item) => item !== existing), target];
      }
      return [...stack, page];
    });
  }, [changeTab, mobile]);

  const activate = useCallback((page: PluginPage) => {
    setPages((stack) => {
      const top = stack[stack.length - 1];
      if (!top || top === page || !stack.includes(page) || ['dialog', 'page'].includes(presentation(top))) {
        return stack;
      }
      return [...stack.filter((item) => item !== page), page];
    });
  }, []);

  const context = useMemo(() => ({
    registry, channelRegistry, componentLive, mobile, reload, show, builtinLayout, setBuiltinLayout,
    Picker: mobile ? MobilePicker : undefined,
  }), [registry, channelRegistry, componentLive, mobile, reload, show, builtinLayout]);
  const openShortcut = useCallback((entry: UiRegistration) => {
    show({ entry, parents: [], context: emptyUiContext });
  }, [show]);
  usePluginShortcuts(registry.all, openShortcut, !mobile && pages.length === 0);

  return (
    <PluginHostPrompts mobile={mobile}>
      <PluginUiRuntime.Provider value={context}>
        {'__TAURI_INTERNALS__' in globalThis && (
          <PluginResourceRequests mobile={mobile}>
            <Suspense fallback={null}><ServiceRequests /></Suspense>
          </PluginResourceRequests>
        )}
        <PluginWorkspace.Provider value={workspace}>{children}</PluginWorkspace.Provider>
        {!mobile && DesktopFloat && registry.find('app.floating').length > 0 && (
          <Suspense fallback={null}><DesktopFloat /></Suspense>
        )}
        {pages.map((page, index) => live(page, registry) && (
          <Suspense key={pageKey(page)} fallback={null}>
            <Page mobile={mobile} page={page} front={index === pages.length - 1}
              onActivate={() => activate(page)}
              onDismiss={() => setPages((stack) => stack.filter((item) => item !== page))} />
          </Suspense>
        ))}
        {error && (
          <div role="alert" className="fixed inset-x-4 bottom-6 z-30 mx-auto flex max-w-lg items-center gap-2 rounded-xl border border-edge bg-surface px-3 py-2 text-body text-fg shadow-lg">
            <span className="min-w-0 flex-1 break-words">未能加载插件界面 · {error}</span>
            <button type="button" className="focus-ring text-indigo-400" onClick={reload}>重试</button>
            <button type="button" className="focus-ring text-fg-secondary" onClick={() => setError(undefined)}>关闭</button>
          </div>
        )}
      </PluginUiRuntime.Provider>
    </PluginHostPrompts>
  );
}
