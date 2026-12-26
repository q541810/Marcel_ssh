import { Terminal as XTerm, type ITerminalAddon, type ITheme } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { SerializeAddon } from '@xterm/addon-serialize';
import { WebLinksAddon } from '@xterm/addon-web-links';
import { WebglAddon } from '@xterm/addon-webgl';
import { subscribeTauriEvent, waitForTauriSubscription, type Unsubscribe } from '@/lib/tauriEvent';
import { readText } from '@tauri-apps/plugin-clipboard-manager';
import { sshSendInput, sshResize } from '@/lib/tauri';
import { DEFAULT_TERMINAL_COLORS } from '@/lib/constants';
import { resolveTerminalColors } from '@/lib/terminalTheme';
import { openExternalLink } from '@/lib/externalLinks';
import { buildTerminalFontFamily, onBundledNerdFontReady } from '@/lib/terminalFont';
import {
  attachAltScreenTouchScroll,
  createRemoteScrollForwarder,
} from '@/lib/terminalScrollGesture';
import {
  BackgroundLog,
  HIBERNATE_SWEEP_MS,
  RELEASE_RENDERER_AFTER_MS,
  PendingOutput,
  packSnapshot,
  shouldHibernate,
  unpackSnapshot,
  type PackedSnapshot,
} from '@/lib/terminalHibernation';
import { isUsableFitSize } from '@/lib/terminalFitGuard';
import { registerTerminalSessionView, type TerminalDisconnectKind } from '@/lib/terminalSessionView';
import { useSettingsStore } from '@/stores/settingsStore';
import { attachClickLocate } from './terminalClickLocate';
import { DEBUG_SERVER_PROMPT, isDebugSession } from '@/lib/debugServer';

/**
 * 休眠中的终端。xterm 实例已释放，整份缓冲（含颜色与回滚）以序列化快照的形式
 * 留在内存里；休眠期间到达的输出排在 `pending`，唤醒时接在快照之后写回。
 */
interface SleepState {
  cols: number;
  rows: number;
  /**
   * 休眠前视口顶端的缓冲行号。`null` = 本来就贴着底部（还原后自然跟随新输出）。
   * 用户滚上去看历史时记下它，唤醒后滚回同一处。
   */
  viewportY: number | null;
  pending: PendingOutput;
  /** 低速日志进入休眠后继续观察，突然刷屏或进入交互程序时恢复解析。 */
  log?: BackgroundLog;
  resumeRequested: boolean;
  /** 序列化文本；gzip 完成前用它，完成后置 null。 */
  text: string | null;
  packed: PackedSnapshot | null;
}

interface TerminalRenderer extends ITerminalAddon {
  clearTextureAtlas(): void;
  onContextLoss?: WebglAddon['onContextLoss'];
}

/** 触摸和输入跟随终端，画布可在后台独立释放。 */
export interface TerminalSurface {
  createRenderer(): TerminalRenderer;
  mount(instance: TerminalInstance, term: XTerm): () => void;
}

export interface TerminalInstance {
  surface?: TerminalSurface;
  id: string;
  /** 休眠时为 null；任何访问前先判空，或先 `wake`。 */
  terminal: XTerm | null;
  fitAddon: FitAddon | null;
  serializeAddon: SerializeAddon | null;
  container: HTMLDivElement;
  lastResize?: { cols: number; rows: number };
  unlistenOutput?: Unsubscribe;
  onDataDisposable?: { dispose: () => void };
  /** 未显示或已释放为 undefined，加载失败时保留 xterm 默认渲染器。 */
  renderer?: TerminalRenderer | null;
  /** 只在卸掉画布的后台 DOM 渲染器中合绘同样式的文字。 */
  backgroundJoiner?: number;
  /** 与 xterm 实例无关、随容器存在的监听（右键粘贴、点击聚焦）。 */
  domListeners: Array<() => void>;
  /** 绑在当前 xterm 实例上的监听；休眠释放实例时一并撤掉，唤醒重建时重装。 */
  mountDisposers: Array<() => void>;
  /** Prevents duplicate disconnect banners for the same session lifecycle. */
  disconnectBannerShown?: boolean;
  /** 输入是否被禁用的唯一来源；xterm 实例重建时据此恢复。 */
  stdinDisabled: boolean;
  visible: boolean;
  hiddenSince: number;
  lastActivityAt: number;
  backgroundLog?: BackgroundLog;
  /** SerializeAddon 不保存普通屏幕的滚动区域，固定顶栏或底栏时须保留原终端。 */
  customScrollRegion: boolean;
  sleep: SleepState | null;
  /** 正在进行的休眠冻结流程；唤醒要先等它落定。 */
  hibernating: Promise<boolean> | null;
  waking: Promise<void> | null;
}

export type PasteConfirmCallback = (text: string, sessionId: string) => void;
export type CopyCallback = (terminal: XTerm) => void;
export type PasteConfirmState = { text: string; sessionId: string } | null;
export type PasteConfirmListener = (confirm: PasteConfirmState) => void;

