import type { Terminal } from '@xterm/xterm';
import type { BackgroundLog, PackedSnapshot, PendingOutput } from '@/lib/terminalHibernation';

/** 从冻结屏障到重放完成都保留这份状态，锁住旧行列数。 */
export interface SleepState {
  cols: number;
  rows: number;
  /** 贴底时让 xterm 自然跟随新输出，否则在快照解析完、积压输出写入前滚回此行。 */
  viewportY: number | null;
  pending: PendingOutput;
  /** 积压已交给 xterm 的写入队列，后续输出可直接接在它后面。 */
  replayingPending?: boolean;
  /** 低速日志休眠还需监测流量，刷屏时提前唤醒。 */
  log?: BackgroundLog;
  resumeRequested: boolean;
  /** 序列化文本，gzip 完成后只留压缩字节。 */
  text: string | null;
  packed: PackedSnapshot | null;
  /** 销毁终端时，xterm 可能不再调用写入回调。 */
  cancelWrite?: () => void;
}

// xterm 5.5 公开 API 只能监听完整指令。只读解析器状态，避免另写一份跨块解析器。
interface ParserHost {
  _core?: {
    _inputHandler?: { _parser?: { currentState: number; initialState: number } };
  };
}

/** 冻结前等原终端解析已入队的输出。超时就保留原终端，不能在重放途中超时放开尺寸。 */
export function flushForSnapshot(terminal: Terminal, sleep: SleepState): Promise<boolean> {
  return new Promise((resolve) => {
    const finish = (ready: boolean) => {
      // 超时后旧屏障也可能回调，不能清掉放弃冻结时新装的取消函数。
      if (sleep.cancelWrite !== cancel) return;
      clearTimeout(timer);
      sleep.cancelWrite = undefined;
      resolve(ready);
    };
    const cancel = () => finish(false);
    const timer = setTimeout(cancel, 1500);
    sleep.cancelWrite = cancel;
    try {
      terminal.write('', () => {
        // 空写完成只表示块已解析。跨块 CSI / OSC 等可能还在等后半截，SerializeAddon 不保存它。
        const parser = (terminal as ParserHost)._core?._inputHandler?._parser;
        finish(!parser || parser.currentState === parser.initialState);
      });
    } catch {
      cancel();
    }
  });
}

/** 用最后一块的回调确认整批解析完。销毁实例时取消等待，不要求 xterm 再回调。 */
function writeBatch(terminal: Terminal, sleep: SleepState, chunks: string[]): Promise<void> {
  return new Promise((resolve) => {
    sleep.cancelWrite = () => {
      sleep.cancelWrite = undefined;
      resolve();
    };
    const last = chunks.length - 1;
    for (let i = 0; i < last; i++) terminal.write(chunks[i]);
    terminal.write(chunks[last], resolve);
  });
}

/** 唤醒时先恢复快照。冻结中断时仍用原终端，两条路径都等积压按原尺寸解析完。 */
export async function replayTerminalOutput(terminal: Terminal, sleep: SleepState, snapshot?: string) {
  if (snapshot !== undefined) {
    await writeBatch(terminal, sleep, [snapshot]);
    if (!sleep.cancelWrite) return;
    if (sleep.viewportY !== null) terminal.scrollToLine(sleep.viewportY);
  }
  // 取固定一批，之后直接接到 xterm 队尾，避免持续输出让唤醒一直等不到结束。
  const chunks = sleep.pending.take();
  sleep.replayingPending = true;
  if (chunks.length) {
    await writeBatch(terminal, sleep, chunks);
    // 大批积压分帧解析，期间新到的输出可能尚未解析。只在末块后补一次屏障，
    // 把已接到队尾的那部分也留在旧宽度，后续实时输出不再延长唤醒等待。
    if (sleep.cancelWrite) await writeBatch(terminal, sleep, ['']);
  }
  sleep.cancelWrite = undefined;
}
