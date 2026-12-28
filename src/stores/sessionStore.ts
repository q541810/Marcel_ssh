import { create } from "zustand";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { Session, ConnectionConfig, RemotePlatform, SshTarget } from "@/lib/types";
import * as tauri from "@/lib/tauri";
import { getErrorMessage } from "@/lib/errors";
import { formatConnLabel } from "@/lib/privacy";
import { DEBUG_SERVER_ID, isDebugConnection, isDebugSession } from "@/lib/debugServer";
import { getTerminalSessionView } from "@/lib/terminalSessionView";
import { useSettingsStore } from "./settingsStore";
import { useConnectionStore } from "./connectionStore";

interface SessionState {
  sessions: Record<string, Session>;
  activeSessionId: string | null;

  connectDebugServer: () => string;
  connectLinux: (environment: tauri.LinuxEnvironment) => Promise<string>;
  connect: (config: ConnectionConfig) => Promise<string>;
  connectWithSavedPassword: (
    connectionId: string,
    connLabel: string,
    trustNewHostKey?: boolean,
  ) => Promise<string>;
  connectWithSavedPassphrase: (
    connectionId: string,
    connLabel: string,
    trustNewHostKey?: boolean,
  ) => Promise<string>;
  reconnect: (sessionId: string, trustNewHostKey?: boolean) => Promise<void>;
  disconnect: (sessionId: string) => Promise<void>;
  setActiveSession: (sessionId: string | null) => void;
  getActiveSession: () => Session | null;
  updateSessionStatus: (
    sessionId: string,
    status: Session["status"],
    errorMessage?: string,
  ) => void;
}

/**
 * 连接失败会留下一个 `status: "error"` 的会话——**这是有意的**：失败详情就打在它的
 * 终端横幅里，用户要靠它看清原因，所以不能失败即删。
 *
 * 但同一条连接重试会一摞摞攒出同名的"连接失败"标签（点一次连接可能试两次：先用
 * 已存的凭证、再不带凭证试一次），只能手动一个个关。所以重试时**复用**那条已有的
 * 失败会话槽位，而不是再开一个新的。
 */
function failedSessionIdFor(
  sessions: Record<string, Session>,
  connectionId: string | undefined,
): string | null {
  if (!connectionId) return null;
  const found = Object.values(sessions).find(
    (s) => s.configId === connectionId && s.status === 'error' && (!s.openingId || s.openingId === s.id),
  );
  return found?.id ?? null;
}

/**
 * 挑一个放本次连接的会话槽位：复用同一条连接的失败槽位，否则新开。
 * 复用时要清掉横幅的"已显示过"标记，否则第二次失败的原因不会出现在终端里。
 */
function allocateSessionSlot(
  sessions: Record<string, Session>,
  connectionId: string | undefined,
): string {
  const reused = failedSessionIdFor(sessions, connectionId);
  if (!reused) return crypto.randomUUID();
  getTerminalSessionView()?.prepareReconnect(reused);
  return reused;
}

/**
 * Identify the remote OS after a successful connection and persist it on the
 * saved connection. This is deliberately fire-and-forget: a restricted shell
 * or unsupported probe must never turn a working SSH session into an error.
 */
function identifyRemotePlatform(
  sessionId: string,
  connectionId: string | undefined,
) {
  if (isDebugSession(sessionId) || isDebugConnection(connectionId) || useSessionStore.getState().sessions[sessionId]?.linuxId) return;

  void tauri.detectRemoteOs(sessionId)
    .then((platform: RemotePlatform | null) => {
      if (!platform) return;

      useSessionStore.setState((state) => {
        const session = state.sessions[sessionId];
        if (!session || session.remotePlatform === platform) return state;
        return {
          sessions: {
            ...state.sessions,
            [sessionId]: { ...session, remotePlatform: platform },
          },
        };
      });

      if (connectionId) {
        void useConnectionStore.getState().setRemotePlatform(connectionId, platform);
      }
    })
    .catch(() => {
      // Detection is best-effort; a restricted shell must not affect SSH.
    });
}

