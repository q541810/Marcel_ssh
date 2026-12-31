// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/**
 * 休眠 / 唤醒的编排测试。xterm 换成一个最小替身：write 异步入队（和真的一样，
 * 靠回调确认解析完成），序列化 = 已解析写入的拼接。这样能钉住的是**顺序与竞态**：
 * 冻结期间到达的输出、唤醒期间到达的输出、期间被切到前台 / 销毁，都不能丢也不能乱序。
 * 序列化与还原对真 xterm 的保真度，在实现时用真实 xterm 5.5 + addon-serialize 0.13 验证过。
 */
const h = vi.hoisted(() => {
  class FakeTerminal {
    static all: FakeTerminal[] = [];
    cols: number;
    rows: number;
    options: Record<string, unknown>;
    element = document.createElement('div');
    probe = document.createElement('span');
    content = '';
    disposed = false;
    selection = false;
    parser = {
      registerCsiHandler: () => ({ dispose() {} }),
      registerEscHandler: () => ({ dispose() {} }),
    };
    onResize() {
      return { dispose() {} };
    }
    registerCharacterJoiner = vi.fn((_join: (text: string) => [number, number][]) => 0);
    deregisterCharacterJoiner = vi.fn((_id: number) => {});
    buffer = { active: { type: 'normal' as 'normal' | 'alternate', viewportY: 0, baseY: 0 } };
    /** 每次 scrollToLine 的行号，以及调用瞬间已解析的内容（用来断言发生在快照之后、休眠期输出之前）。 */
    scrolls: Array<{ line: number; contentAtCall: string }> = [];
    private queue: Array<[string, (() => void) | undefined]> = [];
    private scheduled = false;
    constructor(opts: Record<string, unknown> = {}) {
      this.cols = (opts.cols as number) ?? 80;
      this.rows = (opts.rows as number) ?? 24;
      this.options = { ...opts };
      FakeTerminal.all.push(this);
    }
    loadAddon(addon: { activate?: (t: FakeTerminal) => void }) {
      addon.activate?.(this);
    }
    open() {
      const screen = this.element.appendChild(document.createElement('div'));
      screen.className = 'xterm-screen';
      const helpers = screen.appendChild(document.createElement('div'));
      helpers.className = 'xterm-helpers';
      const measure = helpers.appendChild(document.createElement('div'));
      measure.className = 'xterm-width-cache-measure-container';
      measure.setAttribute('aria-hidden', 'true');
      this.probe.className = 'xterm-char-measure-element';
      measure.appendChild(this.probe);
    }
    write(data: string, cb?: () => void) {
      this.queue.push([data, cb]);
      if (this.scheduled) return;
      this.scheduled = true;
      queueMicrotask(() => {
        this.scheduled = false;
        if (this.disposed) {
          this.queue = [];
          return; // 真 xterm 销毁后也不会再回调
        }
        for (const [d, c] of this.queue.splice(0)) {
          this.content += d;
          c?.();
        }
      });
    }
    hasSelection() {
      return this.selection;
    }
    scrollToLine(line: number) {
      this.scrolls.push({ line, contentAtCall: this.content });
      this.buffer.active.viewportY = line;
    }
    onData() {
      return { dispose() {} };
    }
    attachCustomKeyEventHandler() {}
    refresh() {}
    focus() {}
    reset() {
      this.content = '';
    }
    dispose() {
      this.disposed = true;
    }
  }
  class FakeSerialize {
    term: FakeTerminal | null = null;
    activate(t: FakeTerminal) {
      this.term = t;
    }
    serialize() {
      return this.term!.content;
    }
  }
  class Inert {
    activate() {}
    fit() {}
    dispose() {}
    clearTextureAtlas() {}
    loseContext?: () => void;
    onContextLoss(listener: () => void) {
      this.loseContext = listener;
      return { dispose() {} };
    }
  }
  const handlers = new Map<string, (payload: unknown) => void>();
  const unsubscribed: string[] = [];
  return { FakeTerminal, FakeSerialize, Inert, handlers, unsubscribed };
});

vi.mock('@xterm/xterm', () => ({ Terminal: h.FakeTerminal }));
vi.mock('@xterm/addon-fit', () => ({ FitAddon: h.Inert }));
vi.mock('@xterm/addon-web-links', () => ({ WebLinksAddon: h.Inert }));
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: h.Inert }));
vi.mock('@xterm/addon-serialize', () => ({ SerializeAddon: h.FakeSerialize }));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ readText: vi.fn() }));
vi.mock('@/lib/tauri', () => ({ sshSendInput: vi.fn(async () => {}), sshResize: vi.fn(async () => {}) }));
vi.mock('@/lib/tauriEvent', () => ({
  subscribeTauriEvent: (name: string, cb: (payload: unknown) => void) => {
    h.handlers.set(name, cb);
    return () => {
      h.handlers.delete(name);
      h.unsubscribed.push(name);
    };
  },
}));
vi.mock('@/lib/externalLinks', () => ({ openExternalLink: vi.fn() }));
vi.mock('@/lib/terminalFont', () => ({
  buildTerminalFontFamily: (v: string) => `stack(${v})`,
  onBundledNerdFontReady: () => () => {},
}));
vi.mock('@/lib/terminalScrollGesture', () => ({
  attachAltScreenTouchScroll: () => ({ dispose() {} }),
  createRemoteScrollForwarder: () => ({ forward() {} }),
}));
vi.mock('./terminalClickLocate', () => ({ attachClickLocate: () => ({ dispose() {} }) }));
vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: {
    getState: () => ({ settings: { fontSize: 14, fontFamily: 'Mono', terminalColors: undefined } }),
  },
}));

