import { create } from 'zustand';
import { getErrorMessage } from '@/lib/errors';
import type { Session } from '@/lib/types';
import { subscribeTauriEvent } from '@/lib/tauriEvent';
import {
  linuxControl,
  linuxPackage,
  type LinuxControl,
  type LinuxEnvironment,
  type LinuxPackage,
  type LinuxPackageAction,
  type LinuxRuntime,
} from '@/lib/tauri';
import { useSessionStore } from './sessionStore';

export const canOpenLinux = (env: LinuxEnvironment) =>
  env.phase === 'stopped' || env.phase === 'running' || env.phase === 'interrupted';
type Tab = Pick<Session, 'linuxId' | 'status'> | undefined | null;

/** 断开的标签只认当初的环境，不能把新装的同名环境当作重连目标。 */
export function linuxReconnectIssue(session: Tab, runtime?: LinuxRuntime) {
  if (!session?.linuxId || !runtime || !['error', 'disconnected'].includes(session.status)) return;
  if (runtime.state === 'missing') return '运行组件已卸载，原环境已移除';
  if (runtime.state === 'unreachable' && runtime.canActivate) return;
  if (runtime.state !== 'ready') return '请检查本机 Linux 运行组件';
  if (!runtime.environments) return;
  const env = runtime.environments.find((item) => item.id === session.linuxId);
  if (!env) return '原 Linux 环境已移除';
  if (!canOpenLinux(env)) return '环境暂时不可用，请查看环境状态';
}

export function useLinuxReconnectIssue(session: Tab) {
  return useLinuxStore((s) => linuxReconnectIssue(session, s.runtime));
}

export const defaultLinux = (runtime?: LinuxRuntime) =>
  runtime?.state === 'ready'
    ? runtime.environments?.find((e) => e.id === runtime.defaultId && canOpenLinux(e))
    : undefined;

export const availableLinux = (runtime?: LinuxRuntime) =>
  runtime?.state === 'ready' ? (runtime.environments?.filter(canOpenLinux) ?? []) : [];

const rememberedKey = 'marcel-mobile-linux-environments';

function readRememberedEnvironments(): LinuxEnvironment[] {
  try {
    const value = JSON.parse(localStorage.getItem(rememberedKey) ?? '[]');
    if (Array.isArray(value)) {
      return value.flatMap((env) =>
        typeof env?.id === 'string' && typeof env.name === 'string'
          ? [{ id: env.id, name: env.name, phase: 'stopped' as const }]
          : [],
      );
    }
  } catch {
    // The connection list still works if WebView storage is unavailable.
  }
  return [];
}

/** Only a verified complete inventory or an actual uninstall may remove saved entries. */
export function linuxInventory(runtime?: LinuxRuntime): LinuxEnvironment[] | undefined {
  if (runtime?.state === 'missing') return [];
  if (runtime?.state === 'ready') return runtime.environments;
}

function rememberEnvironments(runtime: LinuxRuntime, previous: LinuxEnvironment[]): Partial<State> {
  const inventory = linuxInventory(runtime);
  if (!inventory) return {};
  if (
    inventory.length === previous.length &&
    inventory.every((env, index) => env.id === previous[index].id && env.name === previous[index].name)
  ) return {};
  const rememberedEnvironments = inventory.map(({ id, name }): LinuxEnvironment => ({
    id, name, phase: 'stopped',
  }));
  try {
    if (inventory.length) localStorage.setItem(rememberedKey, JSON.stringify(rememberedEnvironments));
    else localStorage.removeItem(rememberedKey);
  } catch {
    // Keep the current list in memory even if storage is unavailable.
  }
  return { rememberedEnvironments };
}

/** Saved cards only. Never use the remembered list as a live file/Agent target. */
export const visibleLinuxEnvironments = (state: State) =>
  (state.runtime?.state === 'ready' && state.runtime.environments) || state.rememberedEnvironments;

type State = {
  runtime?: LinuxRuntime;
  rememberedEnvironments: LinuxEnvironment[];
  apk: LinuxPackage;
  error?: string;
  refreshError?: string;
  sheet: boolean;
  sheetEnvId?: string;
  services: Record<string, string[]>;
  busy: boolean;
  show: (sheet: boolean, envId?: string) => void;
  refresh: () => Promise<void>;
  control: (request: LinuxControl) => Promise<LinuxRuntime | undefined>;
  package: (action: LinuxPackageAction, uri?: string) => Promise<LinuxPackage | undefined>;
};

