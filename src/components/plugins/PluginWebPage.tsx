import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import Button from '@/components/ui/Button';
import { getErrorMessage } from '@/lib/errors';
import type { UiContext, UiWebPage } from '@/lib/pluginUi';
import { createUiScript } from '@/lib/pluginUiScript';
import { actionInput, parseResult } from './pluginViewModel';
import { parseWebMarkup } from './pluginWebMarkup';

interface Props {
  web: UiWebPage;
  context: UiContext;
  run: (action: string, input: string) => void;
  output: string;
  resultVersion?: number;
  busy: boolean;
}

// Android 原生桥也会注入子页面。iframe 永不允许脚本，srcDoc 永不拼入插件内容。
// 同源仅供宿主放入 React 控件。脚本在独立 Worker 的 QuickJS 中运行。
const POLICY = "default-src 'none'; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'";
const FRAME = `<!DOCTYPE html><html lang="zh-CN"><head>
<meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${POLICY}">
<style>
* { box-sizing: border-box }
body { margin: 0; padding: .25rem; font-family: var(--font-sans, system-ui);
  font-size: var(--text-body, 1rem); color: var(--color-fg); line-height: 1.5; overflow-wrap: anywhere }
button, input, textarea, fieldset { font: inherit; color: inherit; accent-color: var(--color-indigo-500);
  border-radius: var(--radius-lg, .5rem); max-width: 100%; border: 1px solid var(--color-field-edge) }
input, textarea { background: var(--color-field); padding: .45em .7em; scroll-margin-block: .5em }
button { background: var(--color-fill); padding: .45em 1em; cursor: pointer; touch-action: manipulation }
button:active { background: var(--color-fill-strong) }
button:disabled, button[aria-disabled=true] { cursor: default; opacity: .65 }
:focus-visible { outline: 2px solid var(--color-indigo-500); outline-offset: 2px }
label:has(input[type=radio]) { display: inline-flex; gap: .25em; padding: .4em }
output { white-space: pre-wrap }
</style></head><body></body></html>`;

function connectFrame(frame: HTMLIFrameElement, doc: Document) {
  const root = document.documentElement;
  const theme = () => {
    const css = getComputedStyle(root);
    const target = doc.documentElement;
    const scheme = root.dataset.marcelTheme === 'light' ? 'light' : 'dark';
    if (target.dataset.marcelTheme !== scheme) {
      target.dataset.marcelTheme = scheme;
      target.style.colorScheme = scheme;
    }
    for (const token of [
      '--font-sans', '--text-body', '--text-title', '--text-meta', '--radius-lg',
      '--color-fg', '--color-fg-secondary', '--color-fg-tertiary', '--color-surface',
      '--color-surface-raised', '--color-field', '--color-field-edge', '--color-fill',
      '--color-fill-soft', '--color-fill-strong', '--color-indigo-500',
    ]) {
      const value = css.getPropertyValue(token);
      if (target.style.getPropertyValue(token) !== value) target.style.setProperty(token, value);
    }
  };
  theme();
  const observer = new MutationObserver(theme);
  observer.observe(root, { attributes: true, attributeFilter: ['style', 'data-marcel-theme'] });
  // 键盘顶起页面时，外壳只能看到 iframe 获得了焦点。还需要把框内的输入项移回可视区。
  const resize = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => {
    const field = doc.activeElement;
    if (document.activeElement !== frame || !field?.matches('input,textarea')) return;
    const { top, bottom } = field.getBoundingClientRect();
    if (top < 0 || bottom > frame.clientHeight) field.scrollIntoView({ block: 'nearest' });
  });
  resize?.observe(frame);
  // iframe 的按键不会冒泡到宿主 document。交给已有的弹层栈处理，避免越级关闭。
  const escape = (event: KeyboardEvent) => {
    if (event.key !== 'Escape' || event.isComposing || event.defaultPrevented) return;
    event.preventDefault();
    frame.dispatchEvent(new KeyboardEvent('keydown', {
      key: 'Escape', repeat: event.repeat, bubbles: true, cancelable: true,
    }));
  };
  doc.addEventListener('keydown', escape);
  return () => {
    observer.disconnect();
    resize?.disconnect();
    doc.removeEventListener('keydown', escape);
  };
}

type Markup = ReturnType<typeof parseWebMarkup>;

function resultChanged(previous: Pick<Props, 'output' | 'resultVersion'>, next: Pick<Props, 'output' | 'resultVersion'>) {
  return next.resultVersion === undefined
    ? next.output !== previous.output : next.resultVersion !== previous.resultVersion;
}

