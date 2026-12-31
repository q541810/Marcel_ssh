/** 终端宿主向会话状态和文件导航提供的操作。没有宿主时，视图操作可以略过。 */
export interface TerminalSessionView {
  release(sessionId: string): void;
  prepareReconnect(sessionId: string): void;
  onReconnected(sessionId: string): void;
  showDisconnectBanner(sessionId: string, kind: TerminalDisconnectKind, detail: string): void;
  setStdinEnabled(sessionId: string, enabled: boolean): void;
  isAlternateScreen(sessionId: string): boolean;
  /** 只读当前可见终端的选区，不能拿回整屏、回滚区或休眠快照。 */
  selection?(sessionId: string): string | undefined;
  focus(sessionId: string): void;
}

export type TerminalDisconnectKind = 'disconnected' | 'error' | 'manual';

let current: TerminalSessionView | undefined;

export function registerTerminalSessionView(view: TerminalSessionView): () => void {
  current = view;
  return () => {
    if (current === view) current = undefined;
  };
}

export function getTerminalSessionView(): TerminalSessionView | undefined {
  return current;
}