// 重连会沿用 id、openingId 和 createdAt，不能靠它们判断异步结果是否还属于这条连接。
// 状态事件和 reconnect 完成可能先后通知同一次成功，只有进入 connected 才换代。
let lastConnectionEpoch = 0;
function connectedSession(session: Session, target?: SshTarget): Session {
  if (session.status === 'connected') return session;
  return {
    ...session,
    ...(target && {
      sshTarget: target,
      connectionId: formatConnLabel(
        target.username, target.host, target.port, useSettingsStore.getState().settings.privacyMode ?? false,
      ),
    }),
    status: 'connected',
    errorMessage: undefined,
    connectionEpoch: ++lastConnectionEpoch,
  };
}

/** 同时打开多个标签时，较晚返回的连接只能替换自己的占位，不能夺走当前标签。 */
async function connectSession(
  configId: string | undefined,
  connectionId: string,
  open: () => Promise<{ sessionId: string; target?: SshTarget }>,
  linuxId?: string,
): Promise<string> {
  const store = useSessionStore;
  if (isDebugConnection(configId)) return store.getState().connectDebugServer();
  const tempId = allocateSessionSlot(store.getState().sessions, configId);
  const session: Session = {
    id: tempId,
    openingId: tempId,
    configId,
    connectionId,
    ...(linuxId && { linuxId, remotePlatform: 'linux' as const }),
    status: 'connecting',
    createdAt: new Date().toISOString(),
  };
  store.setState((state) => ({
    sessions: { ...state.sessions, [tempId]: session },
    activeSessionId: tempId,
  }));
  let sessionId: string;
  let target: SshTarget | undefined;
  try {
    ({ sessionId, target } = await open());
  } catch (err) {
    store.getState().updateSessionStatus(tempId, 'error', getErrorMessage(err));
    throw err;
  }
  if (!store.getState().sessions[tempId]) {
    await tauri.sshDisconnect(sessionId).catch(() => {});
    throw new Error('连接已取消');
  }
  store.setState((state) => ({
    sessions: Object.fromEntries(
      Object.entries(state.sessions).map(([id, current]) =>
        id === tempId ? [sessionId, connectedSession({ ...current, id: sessionId }, target)] : [id, current],
      ),
    ),
    activeSessionId: state.activeSessionId === tempId ? sessionId : state.activeSessionId,
  }));
  if (sessionId !== tempId) getTerminalSessionView()?.release(tempId);
  await attachSessionStatusListener(sessionId);
  await reconcileSessionSnapshot(sessionId);
  identifyRemotePlatform(sessionId, configId);
  return sessionId;
}