import { PENDING_WAKE_CHARS } from '@/lib/terminalHibernation';
import { getTerminalSessionView } from '@/lib/terminalSessionView';
import { readText } from '@tauri-apps/plugin-clipboard-manager';
import { sshSendInput } from '@/lib/tauri';
import { terminalInstanceManager as mgr } from './TerminalInstanceManager';

const { FakeTerminal } = h;
const eventName = (id: string) => `ssh://output/${id}`;
const emit = (id: string, text: string) => h.handlers.get(eventName(id))!(text);
/** 让 fake xterm 的异步解析与 gzip 管线都跑完。 */
const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0));
const lastTerm = () => FakeTerminal.all[FakeTerminal.all.length - 1];

/** 建一个已在后台、已写入内容的终端。 */
async function backgroundSession(id: string, content: string) {
  const inst = mgr.create(id);
  mgr.attach(id, document.body.appendChild(document.createElement('div')));
  mgr.setVisible(id, false);
  emit(id, content);
  await settle();
  return inst;
}

beforeEach(() => {
  mgr.destroyAll();
  FakeTerminal.all.length = 0;
  h.handlers.clear();
  h.unsubscribed.length = 0;
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({
    getExtension: () => null,
  } as unknown as WebGL2RenderingContext);
});

afterEach(() => {
  vi.mocked(HTMLCanvasElement.prototype.getContext).mockRestore();
});

describe('宿主粘贴', () => {
  beforeEach(() => {
    vi.mocked(readText).mockReset();
    vi.mocked(sshSendInput).mockClear();
    mgr.setPasteConfirm(null);
  });

  afterEach(() => mgr.setPasteConfirm(null));

  it('右键单行直接发送，菜单多行仍等用户确认', async () => {
    const { container } = mgr.create('paste');
    mgr.setVisible('paste', true);
    vi.mocked(readText).mockResolvedValueOnce('one').mockResolvedValueOnce('a\nb');
    container.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
    await settle();
    expect(sshSendInput).toHaveBeenCalledWith('paste', 'one');
    await mgr.pasteFromClipboard('paste');
    expect(sshSendInput).toHaveBeenCalledTimes(1);
    expect(mgr.getPasteConfirm()).toEqual({ sessionId: 'paste', text: 'a\nb' });
  });

  it('剪贴板返回前切换标签或重连，单行和多行内容均不再投递', async () => {
    mgr.create('old');
    mgr.setVisible('old', true);
    vi.mocked(readText).mockResolvedValueOnce('a\nb').mockResolvedValueOnce('stale');
    const first = mgr.pasteFromClipboard('old');
    mgr.setVisible('old', false);
    await first;
    expect(mgr.getPasteConfirm()).toBeNull();
    mgr.setVisible('old', true);
    let connected = true;
    const second = mgr.pasteFromClipboard('old', () => connected);
    connected = false;
    await second;
    expect(sshSendInput).not.toHaveBeenCalled();
  });
});

