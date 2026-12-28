// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Terminal } from '@xterm/xterm';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { terminalInstanceManager as manager } from '@/components/terminal/TerminalInstanceManager';
import { sshResize, sshSendInput } from '@/lib/tauri';
import { useMobileTerminals } from './useMobileTerminals';

// 保留手机的挂载、字体就绪、尺寸监听、输入队列和 xterm 解析/序列化。只替换画布、测量与 SSH。
const ui = vi.hoisted(() => {
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
  return {
    cols: 90,
    resize: () => {},
    outputs: new Map<string, (text: string) => void>(),
    session: { activeSessionId: 's', sessions: { s: { id: 's', status: 'connected' } } },
  };
});
vi.mock('@/lib/tauriEvent', () => ({
  subscribeTauriEvent(name: string, receive: (text: string) => void) {
    ui.outputs.set(name, receive);
    return () => ui.outputs.delete(name);
  },
  waitForTauriSubscription: async () => true,
}));
vi.mock('@/lib/tauri', () => ({
  sshSendInput: vi.fn(async () => {}),
  sshResize: vi.fn(async () => {}),
  sshTerminalReady: vi.fn(async () => {}),
}));
vi.mock('@/lib/externalLinks', () => ({ openExternalLink: vi.fn() }));
vi.mock('@/stores/debugStore', () => ({ useDebugStore: () => false }));
vi.mock('@/stores/sessionStore', () => ({
  useSessionStore: Object.assign((select: (state: typeof ui.session) => unknown) => select(ui.session), {
    getState: () => ui.session,
  }),
}));
vi.mock('@/stores/settingsStore', () => {
  const state = { settings: { fontSize: 14, fontFamily: 'Mono' } };
  return { useSettingsStore: (select: (s: typeof state) => unknown) => select(state) };
});
vi.mock('@xterm/addon-canvas', () => ({
  CanvasAddon: class {
    activate() {}
    dispose() {}
    clearTextureAtlas() {}
  },
}));
vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    term!: Terminal;
    activate(term: Terminal) { this.term = term; }
    dispose() {}
    proposeDimensions() { return { cols: ui.cols, rows: 24 }; }
    fit() { this.term.resize(ui.cols, 24); }
  },
}));