export const useSessionStore = create<SessionState>((set, get) => ({
  sessions: {},
  activeSessionId: null,

  connectLinux: (env) =>
    connectSession(`linux:${env.id}`, env.name, async () => ({
      sessionId: await tauri.linuxConnect(env.id),
    }), env.id),

  connectDebugServer: () => {
    const existing = Object.values(get().sessions).find((session) =>
      isDebugSession(session.id),
    );
    if (existing) {
      set({ activeSessionId: existing.id });
      return existing.id;
    }

    const sessionId = `debug-session:${crypto.randomUUID()}`;
    const session: Session = {
      id: sessionId,
      connectionId: "msfakeserver",
      configId: DEBUG_SERVER_ID,
      status: "connected",
      createdAt: new Date().toISOString(),
    };
    set((state) => ({
      sessions: { ...state.sessions, [sessionId]: session },
      activeSessionId: sessionId,
    }));
    return sessionId;
  },

  connect: (config) => {
    const label = formatConnLabel(
      config.username,
      config.host,
      config.port,
      useSettingsStore.getState().settings.privacyMode ?? false,
    );
    return connectSession(config.connectionId, label, () => tauri.sshConnect(config));
  },

  connectWithSavedPassword: (id, label, trust = false) =>
    connectSession(id, label, () => tauri.connectWithSavedPassword(id, trust)),

  connectWithSavedPassphrase: (id, label, trust = false) =>
    connectSession(id, label, () => tauri.connectWithSavedPassphrase(id, trust)),

  reconnect: async (sessionId: string, trustNewHostKey = false) => {
    const session = get().sessions[sessionId];
    if (!session) {
      throw new Error(`会话不存在: ${sessionId}`);
    }
    if (isDebugSession(sessionId)) {
      getTerminalSessionView()?.onReconnected(sessionId);
      set((state) => ({
        sessions: {
          ...state.sessions,
          [sessionId]: { ...session, status: "connected", errorMessage: undefined },
        },
      }));
      return;
    }
    const connectionId = session.configId;
    if (!connectionId) {
      throw new Error("临时连接无法自动重连，请去侧边栏重新连接");
    }

    set((state) => ({
      sessions: {
        ...state.sessions,
        [sessionId]: {
          ...state.sessions[sessionId],
          status: "connecting",
          errorMessage: undefined,
          remotePlatform: undefined,
        },
      },
    }));
    // Allow a new failure banner if reconnect fails; keep stdin disabled
    getTerminalSessionView()?.prepareReconnect(sessionId);
    tauri.forgetRemoteOs(sessionId);

    try {
      let target: SshTarget | undefined;
      if (session.linuxId) {
        // A restored label can outlive a recreated WebView while its native channel is still alive.
        const alreadyOpen =
          !session.openingId &&
          (await tauri.sshListSessions().catch((): string[] => [])).includes(sessionId);
        if (!get().sessions[sessionId]) return;
        if (!alreadyOpen) await tauri.linuxConnect(session.linuxId, sessionId);
      } else {
        target = await tauri.sshReconnect(sessionId, connectionId, trustNewHostKey);
      }
      if (!get().sessions[sessionId]) {
        await tauri.sshDisconnect(sessionId).catch(() => {});
        return;
      }
      await attachSessionStatusListener(sessionId);
      await reconcileSessionSnapshot(sessionId);
      const current = get().sessions[sessionId];
      // 监听器可能已经收到远端退出，不能在这里把已关闭的会话标为在线。
      if (!current || current.status === 'disconnected' || current.status === 'error') return;
      identifyRemotePlatform(sessionId, connectionId);
      getTerminalSessionView()?.onReconnected(sessionId);
      set((state) => {
        const existing = state.sessions[sessionId];
        if (!existing) return state;
        return {
          sessions: {
            ...state.sessions,
            [sessionId]: {
              ...connectedSession(existing, target),
              ...(session.linuxId && {remotePlatform:"linux" as const}),
            },
          },
        };
      });
    } catch (err) {
      const errorMessage = getErrorMessage(err);
      set((state) => {
        const existing = state.sessions[sessionId];
        if (!existing) return state;
        return {
          sessions: {
            ...state.sessions,
            [sessionId]: { ...existing, status: "error", errorMessage },
          },
        };
      });
      // Connect failed before a live session — still show banner + disable stdin
      getTerminalSessionView()?.showDisconnectBanner(
        sessionId,
        "error",
        errorMessage,
      );
      throw err;
    }
  },

  disconnect: async (sessionId: string) => {
    set((state) => {
      const updated = { ...state.sessions };
      delete updated[sessionId];
      const remainingIds = Object.keys(updated);
      const nextActiveId =
        state.activeSessionId === sessionId
          ? (remainingIds[remainingIds.length - 1] ?? null)
          : state.activeSessionId;
      return { sessions: updated, activeSessionId: nextActiveId };
    });
    statusListeners.get(sessionId)?.();
    statusListeners.delete(sessionId);
    // 用户关闭标签时终端面板可能已卸载，不能只靠组件重渲染释放实例。
    getTerminalSessionView()?.release(sessionId);
    if (isDebugSession(sessionId)) return;
    tauri.forgetRemoteOs(sessionId);
    try {
      await tauri.sshDisconnect(sessionId);
    } catch (err) {
      console.warn("Disconnect error (session may already be closed):", err);
    }
  },

  setActiveSession: (sessionId: string | null) => {
    if (sessionId === null || get().sessions[sessionId]) set({ activeSessionId: sessionId });
  },

  getActiveSession: () => {
    const { sessions, activeSessionId } = get();
    if (!activeSessionId) return null;
    return sessions[activeSessionId] ?? null;
  },

  updateSessionStatus: (
    sessionId: string,
    status: Session["status"],
    errorMessage?: string,
  ) => {
    const session = get().sessions[sessionId];
    if (!session) return;

    const prev = session.status;
    if (prev === "connected" && status !== "connected") tauri.forgetRemoteOs(sessionId);
    // Side effects outside set(); banner is idempotent via disconnectBannerShown
    if (status === "disconnected" && prev !== "disconnected") {
      const reason = errorMessage?.trim() || "连接已关闭";
      const kind = reason === "已主动断开连接" ? "manual" : "disconnected";
      getTerminalSessionView()?.showDisconnectBanner(sessionId, kind, reason);
    } else if (status === "error" && prev !== "error") {
      getTerminalSessionView()?.showDisconnectBanner(
        sessionId,
        "error",
        errorMessage?.trim() || "未知错误",
      );
    } else if (status === "connected" && prev !== "connected") {
      getTerminalSessionView()?.onReconnected(sessionId);
    } else if (status === "connecting") {
      getTerminalSessionView()?.setStdinEnabled(sessionId, false);
    }

    set((state) => {
      const current = state.sessions[sessionId];
      if (!current) return state;
      return {
        sessions: {
          ...state.sessions,
          [sessionId]: status === "connected" ? connectedSession(current) : {
            ...current,
            status,
            errorMessage: status === "error" || status === "disconnected" ? errorMessage : undefined,
          },
        },
      };
    });
  },
}));