describe('休眠', () => {
  it('后台终端休眠后释放 xterm，快照里是此前的全部内容', async () => {
    const inst = await backgroundSession('s1', 'hello\r\n');
    const first = lastTerm();
    expect(await mgr.hibernate('s1')).toBe(true);
    expect(first.disposed).toBe(true);
    expect(inst.terminal).toBeNull();
    expect(inst.fitAddon).toBeNull();
    expect(mgr.isDormant('s1')).toBe(true);
  });

  it('休眠期间到达的输出排队，不写进任何 xterm；唤醒后接在快照之后且保持顺序', async () => {
    await backgroundSession('s1', 'AAA');
    await mgr.hibernate('s1');
    const created = FakeTerminal.all.length;
    emit('s1', 'B1');
    emit('s1', 'B2');
    expect(FakeTerminal.all.length).toBe(created); // 没有凭空新建实例

    await mgr.wake('s1');
    await settle();
    expect(lastTerm().content).toBe('AAAB1B2');
    expect(mgr.isDormant('s1')).toBe(false);
  });

  it('冻结过程中（等待解析屏障时）到达的输出不丢、不乱序', async () => {
    await backgroundSession('s1', 'AAA');
    const freezing = mgr.hibernate('s1');
    emit('s1', 'B'); // 屏障回调之前到达
    expect(await freezing).toBe(true);
    emit('s1', 'C'); // 休眠后到达
    await mgr.wake('s1');
    await settle();
    expect(lastTerm().content).toBe('AAABC');
  });

  it('唤醒时用休眠前的行列数重建，避免按默认尺寸重排历史', async () => {
    await backgroundSession('s1', 'x');
    const term = lastTerm();
    term.cols = 173;
    term.rows = 41;
    await mgr.hibernate('s1');
    await mgr.wake('s1');
    expect(lastTerm().cols).toBe(173);
    expect(lastTerm().rows).toBe(41);
  });

  it('gzip 完成前后唤醒都能还原（明文快照与压缩快照两条路径）', async () => {
    // 压缩完成前：快照还是明文。压缩落定的时机取决于运行时，这里直接构造这个状态。
    const a = await backgroundSession('early', 'EARLY-内容');
    await mgr.hibernate('early');
    await vi.waitFor(() => expect(a.sleep?.packed).not.toBeNull());
    a.sleep!.packed = null;
    a.sleep!.text = 'EARLY-内容';
    await mgr.wake('early');
    await settle();
    expect(lastTerm().content).toBe('EARLY-内容');

    // 压缩完成后：明文已被丢弃，只剩压缩字节
    const b = await backgroundSession('late', 'LATE-内容');
    await mgr.hibernate('late');
    await vi.waitFor(() => expect(b.sleep?.packed).not.toBeNull());
    expect(b.sleep?.text).toBeNull();
    await mgr.wake('late');
    await settle();
    expect(lastTerm().content).toBe('LATE-内容');
  });

  it('并发多次唤醒只重建一个 xterm', async () => {
    await backgroundSession('s1', 'x');
    await mgr.hibernate('s1');
    const before = FakeTerminal.all.length;
    await Promise.all([mgr.wake('s1'), mgr.wake('s1'), mgr.wake('s1')]);
    expect(FakeTerminal.all.length).toBe(before + 1);
  });

  it('解压期间到达的输出在快照解析后按序补齐', async () => {
    const inst = await backgroundSession('s1', 'AAA');
    await mgr.hibernate('s1');
    await vi.waitFor(() => expect(inst.sleep?.packed).not.toBeNull());
    const waking = mgr.wake('s1'); // 开始解压
    emit('s1', 'LATE');
    await waking;
    await settle();
    expect(lastTerm().content).toBe('AAALATE');
    emit('s1', '!');
    await settle();
    expect(lastTerm().content).toBe('AAALATE!'); // 唤醒后恢复直写
  });

  it('用户滚上去看历史时，唤醒后滚回同一行，且发生在快照解析完、休眠期输出写入之前', async () => {
    await backgroundSession('s1', 'HISTORY');
    const view = lastTerm().buffer.active;
    view.baseY = 200;
    view.viewportY = 37; // 滚在历史中间
    await mgr.hibernate('s1');
    emit('s1', 'NEW');
    await mgr.wake('s1');
    await settle();

    const restored = lastTerm();
    expect(restored.scrolls).toEqual([{ line: 37, contentAtCall: 'HISTORY' }]);
    expect(restored.content).toBe('HISTORYNEW');
  });

  it('本来就贴在底部的终端不滚动，继续跟随新输出', async () => {
    await backgroundSession('s1', 'HISTORY');
    const view = lastTerm().buffer.active;
    view.baseY = 200;
    view.viewportY = 200; // 贴底
    await mgr.hibernate('s1');
    await mgr.wake('s1');
    await settle();
    expect(lastTerm().scrolls).toEqual([]);
  });

  it('setVisible(true) 自动唤醒休眠的终端', async () => {
    await backgroundSession('s1', 'AAA');
    await mgr.hibernate('s1');
    mgr.setVisible('s1', true);
    await mgr.wake('s1');
    await settle();
    expect(mgr.isDormant('s1')).toBe(false);
    expect(lastTerm().content).toBe('AAA');
  });
});

describe('不该休眠的情形', () => {
  it('正在显示的不休眠', async () => {
    await backgroundSession('s1', 'x');
    mgr.setVisible('s1', true);
    expect(await mgr.hibernate('s1')).toBe(false);
    expect(mgr.get('s1')?.terminal).not.toBeNull();
  });

  it('备用屏幕（vim / tmux）不休眠', async () => {
    await backgroundSession('s1', 'x');
    lastTerm().buffer.active.type = 'alternate';
    expect(await mgr.hibernate('s1')).toBe(false);
    expect(lastTerm().disposed).toBe(false);
  });

  it('有选区的不休眠', async () => {
    await backgroundSession('s1', 'x');
    lastTerm().selection = true;
    expect(await mgr.hibernate('s1')).toBe(false);
  });

  it('调试虚拟会话不休眠', async () => {
    const id = 'debug-session:1';
    mgr.create(id);
    mgr.setVisible(id, false);
    expect(await mgr.hibernate(id)).toBe(false);
  });

  it('冻结途中被切到前台：放弃休眠，排队的输出按序写回原终端', async () => {
    await backgroundSession('s1', 'AAA');
    const term = lastTerm();
    const freezing = mgr.hibernate('s1');
    emit('s1', 'B');
    mgr.setVisible('s1', true);
    expect(await freezing).toBe(false);
    await settle();
    expect(term.disposed).toBe(false);
    expect(mgr.get('s1')?.renderer).toBeTruthy();
    expect(term.content).toBe('AAAB');
    expect(mgr.isDormant('s1')).toBe(false);
  });

  it('冻结途中进了备用屏幕：放弃休眠', async () => {
    await backgroundSession('s1', 'AAA');
    const term = lastTerm();
    const freezing = mgr.hibernate('s1');
    term.buffer.active.type = 'alternate';
    expect(await freezing).toBe(false);
    expect(term.disposed).toBe(false);
  });

  it('冻结途中被销毁：不抛错，也不复活', async () => {
    await backgroundSession('s1', 'AAA');
    // 销毁后的 xterm 不会再回调屏障，销毁操作主动结束等待。
    const freezing = mgr.hibernate('s1');
    mgr.destroy('s1');
    expect(await freezing).toBe(false);
    expect(mgr.has('s1')).toBe(false);
  });
});

