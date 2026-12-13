import type { QuickCommand } from '@/lib/types';

export interface MobileQuickCommand {
  id: string;
  label: string;
  /** All command lines — executed sequentially with intervalMs between them. */
  lines: string[];
  intervalMs: number;
  /** 仅插入内容（最后一行不回车），不自动执行 */
  insertOnly: boolean;
}

/** Fallback when store empty / load failed — still usable offline. */
function shortcut(id: string, command: string, label = command): MobileQuickCommand {
  return { id, label, lines: [command], intervalMs: 0, insertOnly: false };
}

const list = shortcut('ls', 'ls -la');
const up = shortcut('cd-up', 'cd ..');
const pwd = shortcut('pwd', 'pwd');

export const MOBILE_DEFAULT_QUICK_COMMANDS: readonly MobileQuickCommand[] = [
  list,
  up,
  shortcut('git-status', 'git status'),
  pwd,
  shortcut('htop', 'htop'),
];

// Debian 最小镜像没有预装 git 或 htop。自定义命令始终优先。
const LINUX_QUICK_COMMANDS: readonly MobileQuickCommand[] = [
  list,
  up,
  shortcut('downloads', 'cd ~/Downloads', '下载目录'),
  pwd,
  shortcut('disk', 'df -h .', '剩余空间'),
];

/** Map desktop QuickCommand store items to mobile chips, keeping every line. */
export function mapStoreQuickCommands(
  commands: ReadonlyArray<{
    id: string;
    name: string;
    commands: string[];
    intervalMs: number;
    insertOnly?: boolean;
  }>,
): MobileQuickCommand[] {
  return commands
    .map((cmd) => {
      const lines = cmd.commands.map((c) => c.trim()).filter(Boolean);
      if (lines.length === 0) return null;
      return {
        id: cmd.id,
        label: cmd.name.trim() || lines[0],
        lines,
        intervalMs: cmd.intervalMs,
        insertOnly: cmd.insertOnly ?? false,
      };
    })
    .filter((c): c is MobileQuickCommand => c != null);
}

export function resolveMobileQuickCommands(
  storeCommands: ReadonlyArray<{
    id: string;
    name: string;
    commands: string[];
    intervalMs: number;
    insertOnly?: boolean;
  }>,
  linux = false,
): readonly MobileQuickCommand[] {
  const mapped = mapStoreQuickCommands(storeCommands);
  if (mapped.length) return mapped;
  return linux ? LINUX_QUICK_COMMANDS : MOBILE_DEFAULT_QUICK_COMMANDS;
}

/** Adapt a chip back to the QuickCommand shape `quickCommandStore.execute` expects. */
export function toExecutableQuickCommand(
  chip: MobileQuickCommand,
): QuickCommand {
  return {
    id: chip.id,
    scope: 'global',
    sessionKey: null,
    name: chip.label,
    commands: chip.lines,
    intervalMs: chip.intervalMs,
    insertOnly: chip.insertOnly,
    createdAt: '',
    updatedAt: '',
  };
}
