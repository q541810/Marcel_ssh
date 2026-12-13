import { create } from 'zustand';
import type { QuickCommand, QuickCommandInput, QuickCommandPatch } from '@/lib/types';
import * as tauri from '@/lib/tauri';
import { getErrorMessage } from '@/lib/errors';

interface QuickCommandState {
  commands: QuickCommand[];
  loading: boolean;
  error: string | null;
  executingBySession: Record<string, string>;
  lastSessionKey: string | null;
  /** `silent`：后台静默刷新（跨设备同步落地后用），不翻 loading。 */
  load: (sessionKey?: string | null, opts?: { silent?: boolean }) => Promise<void>;
  add: (input: QuickCommandInput) => Promise<void>;
  update: (id: string, patch: QuickCommandPatch) => Promise<void>;
  delete: (id: string) => Promise<void>;
  execute: (command: QuickCommand, sessionId: string) => Promise<void>;
}

const emptyCommands: QuickCommand[] = [];
let loadRevision = 0;

/** 切换连接后的第一帧还没有运行加载 effect，不能显示上一台机器的快捷命令。 */
export function commandsForConnection(state: QuickCommandState, key?: string | null) {
  return state.lastSessionKey === (key ?? null) ? state.commands : emptyCommands;
}

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

function normalizeCommandLine(command: string): string {
  return command.endsWith('\n') || command.endsWith('\r') ? command : `${command}\n`;
}

export const useQuickCommandStore = create<QuickCommandState>((set, get) => ({
  commands: [],
  loading: false,
  error: null,
  executingBySession: {},
  lastSessionKey: null,

  load: async (sessionKey?: string | null, opts?: { silent?: boolean }) => {
    const key = sessionKey ?? null;
    const revision = ++loadRevision;
    set((state) => ({
      lastSessionKey: key,
      commands: commandsForConnection(state, key),
      ...(opts?.silent ? {} : { loading: true, error: null }),
    }));
    try {
      const commands = await tauri.quickCommandList(key);
      if (revision === loadRevision) set({ commands });
    } catch (err) {
      if (revision === loadRevision) set({ error: getErrorMessage(err) });
    } finally {
      if (revision === loadRevision && get().loading) set({ loading: false });
    }
  },

  add: async (input: QuickCommandInput) => {
    const created = await tauri.quickCommandAdd(input);
    if (created.scope === 'session' && created.sessionKey !== get().lastSessionKey) return;
    set((state) => ({ commands: [...state.commands, created], error: null }));
  },

  update: async (id: string, patch: QuickCommandPatch) => {
    await tauri.quickCommandUpdate(id, patch);
    const sessionKey = get().lastSessionKey;
    await get().load(sessionKey);
  },

  delete: async (id: string) => {
    await tauri.quickCommandDelete(id);
    set((state) => ({
      commands: state.commands.filter((cmd) => cmd.id !== id),
      error: null,
    }));
  },

  execute: async (command: QuickCommand, sessionId: string) => {
    if (get().executingBySession[sessionId]) return;
    const key = get().lastSessionKey;
    const lines = command.commands.map((cmd) => cmd.trim()).filter(Boolean);
    if (lines.length === 0) return;

    set((state) => ({
      executingBySession: { ...state.executingBySession, [sessionId]: command.id },
      error: null,
    }));
    try {
      for (let i = 0; i < lines.length; i += 1) {
        const isLast = i === lines.length - 1;
        // 仅插入模式：最后一行不追加换行，不自动回车执行，便于手动改参数
        const line =
          command.insertOnly && isLast ? lines[i] : normalizeCommandLine(lines[i]);
        await tauri.sshSendInput(sessionId, line);
        if (i < lines.length - 1 && command.intervalMs > 0) {
          await sleep(command.intervalMs);
        }
      }
    } catch (err) {
      if (key === get().lastSessionKey) set({ error: getErrorMessage(err) });
      throw err;
    } finally {
      set((state) => {
        const executingBySession = { ...state.executingBySession };
        delete executingBySession[sessionId];
        return { executingBySession };
      });
    }
  },
}));
