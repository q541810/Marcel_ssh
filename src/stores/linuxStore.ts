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
  if (runtime.state !== 'ready') return '请检查本机 Linux 运行组件';
  const env = runtime.environments?.find((item) => item.id === session.linuxId);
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

type State = {
  runtime?: LinuxRuntime;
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
        set(({ services }) => ({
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
      set({ runtime, services, refreshError: undefined });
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
