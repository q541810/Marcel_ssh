import { useCallback, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { CanvasAddon } from '@xterm/addon-canvas';
import { readText, writeText } from '@tauri-apps/plugin-clipboard-manager';
import {
  terminalInstanceManager as terminals,
  type TerminalInstance,
  type TerminalSurface,
} from '@/components/terminal/TerminalInstanceManager';
import { useTerminalFontZoom } from '@/hooks/useTerminalFontZoom';
import { isDebugSession } from '@/lib/debugServer';
import { getErrorMessage } from '@/lib/errors';
import { sshDisconnect, sshSendInput, sshTerminalReady } from '@/lib/tauri';
import { onBundledNerdFontReady } from '@/lib/terminalFont';
import { isFontZooming } from '@/lib/terminalFontZoom';
import { createRemoteScrollForwarder } from '@/lib/terminalScrollGesture';
import { resolveTerminalColors } from '@/lib/terminalTheme';
import { useDebugStore } from '@/stores/debugStore';
import { useSessionStore } from '@/stores/sessionStore';
import { useMonoTheme } from '@/hooks/useUiTheme';
import { useSettingsStore } from '@/stores/settingsStore';
import { resolveTerminalAppearance } from './mobileSettingsModel';
import { attachXtermMomentumScroll } from './terminalMomentum';
import { attachTouchSelection } from './terminalSelection';
import { attachTapLocate } from './terminalTapLocate';
import { attachPinchZoom } from './terminalPinchZoom';
import {
  applyCtrlToggle,
  createInputBatcher,
  needsPasteConfirmation,
  resolveAuxKeyInput,
  type AuxKeyId,
  type TerminalInputState,
} from './terminalInput';

function fit(instance: TerminalInstance | undefined) {
  if (!instance?.visible || !instance.container.clientWidth || !instance.container.clientHeight) return;
  if (!terminals.fit(instance) || isFontZooming()) return;
  if (useSessionStore.getState().sessions[instance.id]?.status === 'connected') {
    terminals.resizeRemoteIfChanged(instance);
  }
}

const activeId = () => useSessionStore.getState().activeSessionId;
const activeInstance = () => terminals.get(activeId() ?? '');

/** 每个输入队列只认识创建它的终端。切换、唤醒、剪贴板回调都不能把输入带到另一台机器。 */
export function useMobileTerminals(visible: boolean) {
  const wrapper = useRef<HTMLDivElement>(null);
  const sessions = useSessionStore((s) => s.sessions);
  const id = useSessionStore((s) => s.activeSessionId);
  const attached = useRef(new Map<string, (typeof sessions)[string]>());
  const settings = useSettingsStore((s) => s.settings);
  const preview = useSettingsStore((s) => s.preview);
  const lightMode = useDebugStore((s) => s.lightMode);
  const { fontSize, fontFamily, terminalColors } = useMemo(
    () => resolveTerminalAppearance(settings, preview),
    [settings, preview],
  );
  const mono = !!useMonoTheme();
  const zoom = useTerminalFontZoom({ onSettled: () => fit(activeInstance()) });
  const [selection, setSelection] = useState(false);
  const [hint, setHint] = useState<'copy' | 'copied' | null>(null);
  const [paste, setPaste] = useState<{ id: string; text: string } | null>(null);
  const input = useRef<TerminalInputState>({ ctrlActive: false });
  const [ctrlActive, setCtrlActive] = useState(false);
  const [failure, setFailure] = useState<{ id: string; text: string } | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  function showHint(value: 'copy' | 'copied') {
    clearTimeout(timer.current);
    setHint(value);
    timer.current = setTimeout(() => setHint(null), value === 'copy' ? 2800 : 1200);
  }
  function updateInput(next: TerminalInputState) {
    input.current = next;
    setCtrlActive(next.ctrlActive);
  }
  function send(sid: string, text: string) {
    if (isDebugSession(sid) || useSessionStore.getState().sessions[sid]?.status !== 'connected') return;
    void sshSendInput(sid, text).catch((err) => setFailure({ id: sid, text: getErrorMessage(err) }));
  }

  const [mount] = useState<TerminalSurface>(() => ({
    createRenderer: () => new CanvasAddon(),
    mount(instance, term) {
      const { id: sid, container } = instance;
      const offFont = onBundledNerdFontReady(() => {
        if (instance.terminal !== term) return;
        instance.renderer?.clearTextureAtlas();
        term.refresh(0, term.rows - 1);
        fit(instance);
      });
      const getTerminal = () => instance.terminal;
      const batch = createInputBatcher({ flush: (data) => send(sid, data) });
      const momentum = attachXtermMomentumScroll({
        container,
        getTerminal,
        forwardRemoteScroll: createRemoteScrollForwarder(getTerminal).forward,
      });
      const touch = attachTouchSelection({
        container,
        getTerminal,
        onSelectionComplete: () => {
          if (activeId() === sid) showHint('copy');
        },
      });
      const pinch = attachPinchZoom({ container, zoom });
      const tap = attachTapLocate({ container, getTerminal, onLocate: (seq) => batch.push(seq) });
      const data = term.onData((value) => {
        // 后台终端仍可能应答设备状态查询，不能消费前台的 Ctrl。
        if (activeId() !== sid || !input.current.ctrlActive) return batch.push(value);
        const result = applyCtrlToggle(input.current, value);
        updateInput(value.length === 1 ? result.next : { ctrlActive: false });
        batch.push(result.write);
      });
      const selected = term.onSelectionChange(() => {
        if (activeId() === sid) setSelection(term.hasSelection());
      });
      return () => {
        offFont();
        selected.dispose();
        data.dispose();
        batch.dispose();
        tap.dispose();
        pinch.dispose();
        touch.dispose();
        momentum.dispose();
      };
    },
  }));

  useLayoutEffect(() => {
    terminals.applyAppearance({
      fontSize,
      fontFamily,
      lineHeight: mono ? 1.24 : 1,
      theme: resolveTerminalColors(terminalColors, lightMode),
    });
    const frame = requestAnimationFrame(() => fit(activeInstance()));
    return () => cancelAnimationFrame(frame);
  }, [fontSize, fontFamily, terminalColors, lightMode, mono]);

  useLayoutEffect(() => {
    const el = wrapper.current;
    const bindings = attached.current;
    if (!el) return;
    const observer = new ResizeObserver(() => fit(activeInstance()));
    observer.observe(el);
    return () => {
      observer.disconnect();
      clearTimeout(timer.current);
      bindings.clear();
      terminals.destroyAll();
    };
  }, []);

  useLayoutEffect(() => {
    updateInput({ ctrlActive: false });
    setHint(null);
    setPaste(null);
    setFailure(null);
    setSelection(activeInstance()?.terminal?.hasSelection() ?? false);
  }, [id]);

  useLayoutEffect(() => {
    if (!wrapper.current) return;
    for (const sid of attached.current.keys()) {
      if (!sessions[sid]) attached.current.delete(sid);
    }
    for (const sid of terminals.getIds()) {
      if (!sessions[sid]) terminals.destroy(sid);
    }
    for (const session of Object.values(sessions)) {
      const sid = session.id;
      let instance = terminals.get(sid);
      if (!instance) {
        // 首次连接还在等待真实 id，不为几百毫秒的临时占位创建终端。
        if (session.status === 'connecting') continue;
        instance = terminals.create(sid, mount);
        terminals.attach(sid, wrapper.current);
        if (session.status === 'error' || session.status === 'disconnected') {
          terminals.showDisconnectBanner(sid, session.status, session.errorMessage ?? '');
        }
      }
      if (
        session.status === 'connected' &&
        !isDebugSession(sid) &&
        attached.current.get(sid) !== session
      ) {
        attached.current.set(sid, session);
        void terminals
          .outputReady(instance)
          .then((ready) => {
            if (attached.current.get(sid) !== session || terminals.get(sid) !== instance) return;
            if (!ready) throw new Error('未能接收终端输出，请重新连接');
            return sshTerminalReady(sid);
          })
          .catch((err) => {
            if (
              attached.current.get(sid) !== session ||
              useSessionStore.getState().sessions[sid] !== session
            )
              return;
            const text = getErrorMessage(err);
            setFailure({ id: sid, text });
            // An unread channel would otherwise keep the remote command waiting indefinitely.
            void sshDisconnect(sid)
              .catch(() => {})
              .finally(() => {
                const store = useSessionStore.getState();
                if (store.sessions[sid] === session) store.updateSessionStatus(sid, 'error', text);
              });
          });
      } else if (session.status !== 'connected') {
        attached.current.delete(sid);
      }
      terminals.setStdinEnabled(sid, session.status === 'connected');
      if (session.status !== 'connected') instance.lastResize = undefined;
      const show = visible && sid === id;
      if (!show && instance.visible) instance.terminal?.blur();
      terminals.setVisible(sid, show);
      if (show) {
        const current = instance;
        if (current.sleep) void terminals.wake(sid).then(() => fit(current));
        else fit(current);
      }
    }
  }, [sessions, visible, id, mount]);

  async function handleAuxKey(key: AuxKeyId) {
    if (!id || (isDebugSession(id) && key !== 'copy')) return;
    const result = resolveAuxKeyInput(input.current, key);
    updateInput(result.next);
    try {
      if (key === 'copy') {
        const term = terminals.get(id)?.terminal;
        if (!term?.hasSelection()) return;
        await writeText(term.getSelection());
        if (activeId() !== id) return;
        term.clearSelection();
        showHint('copied');
      } else if (key === 'paste') {
        const text = await readText();
        if (!text || activeId() !== id) return;
        if (needsPasteConfirmation(text)) setPaste({ id, text });
        else send(id, text);
      } else if (result.write != null) send(id, result.write);
    } catch (err) {
      setFailure({ id, text: `${key === 'copy' ? '复制' : '粘贴'}失败：${getErrorMessage(err)}` });
    }
  }

  const setIoError = useCallback(
    (text: string | null, sid = id) => {
      setFailure(text && sid ? { id: sid, text } : null);
    },
    [id],
  );

  return {
    containerRef: wrapper,
    ctrlActive,
    handleAuxKey,
    hasSelection: selection,
    copied: hint === 'copied',
    copyHint: hint === 'copy',
    ioError: failure?.id === id ? failure.text : null,
    setIoError,
    pendingPaste: paste?.id === id ? paste.text : null,
    cancelPaste: () => setPaste(null),
    confirmPaste: (text: string) => {
      if (paste && paste.id === activeId()) send(paste.id, text);
      setPaste(null);
    },
  };
}