/**
 * Track active backend status listeners so we don't double-subscribe.
 */
const statusListeners: Map<string, UnlistenFn> = new Map();

function parseStatusPayload(
  payload: unknown,
): { status: Session["status"]; reason?: string } | null {
  // Legacy plain strings
  if (payload === "connected") return { status: "connected" };
  if (payload === "disconnected")
    return { status: "disconnected", reason: "连接已关闭" };

  if (typeof payload !== "object" || payload === null) return null;
  const obj = payload as Record<string, unknown>;

  // serde externally-tagged: { "disconnected": { "reason": "..." } }
  if ("disconnected" in obj) {
    const inner = obj.disconnected;
    if (typeof inner === "object" && inner !== null) {
      const reason = (inner as Record<string, unknown>).reason;
      return {
        status: "disconnected",
        reason:
          typeof reason === "string" && reason.trim() ? reason : "连接已关闭",
      };
    }
    return { status: "disconnected", reason: "连接已关闭" };
  }

  // { "error": "..." }  (tuple variant Error(String))
  if ("error" in obj) {
    const errorMessage =
      typeof obj.error === "string" && obj.error.trim()
        ? obj.error
        : "未知错误";
    return { status: "error", reason: errorMessage };
  }

  // { "connected": null } or just nested form
  if ("connected" in obj) return { status: "connected" };

  return null;
}

async function reconcileSessionSnapshot(sessionId: string) {
  const active = await tauri.sshListSessions();
  if (!active.includes(sessionId)) {
    useSessionStore
      .getState()
      .updateSessionStatus(sessionId, "disconnected", "连接已关闭");
    const unlisten = statusListeners.get(sessionId);
    unlisten?.();
    statusListeners.delete(sessionId);
  }
}

async function attachSessionStatusListener(sessionId: string) {
  if (statusListeners.has(sessionId)) return;

  const unlisten = await listen<unknown>(
    `ssh://status/${sessionId}`,
    (event) => {
      const parsed = parseStatusPayload(event.payload);
      if (!parsed) return;
      const store = useSessionStore.getState();
      if (parsed.status === "connected") {
        // 旧监听器可能先于重连命令收到 connected。等命令返回实际目标再一起开放输入。
        const session = store.sessions[sessionId];
        if (session?.status === 'connecting' && !session.linuxId) return;
        store.updateSessionStatus(sessionId, "connected");
        identifyRemotePlatform(sessionId, store.sessions[sessionId]?.configId);
      } else if (parsed.status === "disconnected") {
        // 任务不在这里收尾：后端断连观察者已按会话级联停止它们（与停止按钮同一
        // 套语义，见 `agent::manager::stop_task_cascade`），界面由那条
        // `StreamEvent::Cancelled` → `handleCancelled` 落定；主动断开那一侧走的是
        // `sessionConversationBindingManager.onSessionDisconnected` 的本地收尾。
        store.updateSessionStatus(sessionId, "disconnected", parsed.reason);
        const fn = statusListeners.get(sessionId);
        if (fn) {
          fn();
          statusListeners.delete(sessionId);
        }
      } else if (parsed.status === "error") {
        store.updateSessionStatus(sessionId, "error", parsed.reason);
      }
    },
  );
  if (!useSessionStore.getState().sessions[sessionId] || statusListeners.has(sessionId)) {
    unlisten();
    return;
  }
  statusListeners.set(sessionId, unlisten);
}