function WebSession({ web, context, run, output, resultVersion, busy, retry }: Props & { retry: () => void }) {
  const frame = useRef<HTMLIFrameElement>(null);
  const [doc, setDoc] = useState<Document | null>(null);
  const [markup, setMarkup] = useState<Markup | null>(null);
  const [error, setError] = useState('');
  const [inputError, setInputError] = useState(false);
  const [rendering, setRendering] = useState(false);
  const notify = useRef<((event: string) => void) | null>(null);
  const latest = useRef({ context, output, resultVersion });
  const failure = error || (markup && !markup.accepts(output) ? '插件页面展开的结果过长。' : '');

  useLayoutEffect(() => {
    if (!failure && doc && frame.current) return connectFrame(frame.current, doc);
  }, [doc, failure]);

  useLayoutEffect(() => {
    const changed = resultChanged(latest.current, { output, resultVersion });
    latest.current = { context, output, resultVersion };
    if (changed) notify.current?.('result');
  }, [context, output, resultVersion]);

  const { html, script } = web;
  useEffect(() => {
    if (failure) return;
    let active = true;
    let updating = false;
    let current: Markup;
    const guest = script ? createUiScript(script) : null;
    const dispose = () => {
      if (!active) return;
      active = false;
      notify.current = null;
      guest?.dispose();
    };
    const fail = (err: unknown) => {
      if (!active) return;
      dispose();
      setError(getErrorMessage(err));
    };
    const update = async (event: string) => {
      if (!active || !guest || updating) return;
      updating = true;
      setRendering(true);
      try {
        const snapshot = latest.current;
        const { context, output } = snapshot;
        const next = await guest.render({
          html, context, values: current.values, output, result: parseResult(output), event,
        });
        if (!active) return;
        current = parseWebMarkup(next, current.values);
        setMarkup(current);
        updating = false;
        if (resultChanged(snapshot, latest.current)) void update('result');
        else setRendering(false);
      } catch (err) {
        fail(err);
      }
    };

    try {
      current = parseWebMarkup(html);
      if (guest) {
        notify.current = update;
        void update('mount');
      } else {
        setMarkup(current);
      }
    } catch (err) {
      fail(err);
    }
    return dispose;
  }, [html, script, failure]);

  if (failure) {
    return (
      <div className="flex flex-wrap items-center gap-3 text-body">
        <span className="text-fg-secondary" role="alert">{failure}</span>
        <Button variant="secondary" onClick={retry}>重新打开</Button>
      </div>
    );
  }

  const pending = busy || rendering;
  const execute = (action: string, template?: string) => {
    if (!markup || pending || !web.actions?.includes(action)) return;
    const input = actionInput(template, {
      context, values: markup.values, output, result: parseResult(output),
    });
    setInputError(input === null);
    if (input !== null) run(action, input);
  };
  const ready = !!doc && !!markup;
  return (
    <div className="relative flex min-h-0 min-w-0 flex-col" style={{ height: 'var(--plugin-viewport, auto)' }} aria-busy={!ready || pending}>
      {inputError && <p role="alert" className="mb-2 text-meta text-red-400">输入过长，请缩短后重试。</p>}
      {!ready && (
        <div role="status" className="absolute inset-0 grid place-items-center text-body text-fg-secondary">
          正在加载插件页面…
        </div>
      )}
      <iframe
        ref={frame}
        title="插件自定义页面"
        referrerPolicy="no-referrer"
        sandbox="allow-same-origin"
        srcDoc={FRAME}
        className="block min-h-36 w-full border-0"
        style={{ height: 'var(--plugin-viewport, min(62vh, calc(100vh - var(--ime-bottom, 0px) - 8rem)))', visibility: ready ? 'visible' : 'hidden' }}
        onLoad={e => {
          const child = e.currentTarget.contentDocument;
          if (child?.head.querySelector('meta[http-equiv="Content-Security-Policy"]')?.getAttribute('content') === POLICY) {
            setDoc(child);
          } else {
            setError('无法打开隔离的插件页面。');
          }
        }}
      />
      {doc && web.css && createPortal(<style>{web.css}</style>, doc.head)}
      {doc && markup && createPortal(markup.render({
        output, pending, actions: web.actions ?? [], run: execute,
        notify: script ? event => notify.current?.(event) : undefined,
      }), doc.body)}
      {ready && !script && !markup.hasOutput && output && (
        <div role="status" className="max-h-56 overflow-auto whitespace-pre-wrap text-body text-fg [overflow-wrap:anywhere]">
          {output}
        </div>
      )}
    </div>
  );
}

export function PluginWebPage(props: Props) {
  const [attempt, setAttempt] = useState(0);
  return <WebSession {...props} key={attempt} retry={() => setAttempt(n => n + 1)} />;
}
