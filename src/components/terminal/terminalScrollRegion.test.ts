// @vitest-environment jsdom
import { Terminal } from '@xterm/xterm';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { sshSendInput } from '@/lib/tauri';
import { terminalInstanceManager as manager } from './TerminalInstanceManager';

// 使用真实 xterm、解析器与 SerializeAddon，只跳过画布和远端连接。
const output = vi.hoisted(() => {
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
  return new Map<string, (text: string) => void>();
});
vi.mock('@/lib/tauriEvent', () => ({
  subscribeTauriEvent(name: string, receive: (text: string) => void) {
    output.set(name, receive);
    return () => output.delete(name);
  },
}));
vi.mock('@/lib/tauri', () => ({ sshSendInput: vi.fn(async () => {}), sshResize: vi.fn(async () => {}) }));
vi.mock('@/lib/externalLinks', () => ({ openExternalLink: vi.fn() }));
vi.mock('@/lib/terminalFont', () => ({
  buildTerminalFontFamily: () => 'Mono',
  onBundledNerdFontReady: () => () => {},
}));
vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: { getState: () => ({ settings: { fontSize: 14 } }) },
}));
vi.mock('@xterm/addon-webgl', () => ({
  WebglAddon: class {
    activate() {}
    dispose() {}
    clearTextureAtlas() {}
  },
}));

const send = (text: string) => output.get('ssh://output/log')!(text);
const write = (term: Terminal, text = '') => new Promise<void>((resolve) => term.write(text, resolve));
function screen(term: Terminal) {
  const buffer = term.buffer.active;
  return Array.from({ length: term.rows }, (_, i) => buffer.getLine(buffer.baseY + i)?.translateToString(true));
}

beforeEach(() => {
  vi.mocked(sshSendInput).mockClear();
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
  vi.spyOn(Terminal.prototype, 'open').mockImplementation(() => {});
});
afterEach(() => {
  manager.destroyAll();
  vi.restoreAllMocks();
});

describe('静默休眠时的终端查询', () => {
  it('小回滚静默休眠遇到 C1 查询立即唤醒，不重复应答', async () => {
    const session = manager.create('log');
    send('hello');
    await manager.sweepIdle(Date.now() + 61_000);
    expect(session.terminal).toBeNull();
    send('\x9b6n');
    await vi.waitFor(() => expect(sshSendInput).toHaveBeenCalled());
    manager.setVisible('log', true);
    await manager.wake('log');
    await write(session.terminal!);
    expect(vi.mocked(sshSendInput).mock.calls).toEqual([['log', '\x1b[1;6R']]);
  });

  it('查询在冻结屏障内到达时，交给原终端继续解析', async () => {
    const session = manager.create('log');
    const terminal = session.terminal!;
    send('hello');
    const freezing = manager.hibernate('log');
    send('\x1b');
    send('[6n');
    expect(await freezing).toBe(false);
    await write(terminal);
    expect(session.terminal).toBe(terminal);
    expect(vi.mocked(sshSendInput).mock.calls).toEqual([['log', '\x1b[1;6R']]);
  });

  it('查询首段已经入队，不能在两个分块之间冻结丢掉解析状态', async () => {
    const terminal = manager.create('log').terminal!;
    send('hello\x1b[6');
    expect(await manager.hibernate('log')).toBe(false);
    send('n');
    await write(terminal);
    expect(vi.mocked(sshSendInput).mock.calls).toEqual([['log', '\x1b[1;6R']]);
    expect(await manager.hibernate('log')).toBe(true);
  });
});

describe('普通屏幕自定义滚动区', () => {
  it('后台一分钟的低速日志保留固定底栏，恢复全屏滚动后又能正常休眠', async () => {
    const now = vi.spyOn(Date, 'now').mockReturnValue(0);
    const session = manager.create('log');
    const terminal = session.terminal!;
    terminal.resize(100, 24);
    const control = new Terminal({ cols: 100, rows: 24, scrollback: 10000, allowProposedApi: true });
    try {
      const start = 'old log\r\n'.repeat(4000) + '\x1b[24;1HSTATUS: running\x1b[1;23r\x1b[23;1H';
      manager.setVisible('log', true);
      send(start);
      await Promise.all([write(terminal), write(control, start)]);
      manager.setVisible('log', false);
      let lines = '';
      for (let i = 0; i < 60; i++) {
        now.mockReturnValue(i * 1000);
        const line = 'log ' + i + '\r\n';
        lines += line;
        send(line);
      }
      await Promise.all([write(terminal), write(control, lines)]);
      now.mockReturnValue(60_000);
      expect(session.backgroundLog?.isSlowLog(Date.now())).toBe(true);
      await manager.sweepIdle();
      const after = 'log 60\r\nlog 61\r\n';
      send(after);
      await manager.wake('log');
      await Promise.all([write(session.terminal!), write(control, after)]);
      expect(screen(control)[23]).toBe('STATUS: running');
      expect(screen(session.terminal!)).toEqual(screen(control));
      expect(session.terminal).toBe(terminal);
      send('\x1b[r');
      await write(terminal);
      await manager.sweepIdle(66_000);
      expect(manager.isDormant('log')).toBe(true);
    } finally {
      control.dispose();
    }
  });

  it('手机终端冻结前分块入队的滚动区指令在屏障后生效，冻结期间的输出仍写回原终端', async () => {
    const session = manager.create('log', {
      mount: () => () => {},
      createRenderer: () => ({ activate() {}, dispose() {}, clearTextureAtlas() {} }),
    });
    const terminal = session.terminal!;
    send('\x1b[2;');
    send('23r');
    const freezing = manager.hibernate('log');
    send('protected');
    expect(await freezing).toBe(false);
    await write(terminal);
    expect(screen(terminal)[0]).toBe('protected');
  });

  it('备用屏幕修改和复位不会覆盖普通屏幕的滚动区，无效范围也不会解除保护', async () => {
    const term = manager.create('log').terminal!;
    await write(term, '\x1b[2;r\x1b[?1049h\x1b[r\x1b[!p\x1b[?1049l\x1b[9;4r');
    expect(await manager.hibernate('log')).toBe(false);
    await write(term, '\x1b[1;24r\x1b[?1049h\x1b[2;15r\x1b[?1049l');
    expect(await manager.hibernate('log')).toBe(true);
  });

  it.each(['\x1b[!p', '\x1bc', '\x1b[0;0r', 'resize'])('重置 %j 后允许休眠，唤醒后仍跟踪新的滚动区', async (reset) => {
    const session = manager.create('log');
    await write(session.terminal!, '\x1b[2;20r');
    expect(await manager.hibernate('log')).toBe(false);
    if (reset === 'resize') session.terminal!.resize(90, 26);
    else await write(session.terminal!, reset);
    expect(await manager.hibernate('log')).toBe(true);
    await manager.wake('log');
    await write(session.terminal!, '\x1b[1;12r');
    expect(await manager.hibernate('log')).toBe(false);
  });
});