describe('休眠期间的状态与事件', () => {
  it('输入禁用状态在休眠中记下，重建时恢复', async () => {
    await backgroundSession('s1', 'x');
    await mgr.hibernate('s1');
    mgr.setStdinEnabled('s1', false);
    await mgr.wake('s1');
    expect(lastTerm().options.disableStdin).toBe(true);
    mgr.setStdinEnabled('s1', true);
    expect(lastTerm().options.disableStdin).toBe(false);
  });

  it('休眠中的断开横幅排进队列，唤醒后出现在历史末尾，且只出一次', async () => {
    await backgroundSession('s1', 'prompt$ ');
    await mgr.hibernate('s1');
    const view = getTerminalSessionView()!;
    view.showDisconnectBanner('s1', 'disconnected', '网络连接已中断');
    view.showDisconnectBanner('s1', 'disconnected', '网络连接已中断');
    await mgr.wake('s1');
    await settle();
    const text = lastTerm().content;
    expect(text.startsWith('prompt$ ')).toBe(true);
    expect(text.match(/连接已断开/g)).toHaveLength(1);
    expect(lastTerm().options.disableStdin).toBe(true);
  });

  it('休眠中积压的输出超过上限就提前唤醒', async () => {
    await backgroundSession('s1', 'AAA');
    await mgr.hibernate('s1');
    emit('s1', 'x'.repeat(PENDING_WAKE_CHARS + 1));
    await vi.waitFor(() => expect(mgr.isDormant('s1')).toBe(false));
    await settle();
    expect(lastTerm().content.startsWith('AAAx')).toBe(true);
  });

  it('重建的终端用管理器记下的最终外观，而不是设置存档', async () => {
    await backgroundSession('s1', 'x');
    const theme = { background: '#123456' };
    mgr.applyAppearance({ fontSize: 19, fontFamily: 'F', theme });
    expect(lastTerm().options.fontSize).toBe(19);
    await mgr.hibernate('s1');
    await mgr.wake('s1');
    expect(lastTerm().options.fontSize).toBe(19);
    expect(lastTerm().options.fontFamily).toBe('F');
    expect(lastTerm().options.theme).toBe(theme);
  });

  it('销毁休眠中的终端会撤掉输出订阅', async () => {
    await backgroundSession('s1', 'x');
    await mgr.hibernate('s1');
    mgr.destroy('s1');
    expect(h.unsubscribed).toContain(eventName('s1'));
    expect(mgr.has('s1')).toBe(false);
  });
});

describe('后台低速日志', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
  });
  afterEach(() => {
    mgr.destroyAll();
    vi.useRealTimers();
  });

  function logSession(id: string) {
    const inst = mgr.create(id);
    const term = lastTerm();
    term.buffer.active.baseY = 10000;
    term.buffer.active.viewportY = 120;
    return { inst, term };
  }

  async function streamMinute(id: string) {
    for (let i = 0; i < 60; i++) {
      emit(id, '日志 ' + i + '\r\n');
      await vi.advanceTimersByTimeAsync(1000);
    }
  }

  it('每秒一行也会释放大回滚，切回先还原视口再按原顺序补齐新日志', async () => {
    const { inst, term } = logSession('slow');
    await streamMinute('slow');
    expect(term.disposed).toBe(true);
    expect(inst.terminal).toBeNull();
    emit('slow', '中文');
    emit('slow', ' 🚀\r\n');
    expect(mgr.isDormant('slow')).toBe(true);
    mgr.setVisible('slow', true);
    await mgr.wake('slow');
    await settle();
    const history = Array.from({ length: 60 }, (_, i) => '日志 ' + i + '\r\n').join('');
    expect(lastTerm().scrolls).toEqual([{ line: 120, contentAtCall: history }]);
    expect(lastTerm().content).toBe(history + '中文 🚀\r\n');
  });

  it('高速输出、选区、备用屏幕和前台仍由原终端解析', async () => {
    logSession('fast');
    logSession('selection').term.selection = true;
    logSession('vim').term.buffer.active.type = 'alternate';
    logSession('front');
    mgr.setVisible('front', true);
    for (let i = 0; i < 70; i++) {
      emit('fast', 'x'.repeat(3000) + '\n');
      for (const id of ['selection', 'vim', 'front']) emit(id, 'log\n');
      await vi.advanceTimersByTimeAsync(1000);
    }
    for (const term of FakeTerminal.all) expect(term.disposed).toBe(false);
  });

  it.each(['\x1b[6n', '\x1b[?1049h', 'x'.repeat(9000)])(
    '低速日志转为查询、全屏程序或刷屏后立即在后台恢复解析（样例 %#）',
    async (data) => {
      const { inst, term } = logSession('slow');
      await streamMinute('slow');
      expect(mgr.isDormant('slow')).toBe(true);
      emit('slow', '后续\n');
      emit('slow', data);
      await vi.waitFor(() => expect(inst.terminal).not.toBeNull());
      await settle();
      expect(inst.renderer).toBeUndefined();
      expect(lastTerm().content).toBe(term.content + '后续\n' + data);
      lastTerm().buffer.active.baseY = 10000;
      for (let i = 0; i < 30; i++) {
        emit('slow', 'log\n');
        await vi.advanceTimersByTimeAsync(1000);
      }
      expect(mgr.isDormant('slow')).toBe(false);
    },
  );

  it('冻结屏障期间收到查询，原终端继续工作，不丢信号也不重建实例', async () => {
    const { inst, term } = logSession('slow');
    const start = inst.hiddenSince;
    for (let i = 0; i < 60; i++) {
      vi.setSystemTime(start + i * 1000);
      emit('slow', 'log\n');
    }
    vi.setSystemTime(start + 60_000);
    const freeze = mgr.sweepIdle();
    expect(inst.sleep).not.toBeNull();
    emit('slow', '\x1b[6n');
    emit('slow', 'more');
    await freeze;
    await settle();
    expect(inst.terminal).toBe(term);
    expect(term.content).toBe('log\n'.repeat(60) + '\x1b[6nmore');
    expect(term.disposed).toBe(false);
  });
});