let revision = 0;
let packageRevision = 0;
export const useLinuxStore = create<State>((set, get) => ({
  rememberedEnvironments: readRememberedEnvironments(),
  apk: { phase: 'idle' },
  sheet: false,
  services: {},
  busy: false,
  // 关闭动画期间保持原面板的内容，下次打开时再切换目标。
  show: (sheet, sheetEnvId) => set(sheet ? { sheet, sheetEnvId } : { sheet }),
  refresh: async () => {
    if (get().busy) return;
    const ticket = ++revision;
    try {
      const runtime = await linuxControl({ action: 'status' });
      if (ticket === revision)
        set(({ services, rememberedEnvironments }) => ({
          ...rememberEnvironments(runtime, rememberedEnvironments),
          runtime,
          refreshError: undefined,
          services: Object.fromEntries(
            Object.entries(services).filter(
              ([id]) =>
                runtime.state === 'ready' &&
                runtime.environments?.some((e) => e.id === id && e.phase === 'running'),
            ),
          ),
        }));
    } catch (err) {
      if (ticket === revision)
        set({ refreshError: getErrorMessage(err), runtime: undefined, services: {} });
    }
  },
  control: async (request) => {
    if (get().busy) return;
    ++revision;
    set({ busy: true, error: undefined });
    try {
      const runtime = await linuxControl(request);
      const services = { ...get().services };
      if (request.action === 'stop' || request.action === 'delete') delete services[request.id];
      set({
        ...rememberEnvironments(runtime, get().rememberedEnvironments),
        runtime,
        services,
        refreshError: undefined,
      });
      if (request.action === 'rename') {
        useSessionStore.setState((s) => ({
          sessions: Object.fromEntries(
            Object.entries(s.sessions).map(([id, session]) => [
              id,
              session.linuxId === request.id ? { ...session, connectionId: request.name } : session,
            ]),
          ),
        }));
      }
      return runtime;
    } catch (err) {
      set({ error: getErrorMessage(err) });
    } finally {
      set({ busy: false });
    }
  },
  package: async (action, uri) => {
    const ticket = ++packageRevision;
    if (action !== 'status') set({ error: undefined });
    try {
      const apk = await linuxPackage(action, uri);
      if (apk && ticket === packageRevision) set({ apk });
      return apk;
    } catch (err) {
      if (action !== 'status' && ticket === packageRevision) set({ error: getErrorMessage(err) });
    }
  },
}));

let preparingConnection: Promise<void> | undefined;

/** A user opening a saved card may also need to wake up the companion's connection. */
export async function prepareLinuxConnection(id: string): Promise<LinuxEnvironment | undefined> {
  const store = useLinuxStore.getState();
  preparingConnection ??= (async () => {
    // Recheck even if the last snapshot said ready: Android can disconnect between taps.
    await store.refresh();
    const current = useLinuxStore.getState();
    if (current.runtime?.state === 'unreachable' && current.runtime.canActivate) {
      await current.control({ action: 'activate' });
    }
  })().finally(() => {
    preparingConnection = undefined;
  });
  await preparingConnection;
  return availableLinux(useLinuxStore.getState().runtime).find((env) => env.id === id);
}

// Only remember loopback origins printed by a local terminal. Never retain
// paths, auth query strings or raw terminal output. Opening is always a tap.
export function localOrigins(text: string): string[] {
  const found = new Set<string>();
  for (const match of text.matchAll(
    /\b(https?):\/\/(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\]):(\d{1,5})(?![\w.@:-])/gi,
  )) {
    const port = Number(match[3]);
    if (port > 0 && port <= 65535)
      found.add(
        `${match[1].toLowerCase()}://${match[2].startsWith('[') ? '[::1]' : '127.0.0.1'}:${port}`,
      );
  }
  return [...found];
}

export function watchLinux() {
  const store = useLinuxStore;
  const unsubscribe = subscribeTauriEvent<LinuxPackage>('linux-package', (apk) => {
    ++packageRevision;
    store.setState({ apk });
  });
  const streams = new Map<string, () => void>();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;
  const refresh = async () => {
    await store.getState().refresh();
    if (
      !disposed &&
      (store.getState().runtime?.state === 'ready' || store.getState().apk.phase === 'ready')
    ) {
      await store.getState().package('status');
    }
  };
  const poll = () => {
    clearTimeout(timer);
    if (disposed || document.hidden) return;
    const { runtime } = store.getState();
    if (
      runtime?.measuring?.length ||
      runtime?.environments?.some((e) => !canOpenLinux(e) && e.phase !== 'failed')
    ) {
      timer = setTimeout(() => {
        void store.getState().refresh().finally(poll);
      }, 800);
    }
  };
  const detach = store.subscribe((now, old) => {
    if (now.runtime !== old.runtime) poll();
  });
  const sessions = () => {
    const { sessions } = useSessionStore.getState();
    for (const [id, stop] of streams)
      if (!sessions[id] || sessions[id].status !== 'connected') {
        stop();
        streams.delete(id);
        void store.getState().refresh();
      }
    for (const { id, linuxId, status } of Object.values(sessions)) {
      if (!linuxId || status !== 'connected' || streams.has(id)) continue;
      let tail = '';
      streams.set(
        id,
        subscribeTauriEvent<string>(`ssh://output/${id}`, (chunk) => {
          const data = tail + chunk;
          tail = data.slice(-40);
          const urls = localOrigins(data);
          if (!urls.length) return;
          const { services } = store.getState();
          const seen = new Set(services[linuxId]);
          if (urls.every((url) => seen.has(url))) return;
          store.setState({ services: { ...services, [linuxId]: [...new Set([...urls, ...seen])] } });
        }),
      );
      void store.getState().refresh();
    }
  };
  const off = useSessionStore.subscribe((next, prev) => {
    if (next.sessions !== prev.sessions) sessions();
  });
  sessions();
  void refresh();
  window.addEventListener('mobile:foreground', refresh);
  window.addEventListener('mobile:linux-package-changed', refresh);
  return () => {
    disposed = true;
    clearTimeout(timer);
    off();
    detach();
    unsubscribe();
    window.removeEventListener('mobile:foreground', refresh);
    window.removeEventListener('mobile:linux-package-changed', refresh);
    for (const stop of streams.values()) stop();
  };
}