export interface TerminalAppearance {
  lineHeight?: number;
  fontSize: number;
  fontFamily: string;
  theme: ITheme;
}

/** 冻结流程等待 xterm 解析完积压写入的上限；超时就放弃这次休眠。 */
const FLUSH_TIMEOUT_MS = 1500;

/** xterm 5.5 滚屏会经选区刷新重绘隐藏 DOM，display:none 下逐字测宽又无法命中缓存。 */
function joinBackgroundText(terminal: XTerm): number | undefined {
  if (
    typeof terminal.registerCharacterJoiner !== 'function' ||
    typeof terminal.deregisterCharacterJoiner !== 'function'
  ) return;
  // 仅绑定当前 DOM 渲染器自己的测宽节点。结构不匹配时保留默认行为。
  const probes = terminal.element?.querySelectorAll(
    ':scope > .xterm-screen > .xterm-helpers > .xterm-width-cache-measure-container[aria-hidden="true"] > span.xterm-char-measure-element',
  );
  if (!probes?.length) return;
  let pending = false;
  return terminal.registerCharacterJoiner((text) => {
    if (text.length < 2) return [];
    // xterm 同步测完整段后仍把文字留在测宽节点。每轮绘制结束清一次，避免清屏后残留。
    if (!pending) {
      pending = true;
      queueMicrotask(() => {
        pending = false;
        probes.forEach((probe) => {
          const sample = probe.firstChild;
          if (sample instanceof Text && sample === probe.lastChild) sample.data = '';
        });
      });
    }
    return [[0, text.length]];
  });
}

class TerminalInstanceManager {
  private instances = new Map<string, TerminalInstance>();
  private webglReady = false;
  // 探测成功后真正装插件仍可能失败。只跟踪这一个 xterm，不能沿用到休眠后的新实例。
  private webglOptionsChanged = new WeakMap<XTerm, () => boolean>();
  private copyCallback: CopyCallback | null = null;
  private pasteConfirm: PasteConfirmState = null;
  private pasteConfirmListeners: PasteConfirmListener[] = [];
  private appearance: TerminalAppearance | null = null;
  private sweepTimer: ReturnType<typeof setInterval> | null = null;

  setCopyCallback(callback: CopyCallback | null) {
    this.copyCallback = callback;
  }

  getPasteConfirm(): PasteConfirmState {
    return this.pasteConfirm;
  }

  setPasteConfirm(confirm: PasteConfirmState) {
    this.pasteConfirm = confirm;
    for (const listener of this.pasteConfirmListeners) {
      listener(confirm);
    }
  }

  onPasteConfirmChange(listener: PasteConfirmListener): () => void {
    this.pasteConfirmListeners.push(listener);
    return () => {
      const index = this.pasteConfirmListeners.indexOf(listener);
      if (index >= 0) {
        this.pasteConfirmListeners.splice(index, 1);
      }
    };
  }

  /**
   * 当前生效的外观（字号 / 字体栈 / 配色）。组件层把预览与调试主题叠加后的最终值
   * 经 `applyAppearance` 交进来；休眠后重建的终端必须用它，而不是只读设置存档。
   */
  private currentAppearance(): TerminalAppearance {
    if (this.appearance) return this.appearance;
    const settings = useSettingsStore.getState().settings;
    return {
      fontSize: settings.fontSize,
      fontFamily: buildTerminalFontFamily(settings.fontFamily),
      theme: resolveTerminalColors(settings.terminalColors ?? DEFAULT_TERMINAL_COLORS),
    };
  }

  applyAppearance(next: TerminalAppearance) {
    this.appearance = next;
    for (const instance of this.instances.values()) {
      const terminal = instance.terminal;
      if (!terminal) continue;
      terminal.options.fontSize = next.fontSize;
      terminal.options.lineHeight = next.lineHeight ?? 1;
      terminal.options.fontFamily = next.fontFamily;
      terminal.options.theme = next.theme;
      this.webglOptionsChanged.get(terminal)?.();
    }
  }

  create(sessionId: string, surface?: TerminalSurface): TerminalInstance {
    const container = document.createElement('div');
    container.className = surface ? 'absolute inset-0 px-1' : 'absolute inset-0 p-1 cursor-text';
    container.style.display = 'none';

    const now = Date.now();
    const instance: TerminalInstance = {
      id: sessionId,
      surface,
      terminal: null,
      fitAddon: null,
      serializeAddon: null,
      container,
      domListeners: [],
      mountDisposers: [],
      stdinDisabled: false,
      visible: false,
      hiddenSince: now,
      lastActivityAt: now,
      customScrollRegion: false,
      sleep: null,
      hibernating: null,
      waking: null,
    };

    const terminal = this.mountTerminal(instance);

    // Virtual sessions keep the regular renderer and font handling, but have no
    // input handlers or subscriptions to a remote connection.
    if (isDebugSession(sessionId)) {
      terminal.options.disableStdin = true;
      instance.stdinDisabled = true;
      terminal.write(DEBUG_SERVER_PROMPT);
      this.instances.set(sessionId, instance);
      return instance;
    }

    if (!surface) this.attachDesktopMouse(instance);
    // SSH output listener。订阅原语的取消函数是**同步**返回的，所以 destroy()
    // 一定拿得到它；旧写法在 `await listen` 之后才赋值给 instance，destroy 早于
    // resolve（切标签页切得够快就会发生）时这条监听就没人生效回收。
    // 订阅跟着容器走、不跟着 xterm 实例走：休眠期间输出照样收，只是排队不解析。
    this.listenOutput(instance);

    this.instances.set(sessionId, instance);
    this.ensureSweeper();
    return instance;
  }