describe('定时扫描', () => {
  it('每 12 秒一行的后台日志在 30 秒内休眠，之后的日志继续排队', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    try {
      const inst = await backgroundSession('periodic', 'before');
      lastTerm().cols = 160;
      lastTerm().buffer.active.baseY = 10000;
      await vi.advanceTimersByTimeAsync(1500);
      for (let i = 0; i < 2; i++) {
        await vi.advanceTimersByTimeAsync(12000);
        emit('periodic', 'tick');
      }
      await vi.advanceTimersByTimeAsync(4500);
      expect(inst.sleep?.pending.chars).toBeGreaterThan(0);
      mgr.setVisible('periodic', true);
      await mgr.wake('periodic');
      await settle();
      expect(lastTerm().content).toBe('beforeticktick');
    } finally {
      mgr.destroyAll();
      vi.useRealTimers();
    }
  });

  it('积累大量回滚后，后台短暂停更就压缩，持续刷屏或刚切走的保留', async () => {
    const now = Date.now();
    for (const id of ['paused', 'live', 'recent']) {
      const inst = await backgroundSession(id, 'before');
      lastTerm().cols = 160;
      lastTerm().buffer.active.baseY = 10000;
      inst.hiddenSince = now - (id === 'recent' ? 2000 : 20000);
      inst.lastActivityAt = now - (id === 'live' ? 100 : 5000);
    }
    mgr.sweepIdle(now);
    await settle();
    expect(mgr.isDormant('paused')).toBe(true);
    expect(mgr.isDormant('live')).toBe(false);
    expect(mgr.isDormant('recent')).toBe(false);
    emit('paused', 'after');
    mgr.setVisible('paused', true);
    await mgr.wake('paused');
    await settle();
    expect(lastTerm().content).toBe('beforeafter');
  });

  it('WebGL2 不可用时跳过插件，失联重连保留原终端，新终端可重试且只探测到成功为止', async () => {
    const first = mgr.create('first');
    mgr.setVisible('first', true);
    if (!(first.renderer instanceof h.Inert)) throw new Error('未挂载 WebGL');
    first.renderer.loseContext!();
    const loseContext = vi.fn();
    const getExtension = vi.fn(() => ({ loseContext }));
    const probe = vi.mocked(HTMLCanvasElement.prototype.getContext).mockClear()
      .mockReturnValueOnce(null)
      .mockReturnValueOnce({ getExtension } as unknown as WebGL2RenderingContext);

    const inst = mgr.create('offline');
    const terminal = lastTerm();
    const load = vi.spyOn(terminal, 'loadAddon');
    const reset = vi.spyOn(terminal, 'reset');
    expect(probe).not.toHaveBeenCalled();
    mgr.setVisible('offline', true);
    mgr.showDisconnectBanner('offline', 'disconnected', '网络中断');
    expect(terminal.options.disableStdin).toBe(true);
    mgr.prepareReconnect('offline');
    mgr.onReconnected('offline');
    mgr.setVisible('offline', true);
    await settle();
    expect(inst.renderer).toBeNull();
    expect(inst.terminal).toBe(terminal);
    expect(terminal.options.disableStdin).toBe(false);
    expect(terminal.content).toContain('网络中断');
    expect(load).not.toHaveBeenCalled();
    expect(probe).toHaveBeenCalledOnce();
    mgr.destroy('offline');
    expect(reset).not.toHaveBeenCalled();
    expect(terminal.disposed).toBe(true);

    const online = mgr.create('online');
    const activate = vi.spyOn(lastTerm(), 'loadAddon');
    mgr.setVisible('online', true);
    expect(online.renderer).toBeInstanceOf(h.Inert);
    expect(probe).toHaveBeenCalledWith('webgl2', { antialias: false, depth: false });
    expect(probe.mock.contexts[1]).toMatchObject({ width: 1, height: 1 });
    expect(getExtension).toHaveBeenCalledWith('WEBGL_lose_context');
    expect(loseContext).toHaveBeenCalledOnce();
    expect(loseContext.mock.invocationCallOrder[0]).toBeLessThan(activate.mock.invocationCallOrder[0]);
    mgr.create('next');
    mgr.setVisible('next', true);
    expect(probe).toHaveBeenCalledTimes(2);
  });

  it('WebGL 初始化失败时直接回退，不触发半初始化渲染器的光标选项监听', () => {
    const inst = mgr.create('no-webgl');
    const terminal = lastTerm();
    const changed = vi.fn();
    const reset = vi.spyOn(terminal, 'reset');
    Object.defineProperty(terminal.options, 'cursorBlink', { get: () => true, set: changed });
    vi.spyOn(terminal, 'loadAddon').mockImplementationOnce(() => {
      throw new Error('WebGL2 not supported');
    });
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      mgr.setVisible('no-webgl', true);
      expect(inst.renderer).toBeNull();
      mgr.setStdinEnabled('no-webgl', true);
      getTerminalSessionView()!.release('no-webgl');
      expect(changed).not.toHaveBeenCalled();
      expect(reset).not.toHaveBeenCalled();
      expect(terminal.disposed).toBe(true);
      const probe = vi.mocked(HTMLCanvasElement.prototype.getContext).mockClear().mockReturnValueOnce(null);
      const next = mgr.create('next');
      mgr.setVisible('next', true);
      expect(probe).toHaveBeenCalledOnce();
      expect(next.renderer).toBeNull();
    } finally {
      warn.mockRestore();
    }
  });

  it.each([
    ['同块修改再恢复光标', '\x1b[5 q\x1b[1 q', true],
    ['同块关闭再开启闪烁', '\x1b[?12l\x1b[?12h', true],
    ['同块开启再关闭换行转换', '\x1b[20h\x1b[20l', true],
    ['重复同值和无关模式', '\x1b[1 q\x1b[?12h\x1b[20l\x1b[?25l\x1b[?25h', false],
  ] as const)('WebGL 装配失败后用真实 xterm 解析%s', async (_, sequence, changed) => {
    const context = vi.mocked(HTMLCanvasElement.prototype.getContext).mockReturnValue(null);
    const { Terminal } = await vi.importActual<typeof import('@xterm/xterm')>('@xterm/xterm');
    context.mockReturnValue({ getExtension: () => null } as unknown as WebGL2RenderingContext);
    const real = new Terminal({ allowProposedApi: true, cursorBlink: true });
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      mgr.create('parser');
      const terminal = lastTerm();
      // 沿用替身的 DOM 与插件，只让真正的解析器执行远端指令并改写选项。
      Object.defineProperty(terminal, 'parser', { value: real.parser });
      terminal.options = real.options as Record<string, unknown>;
      vi.spyOn(terminal, 'loadAddon').mockImplementationOnce(() => { throw new Error('no WebGL'); });
      const reset = vi.spyOn(terminal, 'reset');
      mgr.setVisible('parser', true);
      await new Promise<void>((resolve) => real.write(sequence, resolve));
      expect(real.options).toMatchObject({ cursorStyle: 'block', cursorBlink: true, convertEol: false });
      expect(reset).not.toHaveBeenCalled();
      mgr.destroy('parser');
      expect(reset).toHaveBeenCalledTimes(changed ? 1 : 0);
    } finally {
      real.dispose();
      warn.mockRestore();
    }
  });

  it.each(['重连', '字号'])('WebGL 装配失败后%s，快照完成并解绑输入才清理旧回滚', async (change) => {
    const id = 'fallback';
    const inst = mgr.create(id);
    const terminal = lastTerm();
    const reset = vi.spyOn(terminal, 'reset');
    const stopInput = vi.spyOn(inst.onDataDisposable!, 'dispose');
    const fail = () => { throw new Error('context unavailable'); };
    vi.spyOn(terminal, 'loadAddon').mockImplementationOnce(fail);
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      mgr.setVisible(id, true);
      emit(id, 'history');
      if (change === '重连') {
        mgr.prepareReconnect(id);
        mgr.onReconnected(id);
      } else {
        mgr.applyAppearance({
          fontSize: Number(terminal.options.fontSize) + 1,
          fontFamily: terminal.options.fontFamily as string,
          theme: terminal.options.theme as object,
        });
      }
      expect(reset).not.toHaveBeenCalled();
      mgr.setVisible(id, false);
      const sleep = mgr.hibernate(id);
      emit(id, 'pending');
      expect(await sleep).toBe(true);
      expect(reset).toHaveBeenCalledOnce();
      expect(stopInput.mock.invocationCallOrder[0]).toBeLessThan(reset.mock.invocationCallOrder[0]);
      expect(terminal.options.cursorBlink).toBe(false);
      await mgr.wake(id);
      const restored = lastTerm();
      const resetRestored = vi.spyOn(restored, 'reset');
      vi.spyOn(restored, 'loadAddon').mockImplementationOnce(fail);
      mgr.setVisible(id, true);
      await settle();
      expect(restored.content).toBe('historypending');
      expect(restored.options.cursorBlink).toBe(true);
      mgr.destroy(id);
      expect(resetRestored).not.toHaveBeenCalled();
    } finally {
      warn.mockRestore();
    }
  });

  it('重试成功替换失败标签时，在卸载 WebGL 前停止旧终端的闪烁计时器', () => {
    const inst = mgr.create('failed');
    mgr.setVisible('failed', true);
    const terminal = lastTerm();
    let blinkAtDispose: unknown;
    vi.spyOn(inst.renderer!, 'dispose').mockImplementation(() => {
      blinkAtDispose = terminal.options.cursorBlink;
    });
    getTerminalSessionView()!.release('failed');
    expect(blinkAtDispose).toBe(false);
    expect(terminal.disposed).toBe(true);
  });

  it.each([true, false])('WebGL 丢失后保留原光标闪烁设置 %s', (blink) => {
    const inst = mgr.create('front');
    const terminal = lastTerm();
    terminal.options.cursorBlink = blink;
    mgr.setVisible('front', true);
    if (!(inst.renderer instanceof h.Inert)) throw new Error('未挂载 WebGL');
    inst.renderer.loseContext!();
    expect(inst.renderer).toBeNull();
    expect(inst.terminal).toBe(terminal);
    expect(terminal.options.cursorBlink).toBe(blink);
  });

  it('长驻后台的全屏程序释放画布，切回复用原终端和输入通道', async () => {
    const inst = await backgroundSession('tmux', 'before');
    expect(inst.renderer).toBeUndefined();
    mgr.setVisible('tmux', true);
    const renderer = inst.renderer!;
    const disposed = vi.spyOn(renderer, 'dispose');
    const terminal = lastTerm();
    terminal.buffer.active.type = 'alternate';
    mgr.setVisible('tmux', false);
    mgr.sweepIdle(inst.hiddenSince + 1000);
    expect(inst.renderer).toBe(renderer);
    expect(terminal.registerCharacterJoiner).not.toHaveBeenCalled();
    mgr.sweepIdle(inst.hiddenSince + 20000);
    expect(disposed).toHaveBeenCalledTimes(1);
    expect(inst.renderer).toBeUndefined();
    await mgr.sweepIdle(inst.hiddenSince + 25000);
    expect(terminal.registerCharacterJoiner).toHaveBeenCalledOnce();
    const join = terminal.registerCharacterJoiner.mock.calls[0][0];
    expect(join('中文 🌊')).toEqual([[0, 5]]);
    expect(join('')).toEqual([]);
    expect(join('x')).toEqual([]);
    emit('tmux', 'after');
    await settle();
    expect(terminal.content).toBe('beforeafter');
    const load = vi.spyOn(terminal, 'loadAddon');
    mgr.setVisible('tmux', true);
    expect(terminal.deregisterCharacterJoiner).toHaveBeenCalledWith(0);
    expect(terminal.deregisterCharacterJoiner.mock.invocationCallOrder[0]).toBeLessThan(
      load.mock.invocationCallOrder[0],
    );
    expect(inst.renderer).toBeDefined();
    expect(inst.renderer).not.toBe(renderer);
    expect(inst.terminal).toBe(terminal);
    expect(terminal.content).toBe('beforeafter');
  });

  it('画布重装失败时撤销后台合绘，立即要求默认渲染器重绘', async () => {
    const inst = mgr.create('retry');
    const terminal = lastTerm();
    function styledText(root: HTMLElement, section: string) {
      const screen = root.appendChild(document.createElement('div'));
      screen.className = 'xterm-screen';
      const rows = screen.appendChild(document.createElement('div'));
      rows.className = section;
      const row = rows.appendChild(document.createElement('div'));
      const span = row.appendChild(document.createElement('span'));
      span.style.letterSpacing = '413px';
      span.style.color = 'red';
      span.textContent = '<b>原样输出</b>';
      return span;
    }
    const output = styledText(terminal.element, 'xterm-rows');
    const helper = styledText(terminal.element, 'xterm-helpers');
    mgr.create('other');
    const other = styledText(lastTerm().element, 'xterm-rows');
    const single = styledText(terminal.element, 'xterm-rows');
    single.textContent = '字';
    const nested = styledText(terminal.element, 'xterm-rows');
    nested.appendChild(document.createElement('em'));
    mgr.setVisible('retry', true);
    mgr.setVisible('retry', false);
    await mgr.sweepIdle(inst.hiddenSince + 20000);
    expect(output.style.letterSpacing).toBe('413px');
    vi.spyOn(terminal, 'loadAddon').mockImplementationOnce(() => {
      throw new Error('no WebGL');
    });
    const refresh = vi.spyOn(terminal, 'refresh');
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      mgr.setVisible('retry', true);
      expect(inst.renderer).toBeNull();
      expect(terminal.deregisterCharacterJoiner).toHaveBeenCalledWith(0);
      expect(refresh).toHaveBeenCalledWith(0, terminal.rows - 1);
      expect(output.style.letterSpacing).toBe('');
      expect(output.style.color).toBe('red');
      expect(output.textContent).toBe('<b>原样输出</b>');
      expect(output.childElementCount).toBe(0);
      for (const el of [helper, other, nested, single]) expect(el.style.letterSpacing).toBe('413px');
      mgr.setVisible('retry', false);
      await mgr.sweepIdle(inst.hiddenSince + 20000);
      expect(terminal.registerCharacterJoiner).toHaveBeenCalledOnce();
    } finally {
      warn.mockRestore();
    }
  });

  it('同步测宽结束清掉后台测量副本，不清操作中的文字或其他终端', async () => {
    const inst = mgr.create('log');
    const terminal = lastTerm();
    mgr.create('other');
    const other = lastTerm();
    other.probe.textContent = 'other';
    mgr.setVisible('log', true);
    mgr.setVisible('log', false);
    await mgr.sweepIdle(inst.hiddenSince + 20000);
    const join = terminal.registerCharacterJoiner.mock.calls[0][0];
    const output = terminal.element.appendChild(document.createElement('span'));
    output.textContent = 'visible';
    join('first');
    join('sample');
    terminal.probe.textContent = 'sample'.repeat(32);
    expect(terminal.probe.textContent).toBe('sample'.repeat(32));
    await Promise.resolve();
    expect(terminal.probe.textContent).toBe('');
    expect(output.textContent).toBe('visible');
    expect(other.probe.textContent).toBe('other');
  });

  it.each(['连字接口', '测宽节点'])('缺少%s时使用默认 DOM 渲染，切回后正常装画布', async (missing) => {
    const inst = mgr.create('compat');
    const terminal = lastTerm();
    if (missing === '连字接口') {
      Object.defineProperty(terminal, 'deregisterCharacterJoiner', { value: undefined });
    } else {
      terminal.probe.remove();
    }
    mgr.setVisible('compat', true);
    mgr.setVisible('compat', false);
    await mgr.sweepIdle(inst.hiddenSince + 20000);
    expect(inst.renderer).toBeUndefined();
    expect(terminal.registerCharacterJoiner).not.toHaveBeenCalled();
    mgr.setVisible('compat', true);
    expect(inst.renderer).toBeDefined();
  });

  it('后台休眠销毁 xterm，唤醒后新实例不继承旧的连字注册', async () => {
    const inst = mgr.create('restore');
    mgr.setVisible('restore', true);
    mgr.setVisible('restore', false);
    await mgr.sweepIdle(inst.hiddenSince + 20000);
    expect(lastTerm().registerCharacterJoiner).toHaveBeenCalledOnce();
    expect(await mgr.hibernate('restore')).toBe(true);
    mgr.setVisible('restore', true);
    await mgr.wake('restore');
    expect(lastTerm().deregisterCharacterJoiner).not.toHaveBeenCalled();
  });

  it('移动端后台只释放画布，切回不重复注册输入和触摸事件', async () => {
    const cleanup = vi.fn();
    const mount = vi.fn(() => cleanup);
    const dispose = vi.fn();
    const createRenderer = vi.fn(() => ({ activate: vi.fn(), dispose, clearTextureAtlas: vi.fn() }));
    const inst = mgr.create('phone', { createRenderer, mount });
    const probe = vi.mocked(HTMLCanvasElement.prototype.getContext);
    expect(createRenderer).not.toHaveBeenCalled();
    mgr.setVisible('phone', true);
    mgr.setVisible('phone', false);
    mgr.sweepIdle(inst.hiddenSince + 20000);
    expect(dispose).toHaveBeenCalledOnce();
    expect(lastTerm().registerCharacterJoiner).toHaveBeenCalledOnce();
    expect(cleanup).not.toHaveBeenCalled();
    mgr.setVisible('phone', true);
    mgr.setVisible('phone', true);
    expect(createRenderer).toHaveBeenCalledTimes(2);
    expect(lastTerm().deregisterCharacterJoiner).toHaveBeenCalledOnce();
    expect(mount).toHaveBeenCalledOnce();
    expect(probe).not.toHaveBeenCalled();
    getTerminalSessionView()!.release('phone');
    expect(dispose).toHaveBeenCalledTimes(2);
    expect(cleanup).toHaveBeenCalledOnce();
    expect(mgr.has('phone')).toBe(false);
  });

  it('终端面板离开布局后不再被当成前台，切回来仍可接收输出', async () => {
    const inst = await backgroundSession('s1', 'begin');
    mgr.setVisible('s1', true);
    mgr.detach('s1');
    expect(inst.visible).toBe(false);
    mgr.sweepIdle(Date.now() + 75000);
    await settle();
    expect(mgr.isDormant('s1')).toBe(true);
    emit('s1', 'end');
    mgr.attach('s1', document.createElement('div'));
    mgr.setVisible('s1', true);
    await mgr.wake('s1');
    await settle();
    expect(lastTerm().content).toBe('beginend');
  });

  it('静默够久的后台终端被休眠，前台与刚有输出的不动', async () => {
    const t0 = Date.now();
    await backgroundSession('quiet', 'x');
    await backgroundSession('chatty', 'x');
    mgr.create('front');
    mgr.setVisible('front', true);

    // quiet / chatty 都已隐藏；chatty 在阈值边缘刚来过输出
    emit('chatty', 'more');
    mgr.sweepIdle(t0 + 59_000);
    await settle();
    expect(mgr.isDormant('quiet')).toBe(false); // 还没到 60 秒

    const quietInst = mgr.get('quiet')!;
    const chattyInst = mgr.get('chatty')!;
    chattyInst.lastActivityAt = t0 + 50_000;
    quietInst.lastActivityAt = t0;
    quietInst.hiddenSince = t0;
    chattyInst.hiddenSince = t0;
    mgr.sweepIdle(t0 + 61_000);
    await settle();
    expect(mgr.isDormant('quiet')).toBe(true);
    expect(mgr.isDormant('chatty')).toBe(false); // 10 秒前刚有输出
    expect(mgr.isDormant('front')).toBe(false);
  });
});
