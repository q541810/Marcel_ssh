import { useEffect, useMemo } from 'react';
import { Loader2, Zap } from 'lucide-react';
import TerminalPluginToolbar from '@/components/terminal/TerminalPluginToolbar';
import { commandsForConnection, useQuickCommandStore } from '@/stores/quickCommandStore';
import { getErrorMessage } from '@/lib/errors';
import {
  resolveMobileQuickCommands,
  toExecutableQuickCommand,
  type MobileQuickCommand,
} from './quickCommands';

interface MobileQuickCommandBarProps {
  /** Override list (tests / custom). Default: store + fallback defaults. */
  commands?: readonly MobileQuickCommand[];
  /** Saved-connection id for per-host quick commands when available. */
  sessionKey?: string | null;
  /** Live session id — required to execute through the store. */
  sessionId: string | null;
  /** Reload store on re-show — settings management may have loaded global-only. */
  visible?: boolean;
  linux?: boolean;
  onError?: (message: string) => void;
}

export default function MobileQuickCommandBar({
  commands: commandsProp,
  sessionKey = null,
  sessionId,
  visible = true,
  linux = false,
  onError,
}: MobileQuickCommandBarProps) {
  const storeCommands = useQuickCommandStore((s) => commandsForConnection(s, sessionKey));
  const executingId = useQuickCommandStore((s) => sessionId ? s.executingBySession[sessionId] : null);
  const load = useQuickCommandStore((s) => s.load);
  const execute = useQuickCommandStore((s) => s.execute);

  useEffect(() => {
    if (commandsProp || !visible) return;
    void load(sessionKey);
  }, [commandsProp, load, sessionKey, visible]);

  const commands = useMemo(
    () => commandsProp ?? resolveMobileQuickCommands(storeCommands, linux),
    [commandsProp, storeCommands, linux],
  );

  const handleRun = (cmd: MobileQuickCommand) => {
    if (!sessionId || executingId) return;
    // store.execute 落完 store 错误后原样 rethrow（抛的是结构化 AppError 对象，
    // 不是 Error），onError 是 MobileTerminalHost 的 setIoError —— 直接 String()
    // 会让用户看到 "[object Object]"。与桌面 QuickCommandPanel 一样走 getErrorMessage。
    void execute(toExecutableQuickCommand(cmd), sessionId).catch((err) => {
      onError?.(getErrorMessage(err));
    });
  };

  const toolbar = visible && sessionId ? <TerminalPluginToolbar /> : null;
  if (commands.length === 0) return toolbar;

  return (
    <div className="mono-phone-commands flex flex-shrink-0 gap-1.5 overflow-x-auto border-t border-edge-subtle bg-surface/80 px-2 py-1.5 [scrollbar-width:none]">
      <Zap size={16} className="mono-phone-icon" aria-hidden="true" />
      {toolbar}
      {commands.map((cmd) => {
        const running = executingId === cmd.id;
        return (
          <button
            key={cmd.id}
            type="button"
            // Don't steal focus from the terminal (keeps soft keyboard open).
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => handleRun(cmd)}
            disabled={!sessionId || (executingId != null && !running)}
            className={`flex flex-shrink-0 items-center gap-1.5 rounded-full border px-3 py-1.5 text-meta pressable disabled:opacity-50 ${
              running
                ? 'border-indigo-500 bg-indigo-500/15 text-indigo-300'
                : 'border-edge bg-fill text-fg active:bg-state-mid'
            }`}
          >
            {running && <Loader2 className="h-3 w-3 animate-spin" />}
            {cmd.label}
            {cmd.lines.length > 1 && (
              <span className="text-caption text-fg-tertiary">
                ×{cmd.lines.length}
              </span>
            )}
          </button>
        );
      })}
    </div>
  );
}