  private listenOutput(instance: TerminalInstance) {
    instance.unlistenOutput?.();
    instance.unlistenOutput = subscribeTauriEvent<string>(`ssh://output/${instance.id}`, (payload) =>
      this.deliver(instance, payload),
    );
  }

  // A failed Tauri subscription is removed from the shared event registry.
  // Re-register our own handler before allowing a fresh channel to send data.
  async outputReady(instance: TerminalInstance): Promise<boolean> {
    const event = `ssh://output/${instance.id}`;
    const binding = instance.unlistenOutput;
    if (await waitForTauriSubscription(event)) return true;
    if (this.get(instance.id) !== instance) return false;
    if (instance.unlistenOutput === binding) this.listenOutput(instance);
    return waitForTauriSubscription(event);
  }

  private attachDesktopMouse(instance: TerminalInstance) {
    const { container, id: sessionId } = instance;
    const handleContextMenu = (e: MouseEvent) => {
      e.preventDefault();
      readText()
        .then((text) => {
          if (!text) return;
          if (text.includes('\n') || text.includes('\r')) {
            this.setPasteConfirm({ text, sessionId });
          } else {
            return sshSendInput(sessionId, text);
          }
        })
        .catch((err) => {
          console.error('Failed to paste from clipboard:', err);
        });
    };
    container.addEventListener('contextmenu', handleContextMenu);
    instance.domListeners.push(() =>
      container.removeEventListener('contextmenu', handleContextMenu),
    );

    // Focus on click
    const handleClick = () => instance.terminal?.focus();
    container.addEventListener('mousedown', handleClick);
    instance.domListeners.push(() =>
      container.removeEventListener('mousedown', handleClick),
    );
  }

  /**
   * 建一个 xterm 实例并挂上全部"绑在实例上"的东西（渲染器、输入、点击定位、
   * 触摸滚动）。`create` 和唤醒共用，保证休眠前后行为一致。
   */
  private mountTerminal(
    instance: TerminalInstance,
    geometry?: { cols: number; rows: number },
  ): XTerm {
    const sessionId = instance.id;
    const { container } = instance;
    const appearance = this.currentAppearance();

    const terminal = new XTerm({
      theme: appearance.theme,
      fontSize: appearance.fontSize,
      lineHeight: appearance.lineHeight ?? 1,
      fontFamily: appearance.fontFamily,
      cursorBlink: true,
      cursorStyle: 'block',
      allowProposedApi: true,
      scrollback: 10000,
      ...(geometry ?? {}),
    });

    const fitAddon = new FitAddon();
    const serializeAddon = new SerializeAddon();
    const webLinksAddon = new WebLinksAddon((_event, uri) => openExternalLink(uri));

    terminal.loadAddon(fitAddon);
    terminal.loadAddon(serializeAddon);
    terminal.loadAddon(webLinksAddon);
    terminal.open(container);

    instance.terminal = terminal;
    instance.fitAddon = fitAddon;
    instance.serializeAddon = serializeAddon;
    terminal.options.disableStdin = isDebugSession(sessionId) || instance.stdinDisabled;
    this.trackScrollRegion(instance, terminal);

    if (instance.visible) this.ensureRenderer(instance);
    if (instance.surface) {
      instance.mountDisposers.push(instance.surface.mount(instance, terminal));
      return terminal;
    }

    // 内置 Nerd Font 是异步加载的。万一首个图标在它就绪前就被栅格化，缺字会被缓存进
    // 纹理图集，之后一直显示不出图标；就绪后清一次图集并重绘，用正确字形重新栅格化。
    instance.mountDisposers.push(
      onBundledNerdFontReady(() => {
        if (instance.terminal !== terminal) return;
        instance.renderer?.clearTextureAtlas();
        terminal.refresh(0, terminal.rows - 1);
      }),
    );

    if (isDebugSession(sessionId)) return terminal;

    // SSH input
    const onDataDisposable = terminal.onData((data: string) => {
      sshSendInput(sessionId, data).catch((err) => {
        console.error('Failed to send input:', err);
      });
    });
    instance.onDataDisposable = onDataDisposable;

    // Windows Ctrl+C copy (only intercept when selection exists, otherwise pass through to SSH)
    terminal.attachCustomKeyEventHandler((event: KeyboardEvent): boolean => {
      if (
        event.type === 'keydown' &&
        event.ctrlKey &&
        !event.shiftKey &&
        !event.altKey &&
        !event.metaKey &&
        (event.key === 'c' || event.key === 'C')
      ) {
        if (terminal.hasSelection()) {
          this.copyCallback?.(terminal);
          return false;
        }
      }
      return true;
    });

    // Click-to-locate: same semantics as the mobile tap — move the remote
    // shell cursor to the clicked cell when it is on the cursor's screen row.
    // Skipped when the app enabled mouse tracking (vim/htop/tmux handle the
    // click via xterm's mouse protocol) and for drags (text selection).
    const clickLocate = attachClickLocate({
      container,
      getTerminal: () => instance.terminal,
      onLocate: (seq) => {
        sshSendInput(sessionId, seq).catch((err) => {
          console.error('Failed to send input:', err);
        });
      },
    });
    instance.mountDisposers.push(() => clickLocate.dispose());

    // Touch screens (Windows 平板等)：备用屏幕（tmux / vim / less）里 xterm 自己的
    // 触摸路径空转——那里没有回滚缓冲。把这个手势转发成远端认得的滚轮 / 方向键，
    // 与移动端同一条通路。普通缓冲不接管（xterm 原生 follow-finger 照旧）。
    const remoteScroll = createRemoteScrollForwarder(() => instance.terminal);
    const altScreenTouchScroll = attachAltScreenTouchScroll({
      container,
      getTerminal: () => instance.terminal,
      forward: remoteScroll.forward,
    });
    instance.mountDisposers.push(() => altScreenTouchScroll.dispose());

    return terminal;
  }