let root: Root;
const session = () => manager.get('s')!;
const send = (data: string) => ui.outputs.get('ssh://output/s')!(data);
const parsed = () => new Promise<void>((resolve) => session().terminal!.write('', resolve));
function Host({ visible }: { visible: boolean }) {
  const { containerRef } = useMobileTerminals(visible);
  return <div ref={containerRef} />;
}
function show(visible: boolean) {
  act(() => root.render(<Host visible={visible} />));
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class {
    constructor(cb: () => void) { ui.resize = cb; }
    observe() {}
    disconnect() {}
  });
  vi.spyOn(Terminal.prototype, 'open').mockImplementation(() => {});
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(480);
  vi.clearAllMocks();
  ui.cols = 90;
  root = createRoot(document.createElement('div'));
  show(true);
});
afterEach(() => {
  act(() => root.unmount());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const table = 'ABCDEFGHIJKL'.split('').join('\x1b[6C') + '\r\n';
function history() {
  const buffer = session().terminal!.buffer.active;
  return Array.from({ length: buffer.length }, (_, i) => buffer.getLine(i)!.translateToString(true))
    .join('').replaceAll(' ', '');
}

it('90 列表格休眠后转竖屏，恢复期间多次改宽度，只在旧尺寸解析完成后重排和通知远端', async () => {
  send(table);
  await parsed();
  show(false);
  expect(await manager.hibernate('s')).toBe(true);
  send('pending\r\n');
  vi.mocked(sshResize).mockClear();
  ui.cols = 55;
  show(true);
  ui.cols = 50;
  ui.resize();
  send('later\r\n');
  await manager.wake('s');
  await parsed();
  expect(history()).toBe('ABCDEFGHIJKLpendinglater');
  expect(vi.mocked(sshResize).mock.calls).toEqual([['s', 50, 24]]);
});

it('冻结途中收到表格并立即转竖屏切回，原终端解析完积压后才从 90 列缩到 50 列', async () => {
  const original = session().terminal!;
  show(false);
  const freezing = manager.hibernate('s');
  send(table);
  vi.mocked(sshResize).mockClear();
  ui.cols = 50;
  show(true);
  ui.resize();
  await manager.wake('s');
  expect(await freezing).toBe(false);
  expect(session().terminal).toBe(original);
  await parsed();
  expect(history()).toBe('ABCDEFGHIJKL');
  expect(vi.mocked(sshResize).mock.calls).toEqual([['s', 50, 24]]);
});

// 大批量写入时 xterm 会分帧解析。暂存末块回调，让新到的输出稳定落在两轮解析之间。
function holdLastWrite(chunk: string) {
  const original = Terminal.prototype.write;
  let release: (() => void) | undefined;
  vi.spyOn(Terminal.prototype, 'write').mockImplementation(function (this: Terminal, data, cb) {
    if (data === chunk && cb) {
      return original.call(this, data, () => { release = cb; });
    }
    return original.call(this, data, cb);
  });
  return async () => {
    await vi.waitFor(() => expect(release).toBeDefined(), { timeout: 3500 });
    return release!;
  };
}

it('积压末块解析时收到的表格和光标查询仍使用原宽度，之后再适配竖屏', async () => {
  send('old\r\n');
  await parsed();
  show(false);
  await manager.hibernate('s');
  const block = 'x'.repeat(252_000) + '\r\n';
  for (let i = 0; i < 3; i++) send(block);
  const waitForLast = holdLastWrite(block);
  ui.cols = 50;
  show(true);
  const release = await waitForLast();
  send(table + '\x1b[75G\x1b[6n');
  release();
  await manager.wake('s');
  await parsed();
  expect(history().slice(-12)).toBe('ABCDEFGHIJKL');
  expect(vi.mocked(sshSendInput).mock.calls).toEqual([['s', '\x1b[24;75R']]);
  expect(session().terminal!.cols).toBe(50);
});

it('恢复中切走，积压解析时的新输出和本地横幅按序到达，切回再适配最新宽度', async () => {
  send('before');
  await parsed();
  show(false);
  await manager.hibernate('s');
  send('pending');
  const waitForLast = holdLastWrite('pending');
  vi.mocked(sshResize).mockClear();
  ui.cols = 55;
  show(true);
  const release = await waitForLast();
  ui.resize();
  expect(session().terminal!.cols).toBe(90);
  show(false);
  send('live');
  manager.writeLocal('s', 'banner');
  send('\x1b[6n');
  release();
  await manager.wake('s');
  await parsed();
  expect(session().terminal!.buffer.active.getLine(0)?.translateToString(true)).toBe('beforependinglivebanner');
  expect(vi.mocked(sshSendInput).mock.calls).toEqual([['s', '\x1b[1;24R']]);
  expect(sshResize).not.toHaveBeenCalled();
  ui.cols = 50;
  show(true);
  expect(vi.mocked(sshResize).mock.calls).toEqual([['s', 50, 24]]);
});

it('快照回调到达前关闭，所有等待都结束，旧回调不能向同名新终端写入或发送应答', async () => {
  send('old');
  await parsed();
  show(false);
  await manager.hibernate('s');
  let release: (() => void) | undefined;
  vi.spyOn(Terminal.prototype, 'write').mockImplementationOnce((_data, cb) => { release = cb; });
  show(true);
  const wake = manager.wake('s');
  await vi.waitFor(() => expect(release).toBeDefined());
  send('\x1b[6n');
  manager.destroy('s');
  await wake;
  show(false);
  show(true);
  release!();
  send('new');
  await parsed();
  expect(session().terminal!.buffer.active.getLine(0)?.translateToString(true)).toBe('new');
  expect(sshSendInput).not.toHaveBeenCalled();
});

it('大回滚隐藏 20 秒后，后台应答分块光标查询一次，静默后还能再次休眠', async () => {
  ui.cols = 100;
  ui.resize();
  send('old log\r\n'.repeat(4000));
  await parsed();
  show(false);
  await manager.sweepIdle(Date.now() + 20_000);
  expect(session().terminal).toBeNull();
  send('\x1b[32mabc\x1b[0m');
  expect(session().terminal).toBeNull();
  send('\x1b[');
  send('6n');
  await vi.waitFor(() => expect(sshSendInput).toHaveBeenCalled());
  expect(session().visible).toBe(false);
  expect(session().renderer).toBeUndefined();
  await manager.sweepIdle(Date.now() + 20_000);
  expect(session().terminal).toBeNull();
  show(true);
  await manager.wake('s');
  await parsed();
  expect(vi.mocked(sshSendInput).mock.calls).toEqual([['s', '\x1b[24;4R']]);
});
