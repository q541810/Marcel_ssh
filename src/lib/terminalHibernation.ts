/**
 * 终端休眠的纯逻辑：快照打包、休眠期输出缓冲、何时该休眠的判定。
 *
 * 背景：xterm 的回滚缓冲每个单元格占 12 字节，200 列写满 10000 行约 24 MB；多个
 * 标签都写满就是几百 MB。后台标签没人看，却一直占着。休眠 = 把整份缓冲（含颜色
 * 与回滚）序列化后 gzip 存在内存里，释放 xterm 实例与它的 WebGL 上下文；切回时
 * 重建并原样写回。实测（200 列、10040 行彩色日志）：序列化 ≈67 ms、gzip ≈26 ms、
 * 体积 79 KB（最坏的逐字符变色也只有 2.2 MB）、还原 ≈50 ms，文本与前景色逐行一致。
 * 所以不落盘——体积小到没必要，也就没有终端内容明文留在磁盘上的问题。
 *
 * 这里只放与 xterm / DOM 无关的部分，便于单测；生命周期编排在
 * `components/terminal/TerminalInstanceManager.ts`。
 */

/** 小缓冲仍等整分钟，快速来回切标签不重建 xterm。 */
export const HIBERNATE_AFTER_MS = 60_000;

/** 隐藏一段时间后可以单独撤掉画布，保留解析、选区和输入。 */
export const RELEASE_RENDERER_AFTER_MS = 15_000;
const LARGE_SCROLLBACK_BYTES = 4 * 1024 * 1024;
const LARGE_BUFFER_QUIET_MS = 5_000;

/** 休眠期间积压的输出超过这个字符数就提前唤醒，避免后台缓冲无限涨。 */
export const PENDING_WAKE_CHARS = 1024 * 1024;

/** 扫描间隔与大缓冲静默窗口对齐，以免总在周期性日志刚写完时扫描。 */
export const HIBERNATE_SWEEP_MS = LARGE_BUFFER_QUIET_MS;

// 低速日志按 5 秒一段计数。限制块数和行数，避免把大量短行或逐字刷新的程序当作低速日志。
const LOG_WINDOW_CHARS = 8 * 1024;
const LOG_WINDOW_CHUNKS = 32;
const LOG_WINDOW_LINES = 32;

// 只放行普通文本、制表、换行和完整的 SGR 配色。遇到查询、切屏、光标移动或半截
// 控制序列，交回 xterm 处理。不能把可能等待终端应答的指令留在休眠队列里。
// eslint-disable-next-line no-control-regex
const OTHER_CONTROLS = /(?!\t|\r\n|\n|\x1b\[[0-9;:]*m)\p{Cc}/u;

/** 不论如何进入休眠，都只延后解析已知无需应答的日志文本。半截指令也立即唤醒。 */
export function isPassiveOutput(text: string): boolean {
  return !OTHER_CONTROLS.test(text);
}

/** 只记后台流量和换行边界，不另存终端文本。 */
export class BackgroundLog {
  private windowStart = -Infinity;
  private chars = 0;
  private chunks = 0;
  private lines = 0;
  private slowSince?: number;
  private lastLineAt = -Infinity;

  /** 返回 false 时，已经因低速日志休眠的终端也要立刻恢复解析。 */
  observe(text: string, now: number): boolean {
    if (now - this.windowStart >= HIBERNATE_SWEEP_MS || now < this.windowStart) {
      this.windowStart = now;
      this.chars = this.chunks = this.lines = 0;
    }
    this.chars += text.length;
    this.chunks++;
    if (this.chars <= LOG_WINDOW_CHARS && this.chunks <= LOG_WINDOW_CHUNKS) {
      for (let i = text.indexOf('\n'); i >= 0; i = text.indexOf('\n', i + 1)) {
        if (++this.lines > LOG_WINDOW_LINES) break;
      }
      if (this.lines <= LOG_WINDOW_LINES && isPassiveOutput(text)) {
        this.slowSince ??= now;
        this.lastLineAt = text.endsWith('\n') ? now : -Infinity;
        return true;
      }
    }
    this.slowSince = undefined;
    return false;
  }

  /** 已停更的走原静默规则。仍在输出时，至少连续观察 15 秒，且只在换行处冻结。 */
  isSlowLog(now: number): boolean {
    return (
      this.slowSince !== undefined &&
      now - this.slowSince >= RELEASE_RENDERER_AFTER_MS &&
      now >= this.lastLineAt &&
      now - this.lastLineAt < LARGE_BUFFER_QUIET_MS
    );
  }
}

export interface HibernationCandidate {
  /** 当前是否在屏幕上显示。 */
  visible: boolean;
  /** 实例是否正醒着（有 xterm、没在休眠或休眠流程中）。 */
  awake: boolean;
  /** 被切走的时刻；可见时无意义。 */
  hiddenSince: number;
  /** 最近一次收到输出（含本地横幅）的时刻。 */
  lastActivityAt: number;
  /** 当前回滚区的格子数，不含屏上内容。 */
  scrollbackCells: number;
  slowLog?: boolean;
  now: number;
}

/** 大回滚每格 12 字节。低速日志多等到隐藏满一分钟，持续刷屏时仍由原终端解析。 */
export function shouldHibernate(c: HibernationCandidate): boolean {
  if (c.visible || !c.awake) return false;
  if (c.scrollbackCells * 12 >= LARGE_SCROLLBACK_BYTES) {
    if (c.slowLog && c.now - c.hiddenSince >= HIBERNATE_AFTER_MS) return true;
    return (
      c.now - c.hiddenSince >= RELEASE_RENDERER_AFTER_MS &&
      c.now - c.lastActivityAt >= LARGE_BUFFER_QUIET_MS
    );
  }
  const quietSince = Math.max(c.hiddenSince, c.lastActivityAt);
  return c.now - quietSince >= HIBERNATE_AFTER_MS;
}

/**
 * 休眠期间到达的输出。保持到达顺序，唤醒时按序写回快照之后。
 * 只记数不解析：休眠期间不应该有任何终端状态在变化。
 */
export class PendingOutput {
  private chunks: string[] = [];
  private total = 0;

  push(text: string): void {
    if (!text) return;
    this.chunks.push(text);
    this.total += text.length;
  }

  /** 累计字符数（UTF-16 单元），用来判定是否该提前唤醒。 */
  get chars(): number {
    return this.total;
  }

  /** 很多细碎的小块也会占内存，切回时逐块回放还会拖慢首次输入。 */
  get needsWake(): boolean {
    return this.total > PENDING_WAKE_CHARS || this.chunks.length >= 4096;
  }

  get isEmpty(): boolean {
    return this.chunks.length === 0;
  }

  /** 取走全部并清空；返回的块保持到达顺序。 */
  take(): string[] {
    const out = this.chunks;
    this.chunks = [];
    this.total = 0;
    return out;
  }
}

export { packSnapshot, unpackSnapshot, type PackedSnapshot } from './textSnapshot';