  /** 让 xterm 负责跨块解析。这里只旁听，返回 false 让原来的指令继续执行。 */
  private trackScrollRegion(instance: TerminalInstance, terminal: XTerm) {
    const reset = () => {
      instance.customScrollRegion = false;
      return false;
    };
    const subscriptions = [
      terminal.parser.registerCsiHandler({ final: 'r' }, (params) => {
        if (terminal.buffer.active.type !== 'normal') return false;
        // DECSTBM 与 xterm 的 setScrollRegion 一致：略过子参数，非法区间沿用旧值。
        const [first, last] = params.filter((p): p is number => typeof p === 'number');
        const top = first || 1;
        const bottom = last && last <= terminal.rows ? last : terminal.rows;
        if (bottom > top) instance.customScrollRegion = top !== 1 || bottom !== terminal.rows;
        return false;
      }),
      // 软复位只影响活动屏幕，硬复位和尺寸变化会重置两个屏幕的滚动区。
      terminal.parser.registerCsiHandler({ intermediates: '!', final: 'p' }, () => {
        if (terminal.buffer.active.type === 'normal') reset();
        return false;
      }),
      terminal.parser.registerEscHandler({ final: 'c' }, reset),
      terminal.onResize(reset),
    ];
    instance.mountDisposers.push(() => subscriptions.forEach((sub) => sub.dispose()));
  }

  /**
   * addon-webgl 0.18 在请求 WebGL2 之前就订阅选项，此时失败无法彻底卸载。
   * 之后仅断线禁用输入就能让图集缓存和闪烁计时器留住整份回滚。
   * 桌面首次挂载前用相同属性探测，立即释放，只记成功，后续终端仍可重试。
   */
  private createWebglRenderer(): WebglAddon | null {
    if (!this.webglReady) {
      const canvas = document.createElement('canvas');
      canvas.width = canvas.height = 1;
      const gl = canvas.getContext('webgl2', { antialias: false, depth: false });
      if (!gl) return null;
      gl.getExtension('WEBGL_lose_context')?.loseContext();
      this.webglReady = true;
    }
    return new WebglAddon();
  }

  private trackFailedWebgl(instance: TerminalInstance, terminal: XTerm) {
    // 除应用的输入和外观设置，远端也可以修改光标和换行模式。
    const keys = [
      'disableStdin', 'fontSize', 'lineHeight', 'fontFamily', 'theme',
      'cursorBlink', 'cursorStyle', 'convertEol',
    ] as const;
    const initial = keys.map((key) => terminal.options[key]);
    let changed = false;
    const check = () => (changed ||= keys.some((key, i) => terminal.options[key] !== initial[i]));
    this.webglOptionsChanged.set(terminal, check);
    // 同一块输出可能先改再改回。每条相关指令执行前看上一条的实际结果，
    // 最后一条由卸载前的 check 兜住。参数、跨块和指令执行仍全部交给 xterm。
    const modes = [{ final: 'h' }, { final: 'l' }, { prefix: '?', final: 'h' }, { prefix: '?', final: 'l' }];
    const subscriptions = [...modes, { intermediates: ' ', final: 'q' }].map((id) =>
      terminal.parser.registerCsiHandler(id, () => {
        check();
        return false;
      }),
    );
    instance.mountDisposers.push(() => subscriptions.forEach((sub) => sub.dispose()));
  }

  /** 画布跟随可见性，输入和输出跟随终端。后台唤醒消化积压时不创建画布。 */
  private ensureRenderer(instance: TerminalInstance) {
    const terminal = instance.terminal;
    if (!terminal || instance.renderer !== undefined) return;
    const joiner = instance.backgroundJoiner;
    if (joiner !== undefined) {
      terminal.deregisterCharacterJoiner(joiner);
      instance.backgroundJoiner = undefined;
    }
    try {
      const renderer = instance.surface ? instance.surface.createRenderer() : this.createWebglRenderer();
      if (renderer) {
        instance.renderer = renderer;
        terminal.loadAddon(renderer);
        renderer.onContextLoss?.(() => {
          if (instance.renderer !== renderer) return;
          if (!instance.surface) this.webglReady = false;
          this.releaseRenderer(instance);
          instance.renderer = null;
        });
        return;
      }
    } catch (err) {
      // 探测成功后也可能临时拿不到上下文。半初始化时不再改动光标选项。
      if (!instance.surface) {
        this.webglReady = false;
        if (instance.renderer) this.trackFailedWebgl(instance, terminal);
      }
      this.releaseRenderer(instance, false);
      console.warn('Terminal renderer unavailable, using the default renderer:', err);
    }
    instance.renderer = null;
    if (joiner !== undefined) {
      // 画布重装失败才会沿用后台 DOM。xterm 5.5 要等恢复可见后才重绘，
      // 先让合绘文本沿用行的默认字距，避免首帧把整段宽度当成每个字的间距。
      const spans = terminal.element?.querySelectorAll<HTMLElement>(
        ':scope > .xterm-screen > .xterm-rows > div > span[style]',
      );
      spans?.forEach((span) => {
        const text = span.firstChild;
        if (text instanceof Text && text === span.lastChild && text.length > 1) {
          span.style.removeProperty('letter-spacing');
        }
      });
      terminal.refresh(0, terminal.rows - 1);
    }
  }

  private releaseRenderer(instance: TerminalInstance, activated = true) {
    const renderer = instance.renderer;
    instance.renderer = undefined;
    // addon-webgl 0.18 卸载时漏停闪烁计时器。重试成功替换仍有焦点的失败标签时，
    // 它会一直引用旧画布。趁插件仍监听选项时停掉它，避免 blur 触发远端焦点报告。
    const terminal = activated && renderer && !instance.surface ? instance.terminal : null;
    const blink = terminal?.options.cursorBlink;
    if (terminal && blink) terminal.options.cursorBlink = false;
    try {
      // xterm 插件自行撤掉画布、事件监听并恢复默认渲染器。
      renderer?.dispose();
      return !!renderer;
    } catch {
      // Already disposed or failed to activate.
      return false;
    } finally {
      // 后台释放画布或丢失 WebGL 上下文时，终端仍会继续使用。
      if (terminal && blink) terminal.options.cursorBlink = true;
    }
  }

  /** 撤掉绑在当前 xterm 实例上的一切并释放它（含 WebGL 上下文）。 */
  private unmountTerminal(instance: TerminalInstance) {
    for (const off of instance.mountDisposers) {
      try {
        off();
      } catch (err) {
        console.error('Failed to detach listener:', err);
      }
    }
    instance.mountDisposers.length = 0;

    instance.onDataDisposable?.dispose();
    instance.onDataDisposable = undefined;

    this.releaseRenderer(instance);

    const terminal = instance.terminal;
    instance.backgroundJoiner = undefined;
    instance.terminal = null;
    instance.fitAddon = null;
    instance.serializeAddon = null;
    // 此时快照已完成、输入已解绑。改过选项的半初始化插件可能已经缓存了终端，
    // 先停掉计时器并丢弃旧缓冲。未改过的不能碰，否则反而会把它放进图集缓存。
    if (terminal && this.webglOptionsChanged.get(terminal)?.()) {
      this.webglOptionsChanged.delete(terminal);
      try {
        terminal.options.cursorBlink = false;
        terminal.reset();
      } catch {
        // 清理失败也要继续 dispose。
      }
    }
    try {
      terminal?.dispose();
    } catch {
      // already disposed
    }
    // xterm 会清掉它自己的节点，但容器本身要留着：监听和挂载位置都在它上面。
    instance.container.replaceChildren();
  }

  /** 收到一段远端输出：醒着就写进 xterm，休眠中就排队。 */
  private deliver(instance: TerminalInstance, text: string) {
    instance.lastActivityAt = Date.now();
    const sleep = instance.sleep;
    if (sleep) {
      sleep.pending.push(text);
      if (sleep.resumeRequested) return;
      if (sleep.pending.needsWake || sleep.log?.observe(text, instance.lastActivityAt) === false) {
        sleep.resumeRequested = true;
        // 写屏障还没结束时直接放弃冻结，避免刚压完又解压。
        if (!instance.terminal) void this.wake(instance.id);
      }
      return;
    }
    if (!instance.visible) {
      instance.backgroundLog ??= new BackgroundLog();
      instance.backgroundLog.observe(text, instance.lastActivityAt);
    }
    instance.terminal?.write(text);
  }

  get(sessionId: string): TerminalInstance | undefined {
    return this.instances.get(sessionId);
  }

  has(sessionId: string): boolean {
    return this.instances.has(sessionId);
  }

  isDormant(sessionId: string): boolean {
    return this.instances.get(sessionId)?.sleep != null;
  }

  attach(sessionId: string, wrapper: HTMLDivElement) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    if (instance.container.parentElement !== wrapper) {
      wrapper.appendChild(instance.container);
    }
  }

  detach(sessionId: string) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    this.setVisible(sessionId, false);
    instance.container.remove();
  }

  /**
   * 显示 / 隐藏。显示一个休眠中的终端会自动唤醒它——任何路径把它亮出来都不会看到
   * 空白；调用方需要在唤醒完成后 fit / 聚焦时，再 `await wake(id)`。
   */
  setVisible(sessionId: string, visible: boolean) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    if (instance.visible && !visible) instance.hiddenSince = Date.now();
    instance.visible = visible;
    instance.container.style.display = visible ? 'block' : 'none';
    if (!visible) return;
    instance.backgroundLog = undefined;
    if (instance.sleep) {
      instance.sleep.resumeRequested = true;
      void this.wake(sessionId);
    }
    // 冻结屏障未完成时 sleep 和原终端同时存在，切回会取消冻结，仍须给原终端装画布。
    this.ensureRenderer(instance);
  }

  /**
   * 按容器当前尺寸 fit。窗口最小化等塌缩状态下（见 `terminalFitGuard`）不动行列数，
   * 返回 false；调用方不需要再区分，`resizeRemoteIfChanged` 看到行列没变自然不发。
   * 桌面终端所有 fit 都走这里，别直接调 `fitAddon.fit()`。
   */
  fit(instance: TerminalInstance): boolean {
    const fitAddon = instance.fitAddon;
    if (!fitAddon || !instance.terminal) return false;
    if (!isUsableFitSize(fitAddon.proposeDimensions())) return false;
    fitAddon.fit();
    return true;
  }

  resizeRemoteIfChanged(instance: TerminalInstance) {
    if (isDebugSession(instance.id)) return;
    const terminal = instance.terminal;
    if (!terminal) return;
    const cols = terminal.cols;
    const rows = terminal.rows;
    if (instance.lastResize?.cols === cols && instance.lastResize?.rows === rows) return;
    instance.lastResize = { cols, rows };
    sshResize(instance.id, cols, rows).catch(() => {});
  }

  /**
   * 把一个后台终端冻结成内存快照并释放 xterm。返回是否真的进入了休眠。
   *
   * 以下情况不休眠（返回 false）：正在显示、调试虚拟会话、处于备用屏幕
   * （vim / tmux / htop 的画面序列化不回来）、自定义滚动区域、有选区。
   */
  hibernate(sessionId: string, log?: BackgroundLog): Promise<boolean> {
    const instance = this.instances.get(sessionId);
    if (!instance) return Promise.resolve(false);
    if (instance.hibernating) return instance.hibernating;
    if (!this.canHibernate(instance)) return Promise.resolve(false);
    const run = this.freeze(instance, log).finally(() => {
      instance.hibernating = null;
    });
    instance.hibernating = run;
    return run;
  }

  private canHibernate(instance: TerminalInstance): boolean {
    const terminal = instance.terminal;
    if (!terminal || !instance.serializeAddon) return false;
    if (instance.sleep || isDebugSession(instance.id)) return false;
    return this.canSnapshot(instance, terminal);
  }

  private async freeze(instance: TerminalInstance, log?: BackgroundLog): Promise<boolean> {
    const terminal = instance.terminal;
    const serializeAddon = instance.serializeAddon;
    if (!terminal || !serializeAddon) return false;

    // 先立休眠标记：从这一刻起新到的输出排队而不是写进 xterm，快照因此不会被
    // 冻结过程中的写入搅乱，也不会漏掉任何一段。
    const sleep: SleepState = {
      cols: terminal.cols,
      rows: terminal.rows,
      viewportY: null,
      pending: new PendingOutput(),
      log,
      resumeRequested: false,
      text: null,
      packed: null,
    };
    instance.sleep = sleep;

    // 空写入是屏障：回调触发时，它之前入队的数据都已解析进缓冲。
    const flushed = await new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => resolve(false), FLUSH_TIMEOUT_MS);
      try {
        terminal.write('', () => {
          clearTimeout(timer);
          resolve(true);
        });
      } catch {
        clearTimeout(timer);
        resolve(false);
      }
    });

    const stillOurs =
      this.instances.get(instance.id) === instance &&
      instance.terminal === terminal &&
      instance.sleep === sleep;
    if (!stillOurs) return false; // 期间被销毁 / 被唤醒，那边已经接管了善后

    // 先前入队的切屏或滚动区指令到此才保证已解析，必须重新检查快照条件。
    if (!flushed || sleep.resumeRequested || !this.canSnapshot(instance, terminal)) {
      this.abortFreeze(instance, terminal, sleep);
      return false;
    }

    // 屏障已过，缓冲是最终状态：此刻的视口位置才是要保留的那个。
    const active = terminal.buffer.active;
    sleep.viewportY = active.viewportY < active.baseY ? active.viewportY : null;

    let text: string;
    try {
      text = serializeAddon.serialize();
    } catch (err) {
      console.warn('Terminal snapshot failed, keeping the terminal awake:', err);
      this.abortFreeze(instance, terminal, sleep);
      return false;
    }

    this.unmountTerminal(instance);
    sleep.text = text;
    void packSnapshot(text).then((packed) => {
      // 压缩期间可能已被唤醒：只有这份休眠还当着前，才用压缩结果替换明文。
      if (instance.sleep === sleep && sleep.text === text) {
        sleep.packed = packed;
        sleep.text = null;
      }
    });
    return true;
  }

  private canSnapshot(instance: TerminalInstance, terminal: XTerm): boolean {
    if (instance.visible || instance.customScrollRegion) return false;
    if (terminal.buffer.active.type !== 'normal') return false;
    return !terminal.hasSelection();
  }

  /** 放弃这次冻结：把排队的输出按序写回，终端原样继续。 */
  private abortFreeze(instance: TerminalInstance, terminal: XTerm, sleep: SleepState) {
    instance.sleep = null;
    for (const chunk of sleep.pending.take()) terminal.write(chunk);
  }

  /** 休眠中则重建 xterm 并还原；醒着则什么都不做。可重复、可并发调用。 */
  async wake(sessionId: string): Promise<void> {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    if (instance.hibernating) await instance.hibernating;
    if (!instance.sleep) return;
    if (!instance.waking) {
      instance.waking = this.restore(instance).finally(() => {
        instance.waking = null;
      });
    }
    return instance.waking;
  }

  private async restore(instance: TerminalInstance): Promise<void> {
    const sleep = instance.sleep;
    if (!sleep) return;

    let snapshot = sleep.text ?? '';
    if (sleep.text === null && sleep.packed) {
      try {
        snapshot = await unpackSnapshot(sleep.packed);
      } catch (err) {
        // 快照坏了就只剩休眠期间的新输出；历史丢失但终端要能继续用。
        console.error('Failed to unpack terminal snapshot:', err);
        snapshot = '';
      }
    }
    if (this.instances.get(instance.id) !== instance || instance.sleep !== sleep) return;

    // 从这里到清休眠标记之间不能有 await：解压期间到的输出都在 pending 里，
    // 同一个 tick 内排空并清标记，之后的输出直接写进新实例，顺序不会乱。
    const terminal = this.mountTerminal(instance, { cols: sleep.cols, rows: sleep.rows });
    // 快照解析完的瞬间滚回休眠前的位置，排在它后面的休眠期输出再进来时，xterm 会
    // 当作"用户正在看历史"处理——视口留在原处，缓冲写满被裁掉旧行时也跟着修正，
    // 和这个终端从没休眠过的行为一致。贴底的终端不用管，它本来就跟随新输出。
    const viewportY = sleep.viewportY;
    if (snapshot) {
      terminal.write(
        snapshot,
        viewportY === null ? undefined : () => terminal.scrollToLine(viewportY),
      );
    }
    for (const chunk of sleep.pending.take()) terminal.write(chunk);
    instance.sleep = null;
    instance.backgroundLog = undefined;
    instance.lastActivityAt = Date.now();
    // 积压触发的后台唤醒也有一段缓冲时间，避免刚恢复就再次压缩。
    if (!instance.visible) instance.hiddenSince = instance.lastActivityAt;
  }

  /** 扫一遍，把静默够久的后台终端冻结。定时器和测试都走它。 */
  async sweepIdle(now: number = Date.now()) {
    for (const instance of this.instances.values()) {
      const terminal = instance.terminal;
      if (!terminal || instance.sleep) continue;
      if (!instance.visible && instance.renderer && now - instance.hiddenSince >= RELEASE_RENDERER_AFTER_MS) {
        if (this.releaseRenderer(instance)) instance.backgroundJoiner = joinBackgroundText(terminal);
      }
      const log = instance.backgroundLog?.isSlowLog(now) ? instance.backgroundLog : undefined;
      if (
        shouldHibernate({
          visible: instance.visible,
          awake: instance.terminal !== null && instance.sleep === null,
          scrollbackCells: terminal.cols * terminal.buffer.active.baseY,
          hiddenSince: instance.hiddenSince,
          lastActivityAt: instance.lastActivityAt,
          slowLog: !!log,
          now,
        })
      ) {
        // 逐个等待写屏障，避免多个大缓冲同一批冻结，期间新来的输出仍能阻止下一个休眠。
        await this.hibernate(instance.id, log);
      }
    }
  }

  private ensureSweeper() {
    if (this.sweepTimer !== null) return;
    this.sweepTimer = setInterval(() => this.sweepIdle(), HIBERNATE_SWEEP_MS);
  }

  private stopSweeperIfIdle() {
    if (this.instances.size > 0 || this.sweepTimer === null) return;
    clearInterval(this.sweepTimer);
    this.sweepTimer = null;
  }

  destroy(sessionId: string) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;

    for (const off of instance.domListeners) {
      try {
        off();
      } catch (err) {
        console.error('Failed to detach listener:', err);
      }
    }
    instance.domListeners.length = 0;

    if (instance.unlistenOutput) {
      instance.unlistenOutput();
    }
    this.unmountTerminal(instance);
    instance.sleep = null;
    instance.container.remove();

    this.instances.delete(sessionId);
    this.stopSweeperIfIdle();
  }

  destroyAll() {
    for (const sessionId of [...this.instances.keys()]) {
      this.destroy(sessionId);
    }
  }

  getAll(): IterableIterator<[string, TerminalInstance]> {
    return this.instances.entries();
  }

  getIds(): string[] {
    return Array.from(this.instances.keys());
  }

  /** Write local (non-SSH) text into the terminal. No-op if instance is gone. */
  writeLocal(sessionId: string, text: string) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    instance.lastActivityAt = Date.now();
    if (instance.sleep) {
      instance.sleep.pending.push(text);
      return;
    }
    try {
      instance.terminal?.write(text);
    } catch {
      // Instance may be mid-dispose
    }
  }

  setStdinEnabled(sessionId: string, enabled: boolean) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    instance.stdinDisabled = isDebugSession(sessionId) || !enabled;
    if (!instance.terminal) return; // 休眠中：记下来，重建时恢复
    try {
      instance.terminal.options.disableStdin = instance.stdinDisabled;
      this.webglOptionsChanged.get(instance.terminal)?.();
    } catch {
      // Instance may be mid-dispose
    }
  }

  /**
   * Append a disconnect/error banner once per disconnect cycle, and disable input.
   * Safe when the xterm instance is already destroyed (no-op).
   */
  showDisconnectBanner(
    sessionId: string,
    kind: TerminalDisconnectKind,
    detail: string,
  ) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    if (instance.disconnectBannerShown) {
      this.setStdinEnabled(sessionId, false);
      return;
    }
    instance.disconnectBannerShown = true;
    this.setStdinEnabled(sessionId, false);

    const title =
      kind === 'error'
        ? '--- 连接失败 ---'
        : kind === 'manual'
          ? '--- 已断开连接 ---'
          : '--- 连接已断开 ---';
    const safeDetail = detail.trim() || (kind === 'error' ? '未知错误' : '连接已关闭');
    // Red title + gray detail, looks like terminal output
    const retry = instance.surface ? '顶部的重连按钮' : 'SSH 会话标签上的重试按钮';
    const banner =
      `\r\n\x1b[31m${title}\x1b[0m\r\n` +
      `\x1b[90m详细信息：${safeDetail}\x1b[0m\r\n` +
      `\x1b[90m若您想要尝试重新连接，请点击${retry}\x1b[0m\r\n`;
    this.writeLocal(sessionId, banner);
  }

  /**
   * Enter reconnecting: keep stdin off, allow a new banner if reconnect fails.
   * Does not write any text (history stays intact).
   */
  prepareReconnect(sessionId: string) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    instance.disconnectBannerShown = false;
    this.setStdinEnabled(sessionId, false);
  }

  /** Clear banner flag and re-enable stdin after a successful reconnect. */
  onReconnected(sessionId: string) {
    const instance = this.instances.get(sessionId);
    if (!instance) return;
    instance.disconnectBannerShown = false;
    if (isDebugSession(sessionId) && instance.terminal) {
      instance.terminal.reset();
      instance.terminal.write(DEBUG_SERVER_PROMPT);
    }
    this.setStdinEnabled(sessionId, true);
  }
}

export const terminalInstanceManager = new TerminalInstanceManager();

// 终端实例可以比 React 视图活得久，登记跟随管理器而不跟随组件挂载。
registerTerminalSessionView({
  release: (id) => terminalInstanceManager.destroy(id),
  prepareReconnect: (id) => terminalInstanceManager.prepareReconnect(id),
  onReconnected: (id) => terminalInstanceManager.onReconnected(id),
  showDisconnectBanner: (id, kind, detail) => terminalInstanceManager.showDisconnectBanner(id, kind, detail),
  setStdinEnabled: (id, enabled) => terminalInstanceManager.setStdinEnabled(id, enabled),
  isAlternateScreen: (id) => terminalInstanceManager.get(id)?.terminal?.buffer.active.type === 'alternate',
  focus: (id) => {
    const instance = terminalInstanceManager.get(id);
    if (!instance?.surface) instance?.terminal?.focus();
  },
});
